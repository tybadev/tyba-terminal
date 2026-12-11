//! Do comando que rodou ao snippet: o convite do `curl` repetido e o diálogo
//! "Salvar como snippet" (quadro `v2/mockups/SalvarCurlAlias.html`).
//!
//! Tudo aqui é parser, e por isso mora no core com teste: o que conta como "o
//! mesmo curl", onde está o segredo, o que vira campo e o comando que fica
//! salvo. O webview só mostra as escolhas e devolve qual opção o dono marcou.
//!
//! Regra que não se negocia: **segredo nunca vai para o snippet**. Ele vira
//! `{{token}}` (pedido na hora, por diálogo mascarado) ou `$VARIAVEL` (lida
//! pelo shell). Fixo não existe para segredo — [`apply`] recusa.

use serde::{Deserialize, Serialize};

use crate::session::redact::{self, REDACTION_MARK};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quote {
    None,
    Single,
    Double,
}

/// Uma palavra do comando, já sem aspas, lembrando de onde veio cada caractere
/// no texto cru — é o que deixa trocar um trecho do valor sem desmontar as
/// aspas em volta.
#[derive(Debug, Default)]
struct Word {
    value: String,
    /// Por caractere do valor: (offset no valor, início cru, fim cru, aspas).
    map: Vec<(usize, usize, usize, Quote)>,
}

impl Word {
    fn push(&mut self, c: char, raw_start: usize, raw_end: usize, quote: Quote) {
        self.map.push((self.value.len(), raw_start, raw_end, quote));
        self.value.push(c);
    }

    /// O trecho `[a, b)` do valor no texto cru. `None` quando ele atravessa
    /// uma fronteira de aspas (`"ab"cd`): trocar o trecho inteiro levaria as
    /// aspas do meio junto.
    fn raw_range(&self, a: usize, b: usize) -> Option<(usize, usize, Quote)> {
        let chars: Vec<_> = self.map.iter().filter(|m| m.0 >= a && m.0 < b).collect();
        let first = chars.first()?;
        let last = chars.last()?;
        for pair in chars.windows(2) {
            if pair[1].1 != pair[0].2 || pair[1].3 != first.3 {
                return None;
            }
        }
        Some((first.1, last.2, first.3))
    }
}

/// As palavras do PRIMEIRO comando da linha, como o shell as veria: aspas
/// simples literais, aspas duplas com `\"`, `\\`, `\$` e `` \` ``, barra fora de
/// aspas escapando o próximo. Para no primeiro operador fora de aspas (`|`,
/// `;`, `&`, `<`, `>`): o `| jq .` depois do `curl` não é argumento dele.
fn split(command: &str) -> Vec<Word> {
    let mut words = Vec::new();
    let mut cur: Option<Word> = None;
    let mut quote = Quote::None;
    let mut it = command.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let end = i + c.len_utf8();
        match quote {
            Quote::None => {
                if c.is_whitespace() {
                    if let Some(w) = cur.take() {
                        words.push(w);
                    }
                    continue;
                }
                if matches!(c, '|' | ';' | '&' | '<' | '>' | '(' | ')') {
                    if let Some(w) = cur.take() {
                        words.push(w);
                    }
                    break;
                }
                let w = cur.get_or_insert_with(Word::default);
                match c {
                    '\'' => quote = Quote::Single,
                    '"' => quote = Quote::Double,
                    '\\' => {
                        if let Some((j, n)) = it.next() {
                            w.push(n, i, j + n.len_utf8(), Quote::None);
                        }
                    }
                    _ => w.push(c, i, end, Quote::None),
                }
            }
            Quote::Single => {
                if c == '\'' {
                    quote = Quote::None;
                } else if let Some(w) = cur.as_mut() {
                    w.push(c, i, end, Quote::Single);
                }
            }
            Quote::Double => {
                let Some(w) = cur.as_mut() else { continue };
                if c == '"' {
                    quote = Quote::None;
                } else if c == '\\' {
                    match it.peek() {
                        Some(&(j, n)) if matches!(n, '"' | '\\' | '$' | '`') => {
                            it.next();
                            w.push(n, i, j + n.len_utf8(), Quote::Double);
                        }
                        _ => w.push(c, i, end, Quote::Double),
                    }
                } else {
                    w.push(c, i, end, Quote::Double);
                }
            }
        }
    }
    if let Some(w) = cur.take() {
        words.push(w);
    }
    words
}

/// `NOME=valor` no começo da linha (`PGPASSWORD=… psql`): o tamanho do nome.
fn assignment(word: &Word) -> Option<usize> {
    let (name, _) = word.value.split_once('=')?;
    let mut chars = name.chars();
    let first = chars.next()?;
    ((first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some(name.len())
}

/// Onde começa o comando, depois das atribuições de ambiente (e do `env` ou
/// `export` que as carrega: `env API_TOKEN=… curl`, `export API_TOKEN=…`).
fn command_at(words: &[Word]) -> usize {
    words
        .iter()
        .take_while(|w| assignment(w).is_some() || matches!(w.value.as_str(), "env" | "export"))
        .count()
}

fn is_curl(words: &[Word]) -> bool {
    words
        .get(command_at(words))
        .is_some_and(|w| w.value.rsplit('/').next() == Some("curl"))
}

/// Opções do curl que levam valor. As outras são tratadas como chave sozinha;
/// errar para esse lado só faz o valor de uma opção rara ser lido como URL
/// candidata, e a URL de verdade continua sendo a primeira que parece URL.
const WITH_VALUE: &[&str] = &[
    "-X",
    "--request",
    "-H",
    "--header",
    "-d",
    "--data",
    "--data-raw",
    "--data-binary",
    "--data-urlencode",
    "--data-ascii",
    "--json",
    "-F",
    "--form",
    "--form-string",
    "-u",
    "--user",
    "-o",
    "--output",
    "-A",
    "--user-agent",
    "-e",
    "--referer",
    "-b",
    "--cookie",
    "-c",
    "--cookie-jar",
    "--url",
    "-T",
    "--upload-file",
    "-w",
    "--write-out",
    "-m",
    "--max-time",
    "--connect-timeout",
    "-x",
    "--proxy",
    "-U",
    "--proxy-user",
    "-E",
    "--cert",
    "--key",
    "--cacert",
    "-K",
    "--config",
    "-r",
    "--range",
    "--retry",
    "--resolve",
    "--connect-to",
    "-D",
    "--dump-header",
    "--oauth2-bearer",
    "-z",
    "--time-cond",
    "-Y",
    "-y",
    "--limit-rate",
    "--max-filesize",
    "-C",
    "--continue-at",
    "-Q",
    "--quote",
    "--interface",
    "--noproxy",
    "--proxy-header",
    "--aws-sigv4",
    "--pass",
    "--proxy-pass",
];

const DATA: &[&str] = &[
    "-d",
    "--data",
    "--data-raw",
    "--data-binary",
    "--data-urlencode",
    "--data-ascii",
    "--json",
    "-F",
    "--form",
    "--form-string",
];

/// Uma opção com o valor dela: qual palavra e a partir de que byte do valor
/// (`-XPOST` tem o valor colado, no offset 2).
struct Opt {
    name: String,
    word: usize,
    at: usize,
}

struct Curl {
    method: String,
    opts: Vec<Opt>,
    /// A palavra da URL e o offset dela dentro do valor.
    url: Option<(usize, usize)>,
}

fn parse_curl(words: &[Word]) -> Option<Curl> {
    if !is_curl(words) {
        return None;
    }
    let mut opts = Vec::new();
    let mut url = None;
    let mut explicit: Option<String> = None;
    let mut data = false;
    let mut head = false;
    let mut get = false;
    let mut i = command_at(words) + 1;
    while i < words.len() {
        let v = words[i].value.as_str();
        let mut take = |name: &str, word: usize, at: usize| {
            opts.push(Opt {
                name: name.to_string(),
                word,
                at,
            });
        };
        if let Some(long) = v.strip_prefix("--") {
            let name = format!("--{long}");
            match name.as_str() {
                "--head" => head = true,
                "--get" => get = true,
                _ => {}
            }
            if WITH_VALUE.contains(&name.as_str()) && i + 1 < words.len() {
                take(&name, i + 1, 0);
                if name == "--url" && url.is_none() {
                    url = Some((i + 1, 0));
                }
                i += 2;
                continue;
            }
        } else if v.len() > 1 && v.starts_with('-') {
            // Curtas combinadas (`-sSL`, `-sXPOST`): a primeira que leva valor
            // fica com o resto da palavra, ou com a palavra seguinte.
            let mut consumed_next = false;
            for (pos, c) in v.char_indices().skip(1) {
                let name = format!("-{c}");
                match c {
                    'I' => head = true,
                    'G' => get = true,
                    _ => {}
                }
                if WITH_VALUE.contains(&name.as_str()) {
                    let rest = pos + c.len_utf8();
                    if rest < v.len() {
                        take(&name, i, rest);
                    } else if i + 1 < words.len() {
                        take(&name, i + 1, 0);
                        consumed_next = true;
                    }
                    break;
                }
            }
            i += if consumed_next { 2 } else { 1 };
            continue;
        } else if url.is_none() && parse_url(v).is_some() {
            url = Some((i, 0));
        }
        i += 1;
    }
    for opt in &opts {
        let value = &words[opt.word].value[opt.at..];
        if opt.name == "-X" || opt.name == "--request" {
            explicit = Some(value.to_ascii_uppercase());
        }
        if DATA.contains(&opt.name.as_str()) {
            data = true;
        }
    }
    let method = explicit.unwrap_or_else(|| {
        if head {
            "HEAD".into()
        } else if data && !get {
            "POST".into()
        } else {
            "GET".into()
        }
    });
    Some(Curl { method, opts, url })
}

/// As partes de uma URL, como offsets no texto dela.
#[derive(Debug, Default, PartialEq, Eq)]
struct UrlParts {
    host: (usize, usize),
    password: Option<(usize, usize)>,
    segments: Vec<(usize, usize)>,
    query: Vec<(String, (usize, usize))>,
}

fn parse_url(s: &str) -> Option<UrlParts> {
    let after_scheme = match s.find("://") {
        Some(p)
            if p > 0
                && s[..p]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')) =>
        {
            p + 3
        }
        Some(_) => return None,
        None => 0,
    };
    let rest = &s[after_scheme..];
    let auth_len = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_len];
    let mut parts = UrlParts::default();
    let host_from = match authority.rfind('@') {
        Some(at) => {
            if let Some(colon) = authority[..at].find(':') {
                parts.password = Some((after_scheme + colon + 1, after_scheme + at));
            }
            at + 1
        }
        None => 0,
    };
    let hostport = &authority[host_from..];
    let host_len = if hostport.starts_with('[') {
        hostport.find(']').map(|p| p + 1).unwrap_or(hostport.len())
    } else {
        hostport.find(':').unwrap_or(hostport.len())
    };
    if host_len == 0 {
        return None;
    }
    let host = &hostport[..host_len];
    // Sem esquema, só o que tem cara de host: `curl exemplo.dev/x` vale,
    // `curl arquivo` não.
    if after_scheme == 0 && !(host.contains('.') || host == "localhost") {
        return None;
    }
    let host_start = after_scheme + host_from;
    parts.host = (host_start, host_start + host_len);
    let path_start = after_scheme + auth_len;
    let tail = &s[path_start..];
    let path_len = tail.find(['?', '#']).unwrap_or(tail.len());
    let mut offset = path_start;
    for seg in tail[..path_len].split('/') {
        if !seg.is_empty() {
            parts.segments.push((offset, offset + seg.len()));
        }
        offset += seg.len() + 1;
    }
    if tail[path_len..].starts_with('?') {
        let q_start = path_start + path_len + 1;
        let q = &s[q_start..];
        let q = &q[..q.find('#').unwrap_or(q.len())];
        let mut offset = q_start;
        for pair in q.split('&') {
            if let Some((name, value)) = pair.split_once('=') {
                let v_start = offset + name.len() + 1;
                parts
                    .query
                    .push((name.to_ascii_lowercase(), (v_start, v_start + value.len())));
            }
            offset += pair.len() + 1;
        }
    }
    Some(parts)
}

fn is_uuid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, n)| g.len() == n && g.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Segmento de caminho que é id: número ou UUID. É o que muda entre uma
/// chamada e outra do mesmo endpoint.
fn is_id(segment: &str) -> bool {
    (!segment.is_empty() && segment.chars().all(|c| c.is_ascii_digit())) || is_uuid(segment)
}

/// Segmento de caminho com cara de token (webhook do Slack, do Discord): longo
/// e com classes de caractere misturadas. UUID e hash hexadecimal não contam.
fn is_opaque(segment: &str) -> bool {
    let n = segment.len();
    if n < 20
        || is_uuid(segment)
        || !segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    {
        return false;
    }
    let lower = segment.chars().any(|c| c.is_ascii_lowercase());
    let upper = segment.chars().any(|c| c.is_ascii_uppercase());
    let digit = segment.chars().any(|c| c.is_ascii_digit());
    let letter = lower || upper;
    let hex = segment.chars().all(|c| c.is_ascii_hexdigit());
    (lower && upper && digit) || (n >= 32 && letter && digit && !hex)
}

/// Onde começa o segredo num segmento de caminho: o segmento inteiro quando
/// ele é opaco, ou depois do `bot` no token de bot do Telegram
/// (`bot<dígitos>:<token>`, que o `:` tiraria do [`is_opaque`]).
fn opaque_from(segment: &str) -> Option<usize> {
    if is_opaque(segment) {
        return Some(0);
    }
    let rest = segment.strip_prefix("bot")?;
    let (id, token) = rest.split_once(':')?;
    let telegram = !id.is_empty()
        && id.chars().all(|c| c.is_ascii_digit())
        && token.len() >= 20
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    telegram.then_some(3)
}

/// Clientes do MySQL, onde `-p<senha>` vem colado.
fn is_mysql(command: &str) -> bool {
    matches!(
        command.rsplit('/').next(),
        Some("mysql" | "mysqldump" | "mysqladmin" | "mariadb" | "mariadb-dump")
    )
}

/// "O mesmo curl": método, host e caminho, com os ids do caminho iguais entre
/// si. `GET api.exemplo.dev/v1/pedidos/:id`. Query, cabeçalhos e corpo ficam
/// de fora — o segredo mora neles, e o endpoint é o mesmo.
///
/// `None` para tudo que não é `curl` com URL: só ele recebe o convite.
pub fn signature(command: &str) -> Option<String> {
    let words = split(command);
    let curl = parse_curl(&words)?;
    let (w, at) = curl.url?;
    let url = &words[w].value[at..];
    let parts = parse_url(url)?;
    let host = url[parts.host.0..parts.host.1].to_ascii_lowercase();
    let mut path = String::new();
    for (a, b) in &parts.segments {
        let seg = &url[*a..*b];
        path.push('/');
        path.push_str(if is_id(seg) {
            ":id"
        } else if opaque_from(seg).is_some() {
            // Token de webhook no caminho: nem o disco da recusa o vê.
            ":secret"
        } else {
            seg
        });
    }
    if path.is_empty() {
        path.push('/');
    }
    let sig = format!("{} {host}{path}", curl.method);
    // A assinatura vai para o disco na recusa: o redator passa nela também.
    Some(redact::redact(&sig).into_owned())
}

/// O snippet já cobre esse `curl`? Os campos do snippet (`{{host}}`,
/// `{{id}}`) casam com qualquer valor naquela posição. Sem isto, quem salvou o
/// snippet e ainda digita o `curl` inteiro de vez em quando seria convidado de
/// novo.
pub fn covers(snippet_command: &str, sig: &str) -> bool {
    const HOLE: &str = "tybahole0";
    let values: Vec<(String, String)> = super::placeholders(snippet_command)
        .into_iter()
        .map(|p| (p.name, format!("{HOLE}.x")))
        .collect();
    let rendered = super::render(snippet_command, &values);
    let Some(pattern) = signature(&rendered) else {
        return false;
    };
    let (pm, prest) = pattern.split_once(' ').unwrap_or((&pattern, ""));
    let (sm, srest) = sig.split_once(' ').unwrap_or((sig, ""));
    if pm != sm {
        return false;
    }
    let p: Vec<&str> = prest.split('/').collect();
    let s: Vec<&str> = srest.split('/').collect();
    p.len() == s.len() && p.iter().zip(&s).all(|(a, b)| a == b || a.starts_with(HOLE))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    Secret,
    Host,
    Id,
}

/// Um trecho do comando que pode virar campo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    pub kind: FieldKind,
    /// O placeholder que ele vira: `token`, `host`, `id`, `id2`…
    pub name: String,
    /// De onde veio, em texto técnico (não traduzido): `Authorization: Bearer`,
    /// `-u ana`, `api_key=`, `/pedidos/…`.
    pub detail: String,
    /// O valor como aparece no diálogo. Segredo vem mascarado do core: o
    /// webview nunca recebe o segredo inteiro.
    pub value: String,
    /// Para segredo: a variável de ambiente sugerida (`API_TOKEN`).
    pub env: Option<String>,
    #[serde(skip)]
    raw: (usize, usize, Quote),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    /// Alias sugerido (`/pedidos/` → `pedido`). Vazio quando não há o que
    /// sugerir — o dono escreve.
    pub alias: String,
    pub fields: Vec<Field>,
}

/// O que o dono escolheu para cada campo, na ordem de [`Suggestion::fields`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    /// Vira `{{nome}}`.
    Field,
    /// Vira `$VARIAVEL` — só segredo.
    Env,
    /// Fica como está — nunca segredo.
    Fixed,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SuggestError {
    #[error("segredo num trecho com aspas misturadas: edite o snippet em Configurações")]
    Unmappable,
    #[error("o número de escolhas não bate com os campos")]
    Choices,
    #[error("segredo não pode ficar fixo no snippet")]
    FixedSecret,
    #[error("só segredo pode virar variável de ambiente")]
    EnvNotSecret,
    #[error("o comando ainda tem um segredo fora de campo")]
    SecretLeft,
}

/// Nome de cabeçalho, parâmetro, campo de corpo ou variável cujo valor é
/// segredo: `X-Api-Key`, `Ocp-Apim-Subscription-Key`, `private_token`,
/// `client_secret`, `PGPASSWORD`, `Cookie`. Errar para este lado só deixa um
/// campo a mais pedido na hora; errar para o outro grava o segredo.
fn secret_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let whole = [
        "token",
        "secret",
        "passw",
        "pwd",
        "session",
        "signature",
        "apikey",
        "cookie",
        "credential",
    ];
    if whole.iter().any(|k| n.contains(k)) {
        return true;
    }
    n.split(|c: char| !c.is_ascii_alphanumeric()).any(|part| {
        matches!(part, "pass" | "auth" | "sig" | "key" | "pin" | "otp")
            || part.ends_with("key")
            || part.starts_with("authoriz")
            || part.starts_with("authent")
    })
}

/// Os pares `nome=valor` de um corpo de formulário (`a=1&senha=x`) e os
/// `"nome": "valor"` de um JSON, como (nome, início e fim do valor).
fn body_pairs(body: &str) -> Vec<(String, usize, usize)> {
    static JSON_PAIR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#""((?:[^"\\]|\\.)*)"\s*:\s*"((?:[^"\\]|\\.)*)""#).unwrap()
    });
    if body.trim_start().starts_with(['{', '[']) {
        return JSON_PAIR
            .captures_iter(body)
            .map(|c| {
                let v = c.get(2).unwrap();
                (c[1].to_string(), v.start(), v.end())
            })
            .collect();
    }
    let mut out = Vec::new();
    let mut offset = 0;
    for pair in body.split('&') {
        if let Some((name, value)) = pair.split_once('=') {
            let a = offset + name.len() + 1;
            out.push((name.trim().to_string(), a, a + value.len()));
        }
        offset += pair.len() + 1;
    }
    out
}

/// Mostra o começo de um segredo longo e mascara o resto; curto ou já redigido
/// sai todo mascarado.
fn mask(value: &str) -> String {
    const DOTS: &str = "••••••••";
    if value == REDACTION_MARK || value.chars().count() < 12 {
        return DOTS.into();
    }
    let head: String = value.chars().take(4).collect();
    format!("{head}{DOTS}")
}

/// `api.exemplo.dev` → `API`, para a variável sugerida (`API_TOKEN`).
fn env_prefix(host: Option<&str>) -> String {
    let label = host
        .and_then(|h| h.split('.').next())
        .map(|l| {
            l.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        })
        .filter(|l| l.starts_with(|c: char| c.is_ascii_alphabetic()))
        .unwrap_or_default();
    if label.is_empty() || label == "LOCALHOST" || label == "WWW" {
        "API".into()
    } else {
        label
    }
}

/// `/v1/pedidos/4821` → `pedido`: o último trecho do caminho que não é id nem
/// versão, no singular ingênuo.
fn alias_from(path_segments: &[&str], host: Option<&str>) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| c.to_ascii_lowercase())
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect()
    };
    let is_version = |s: &str| {
        s.len() >= 2 && s.starts_with(['v', 'V']) && s[1..].chars().all(|c| c.is_ascii_digit())
    };
    let picked = path_segments
        .iter()
        .rev()
        .find(|s| !is_id(s) && !is_version(s) && !clean(s).is_empty())
        .map(|s| clean(s));
    let mut alias = match picked {
        Some(a) => a,
        None => {
            return host
                .map(|h| clean(h.split('.').next().unwrap_or("")))
                .unwrap_or_default()
        }
    };
    if alias.len() > 3 && alias.ends_with('s') && !alias.ends_with("ss") {
        alias.pop();
    }
    alias
}

/// Trechos de valor onde o redator do core reconhece segredo, além do que já
/// foi achado pela forma (`[REDACTED]` do bloco, `sk-…`, JWT). Corta o valor
/// nos separadores comuns de cabeçalho e de query e pergunta pedaço a pedaço.
fn pattern_secrets(value: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    let is_sep =
        |c: char| c.is_whitespace() || matches!(c, ':' | ',' | ';' | '&' | '=' | '?' | '"' | '\'');
    let check = |a: usize, b: usize, out: &mut Vec<(usize, usize)>| {
        let piece = &value[a..b];
        if piece == REDACTION_MARK || redact::contains_secret(piece) {
            out.push((a, b));
        }
    };
    for (i, c) in value.char_indices() {
        if is_sep(c) {
            if let Some(s) = start.take() {
                check(s, i, &mut out);
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        check(s, value.len(), &mut out);
    }
    // `[REDACTED]` tem colchete, e o separador não o corta: procura a marca
    // também como substring.
    let mut from = 0;
    while let Some(p) = value[from..].find(REDACTION_MARK) {
        let a = from + p;
        let b = a + REDACTION_MARK.len();
        if !out.iter().any(|(x, y)| *x <= a && b <= *y) {
            out.push((a, b));
        }
        from = b;
    }
    out
}

/// Os campos sugeridos para salvar `command` como snippet: segredos, host e
/// ids do caminho (estes dois só no `curl`). Ordem do quadro B: segredo
/// primeiro, depois host, depois ids.
pub fn suggest(command: &str) -> Result<Suggestion, SuggestError> {
    let words = split(command);
    let curl = parse_curl(&words);
    // (palavra, início e fim no valor, detalhe)
    let mut secrets: Vec<(usize, usize, usize, String)> = Vec::new();
    // A variável sugerida quando o segredo já vinha de uma (`PGPASSWORD=…`).
    let mut env_names: Vec<((usize, usize), String)> = Vec::new();
    for (w, word) in words.iter().enumerate().take(command_at(&words)) {
        let name_len = assignment(word).unwrap_or(0);
        let name = &word.value[..name_len];
        if secret_name(name) && word.value.len() > name_len + 1 {
            secrets.push((w, name_len + 1, word.value.len(), format!("{name}=")));
            env_names.push(((w, name_len + 1), name.to_string()));
        }
    }
    let mut host: Option<(usize, usize, usize)> = None;
    let mut ids: Vec<(usize, usize, usize, String)> = Vec::new();
    let mut host_text: Option<String> = None;
    let mut path: Vec<String> = Vec::new();

    if let Some(curl) = &curl {
        for opt in &curl.opts {
            let value = &words[opt.word].value;
            let v = &value[opt.at..];
            match opt.name.as_str() {
                "-H" | "--header" | "--proxy-header" => {
                    let Some((name, rest)) = v.split_once(':') else {
                        continue;
                    };
                    let lead = rest.len() - rest.trim_start().len();
                    let body_at = opt.at + name.len() + 1 + lead;
                    let body = rest.trim_start();
                    if body.is_empty() {
                        continue;
                    }
                    let lname = name.trim().to_ascii_lowercase();
                    if lname == "authorization" || lname == "proxy-authorization" {
                        // `Bearer xyz`: o esquema fica, a credencial vira campo.
                        match body.split_once(' ') {
                            Some((scheme, cred)) if !cred.trim().is_empty() => {
                                let skip =
                                    scheme.len() + 1 + (cred.len() - cred.trim_start().len());
                                let cred = cred.trim();
                                let a = body_at + skip;
                                secrets.push((
                                    opt.word,
                                    a,
                                    a + cred.len(),
                                    format!("{}: {scheme}", name.trim()),
                                ));
                            }
                            _ => secrets.push((
                                opt.word,
                                body_at,
                                body_at + body.trim_end().len(),
                                name.trim().to_string(),
                            )),
                        }
                    } else if secret_name(&lname) {
                        secrets.push((
                            opt.word,
                            body_at,
                            body_at + body.trim_end().len(),
                            name.trim().to_string(),
                        ));
                    }
                }
                "-u" | "--user" | "-U" | "--proxy-user" => {
                    if let Some((user, pass)) = v.split_once(':') {
                        if !pass.is_empty() {
                            let a = opt.at + user.len() + 1;
                            secrets.push((
                                opt.word,
                                a,
                                a + pass.len(),
                                format!("{} {user}", opt.name),
                            ));
                        }
                    }
                }
                "--oauth2-bearer" | "--pass" | "--proxy-pass" if !v.is_empty() => {
                    secrets.push((opt.word, opt.at, value.len(), opt.name.clone()));
                }
                // `-b 'sessao=…'`; sem `=` é o arquivo de cookies.
                "-b" | "--cookie" if v.contains('=') => {
                    secrets.push((opt.word, opt.at, value.len(), opt.name.clone()));
                }
                // `-E cert.pem:senha` (o `C:` de um caminho do Windows não é).
                "-E" | "--cert" => {
                    let drive = v.len() > 2
                        && v.as_bytes()[1] == b':'
                        && v.as_bytes()[0].is_ascii_alphabetic();
                    let from = if drive { 2 } else { 0 };
                    if let Some(colon) = v[from..].find(':') {
                        let a = opt.at + from + colon + 1;
                        if a < value.len() {
                            secrets.push((opt.word, a, value.len(), format!("{} …:", opt.name)));
                        }
                    }
                }
                name if DATA.contains(&name) && !v.starts_with('@') => {
                    // `-F nome=valor;type=…`: o `;` fecha o valor no `-F`.
                    let body = if matches!(name, "-F" | "--form") {
                        &v[..v.find(';').unwrap_or(v.len())]
                    } else {
                        v
                    };
                    for (field, a, b) in body_pairs(body) {
                        if secret_name(&field) && b > a && !body[a..b].starts_with('@') {
                            secrets.push((
                                opt.word,
                                opt.at + a,
                                opt.at + b,
                                format!("{name} {field}"),
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some((w, at)) = curl.url {
            let url = &words[w].value[at..];
            if let Some(parts) = parse_url(url) {
                if let Some((a, b)) = parts.password {
                    secrets.push((w, at + a, at + b, "user:…@".into()));
                }
                for (name, (a, b)) in &parts.query {
                    if secret_name(name) && b > a {
                        secrets.push((w, at + a, at + b, format!("{name}=")));
                    }
                }
                host = Some((w, at + parts.host.0, at + parts.host.1));
                host_text = Some(url[parts.host.0..parts.host.1].to_string());
                let mut prev = "";
                for (a, b) in &parts.segments {
                    let seg = &url[*a..*b];
                    path.push(seg.to_string());
                    if is_id(seg) {
                        ids.push((w, at + a, at + b, format!("/{prev}/…")));
                    } else if let Some(off) = opaque_from(seg) {
                        secrets.push((w, at + a + off, at + b, format!("/{prev}/…")));
                    }
                    prev = seg;
                }
            }
        }
    }
    // Em qualquer comando: `--password=…` (opção longa com nome de segredo e
    // valor colado) e o `-p<senha>` dos clientes do MySQL.
    let start = command_at(&words);
    let mysql = words.get(start).is_some_and(|w| is_mysql(&w.value));
    for (w, word) in words.iter().enumerate().skip(start + 1) {
        let v = word.value.as_str();
        let found = if let Some((name, value)) =
            v.strip_prefix("--").and_then(|l| l.split_once('='))
        {
            (secret_name(name) && !value.is_empty()).then(|| (name.len() + 3, format!("--{name}=")))
        } else if mysql && v.len() > 2 && v.starts_with("-p") && !v.starts_with("--") {
            Some((2, "-p".to_string()))
        } else {
            None
        };
        if let Some((a, detail)) = found {
            let overlaps = secrets
                .iter()
                .any(|(sw, sa, sb, _)| *sw == w && a < *sb && *sa < v.len());
            if !overlaps {
                secrets.push((w, a, v.len(), detail));
            }
        }
    }
    // O que o redator reconhece, em qualquer palavra de qualquer comando.
    for (w, word) in words.iter().enumerate() {
        for (a, b) in pattern_secrets(&word.value) {
            let overlaps = secrets
                .iter()
                .any(|(sw, sa, sb, _)| *sw == w && a < *sb && *sa < b);
            if !overlaps {
                secrets.push((w, a, b, String::new()));
            }
        }
    }
    secrets.sort_by_key(|(w, a, _, _)| (*w, *a));

    let env = env_prefix(host_text.as_deref());
    let mut fields = Vec::new();
    for (n, (w, a, b, detail)) in secrets.iter().enumerate() {
        let raw = words[*w]
            .raw_range(*a, *b)
            .ok_or(SuggestError::Unmappable)?;
        let suffix = if n == 0 {
            String::new()
        } else {
            (n + 1).to_string()
        };
        fields.push(Field {
            kind: FieldKind::Secret,
            name: format!("token{suffix}"),
            detail: detail.clone(),
            value: mask(&words[*w].value[*a..*b]),
            env: Some(
                env_names
                    .iter()
                    .find(|(at, _)| *at == (*w, *a))
                    .map(|(_, name)| name.clone())
                    .unwrap_or_else(|| {
                        if n == 0 {
                            format!("{env}_TOKEN")
                        } else {
                            format!("{env}_TOKEN_{}", n + 1)
                        }
                    }),
            ),
            raw,
        });
    }
    let inside_secret = |w: usize, a: usize, b: usize| {
        secrets
            .iter()
            .any(|(sw, sa, sb, _)| *sw == w && a < *sb && *sa < b)
    };
    if let Some((w, a, b)) = host {
        if !inside_secret(w, a, b) {
            if let Some(raw) = words[w].raw_range(a, b) {
                fields.push(Field {
                    kind: FieldKind::Host,
                    name: "host".into(),
                    detail: String::new(),
                    value: words[w].value[a..b].to_string(),
                    env: None,
                    raw,
                });
            }
        }
    }
    let mut n = 0;
    for (w, a, b, detail) in &ids {
        if inside_secret(*w, *a, *b) {
            continue;
        }
        let Some(raw) = words[*w].raw_range(*a, *b) else {
            continue;
        };
        n += 1;
        fields.push(Field {
            kind: FieldKind::Id,
            name: if n == 1 {
                "id".into()
            } else {
                format!("id{n}")
            },
            detail: detail.clone(),
            value: words[*w].value[*a..*b].to_string(),
            env: None,
            raw,
        });
    }
    let alias = if curl.is_some() {
        let segs: Vec<&str> = path.iter().map(String::as_str).collect();
        alias_from(&segs, host_text.as_deref())
    } else {
        String::new()
    };
    Ok(Suggestion { alias, fields })
}

/// O comando que fica salvo, com as escolhas do dono aplicadas.
///
/// Recusa segredo fixo e variável de ambiente fora de segredo, e confere no
/// fim que nenhum segredo reconhecível sobrou no texto.
pub fn apply(
    command: &str,
    suggestion: &Suggestion,
    choices: &[Choice],
) -> Result<String, SuggestError> {
    if choices.len() != suggestion.fields.len() {
        return Err(SuggestError::Choices);
    }
    // `(início, fim, texto)`. O segundo texto é a sonda: o mesmo comando com
    // os campos vazios, onde se confere que não sobrou segredo — no salvo,
    // `https://ana:{{token}}@…` pareceria senha de URL ao redator.
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for (field, choice) in suggestion.fields.iter().zip(choices) {
        let (start, end, quote) = field.raw;
        let text = match (field.kind, choice) {
            (FieldKind::Secret, Choice::Fixed) => return Err(SuggestError::FixedSecret),
            (_, Choice::Fixed) => continue,
            // Segredo fora de aspas ganha aspas simples: nada do valor
            // colado ali (`!`, `~`, glob) chega a ser lido pelo shell.
            (FieldKind::Secret, Choice::Field) if quote == Quote::None => {
                format!("'{{{{{}}}}}'", field.name)
            }
            (_, Choice::Field) => format!("{{{{{}}}}}", field.name),
            (FieldKind::Secret, Choice::Env) => {
                let var = field.env.clone().unwrap_or_else(|| "API_TOKEN".into());
                match quote {
                    // Aspas simples não expandem: fecha, lê a variável entre
                    // aspas duplas e reabre.
                    Quote::Single => format!("'\"${var}\"'"),
                    Quote::Double => {
                        let glued = command[end..]
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                        if glued {
                            format!("${{{var}}}")
                        } else {
                            format!("${var}")
                        }
                    }
                    // Fora de aspas, entre aspas duplas: sem quebra em palavras.
                    Quote::None => format!("\"${var}\""),
                }
            }
            (_, Choice::Env) => return Err(SuggestError::EnvNotSecret),
        };
        edits.push((start, end, text));
    }
    edits.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
    let mut out = command.to_string();
    let mut probe = command.to_string();
    for (start, end, text) in edits {
        out.replace_range(start..end, &text);
        probe.replace_range(start..end, "");
    }
    if probe.contains(REDACTION_MARK) || redact::contains_secret(&probe) {
        return Err(SuggestError::SecretLeft);
    }
    Ok(out)
}

/// O convite do quadro A, para o bloco que acabou de rodar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Invite {
    pub block_id: u64,
    /// Quantas vezes o mesmo curl rodou, esta inclusa ("Rodou 2 vezes").
    pub count: u32,
    /// Há segredo no comando ("· sem o token").
    pub secret: bool,
}

/// Quantas vezes cada assinatura rodou desde que o app abriu. O histórico
/// sozinho não basta: ele não grava a repetição seguida do mesmo comando, que
/// é justamente o caso mais comum do curl repetido.
#[derive(Default)]
pub struct Seen(parking_lot::Mutex<std::collections::HashMap<String, u32>>);

impl Seen {
    pub fn bump(&self, sig: &str) -> u32 {
        let mut map = self.0.lock();
        let n = map.entry(sig.to_string()).or_insert(0);
        *n += 1;
        *n
    }
}

static SEEN: std::sync::LazyLock<Seen> = std::sync::LazyLock::new(Seen::default);

/// A partir de quantas execuções o convite aparece (decisão do dono, 10/12:
/// na segunda).
pub const INVITE_AT: u32 = 2;

/// A contagem do convite: o que rodou nesta abertura do app ou o histórico de
/// antes mais esta — o maior, porque os dois se sobrepõem.
pub fn invite_count(this_run: u32, earlier_in_history: usize) -> u32 {
    this_run.max(
        u32::try_from(earlier_in_history)
            .unwrap_or(u32::MAX)
            .saturating_add(1),
    )
}

/// O bloco que acabou de rodar merece o convite? Só `curl`, a partir da
/// segunda vez do mesmo, sem recusa gravada e sem snippet que já o cubra.
/// `command` é o do bloco, já redigido: a assinatura não precisa do segredo.
pub fn invite_for(
    store: &crate::session::store::Store,
    command: &str,
    started_at_ms: i64,
    block_id: u64,
) -> Option<Invite> {
    let sig = signature(command)?;
    let this_run = SEEN.bump(&sig);
    let earlier = store
        .curl_history_before(started_at_ms, 500)
        .unwrap_or_default()
        .iter()
        .filter(|c| signature(c).as_deref() == Some(sig.as_str()))
        .count();
    let count = invite_count(this_run, earlier);
    if count < INVITE_AT || store.snippet_invite_refused(&sig).unwrap_or(true) {
        return None;
    }
    let covered = store
        .list_snippets()
        .unwrap_or_default()
        .iter()
        .any(|s| covers(&s.command, &sig));
    if covered {
        return None;
    }
    let secret = suggest(command)
        .map(|s| s.fields.iter().any(|f| f.kind == FieldKind::Secret))
        .unwrap_or(true);
    Some(Invite {
        block_id,
        count,
        secret,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Tudo sintético: host fictício e tokens que se denunciam como falsos. As
    // credenciais entram por constante e `format!`: escritas por extenso
    // dentro de um `curl`, o gitleaks do CI as leria como vazamento.
    const TOKEN: &str = "tok_falso_0000aaaa1111";
    const USER_PASS: &str = "ana:senha-falsa";
    fn curl_pedido(id: &str) -> String {
        format!(
            "curl -s -H \"Authorization: Bearer {TOKEN}\" https://api.exemplo.dev/v1/pedidos/{id}"
        )
    }

    #[test]
    fn same_endpoint_with_other_id_is_the_same_curl() {
        let a = signature(&curl_pedido("4821")).unwrap();
        let b = signature(&curl_pedido("77")).unwrap();
        assert_eq!(a, "GET api.exemplo.dev/v1/pedidos/:id");
        assert_eq!(a, b);
        let uuid = signature(
            "curl https://API.exemplo.dev/v1/pedidos/0f8fad5b-d9cb-469f-a165-70867728950e?x=1",
        )
        .unwrap();
        assert_eq!(uuid, a, "uuid, host em maiúscula e query não mudam o curl");
    }

    #[test]
    fn method_host_and_path_tell_curls_apart() {
        let get = signature("curl https://api.exemplo.dev/v1/pedidos").unwrap();
        let post = signature("curl -X POST https://api.exemplo.dev/v1/pedidos").unwrap();
        let data = signature("curl -d '{}' https://api.exemplo.dev/v1/pedidos").unwrap();
        let glued = signature("curl -sXPOST https://api.exemplo.dev/v1/pedidos").unwrap();
        let head = signature("curl -I https://api.exemplo.dev/v1/pedidos").unwrap();
        assert_eq!(get, "GET api.exemplo.dev/v1/pedidos");
        assert_eq!(post, "POST api.exemplo.dev/v1/pedidos");
        assert_eq!(data, post, "corpo sem -X é POST");
        assert_eq!(glued, post);
        assert_eq!(head, "HEAD api.exemplo.dev/v1/pedidos");
        assert_ne!(
            get,
            signature("curl https://outro.exemplo.dev/v1/pedidos").unwrap()
        );
        assert_ne!(
            get,
            signature("curl https://api.exemplo.dev/v1/clientes").unwrap()
        );
    }

    #[test]
    fn only_curl_with_a_url_has_a_signature() {
        assert_eq!(signature("wget https://api.exemplo.dev/x"), None);
        assert_eq!(signature("curl --version"), None);
        assert_eq!(signature("echo curl https://api.exemplo.dev"), None);
        assert_eq!(
            signature("curl -s api.exemplo.dev/health | jq .").as_deref(),
            Some("GET api.exemplo.dev/health")
        );
        assert_eq!(
            signature("/usr/bin/curl --url https://api.exemplo.dev/").as_deref(),
            Some("GET api.exemplo.dev/")
        );
    }

    #[test]
    fn signature_never_carries_the_secret() {
        let sig = signature("curl https://ana:segredo-falso@api.exemplo.dev/v1?token=abc").unwrap();
        assert_eq!(sig, "GET api.exemplo.dev/v1");
        // Redigido também: um caminho com chave reconhecível não vai ao disco.
        let sig =
            signature("curl https://api.exemplo.dev/hooks/sk-falso000000000000000000000").unwrap();
        assert!(!sig.contains("sk-falso"), "{sig}");
    }

    #[test]
    fn a_saved_snippet_covers_its_curl() {
        let snippet =
            "curl -s -H \"Authorization: Bearer {{token}}\" https://{{host}}/v1/pedidos/{{id}}";
        let sig = signature(&curl_pedido("4821")).unwrap();
        assert!(covers(snippet, &sig));
        let fixed = "curl -s https://api.exemplo.dev/v1/pedidos/{{id}}";
        assert!(covers(fixed, &sig));
        assert!(!covers(
            "curl https://api.exemplo.dev/v1/clientes/{{id}}",
            &sig
        ));
        assert!(!covers(
            "curl -X DELETE https://api.exemplo.dev/v1/pedidos/{{id}}",
            &sig
        ));
        assert!(!covers("git status", &sig));
    }

    fn kinds(s: &Suggestion) -> Vec<(FieldKind, &str, &str)> {
        s.fields
            .iter()
            .map(|f| (f.kind, f.name.as_str(), f.detail.as_str()))
            .collect()
    }

    #[test]
    fn suggests_secret_host_and_id_like_the_board() {
        let s = suggest(&curl_pedido("4821")).unwrap();
        assert_eq!(s.alias, "pedido");
        assert_eq!(
            kinds(&s),
            vec![
                (FieldKind::Secret, "token", "Authorization: Bearer"),
                (FieldKind::Host, "host", ""),
                (FieldKind::Id, "id", "/pedidos/…"),
            ]
        );
        assert_eq!(s.fields[0].env.as_deref(), Some("API_TOKEN"));
        assert_eq!(s.fields[1].value, "api.exemplo.dev");
        assert_eq!(s.fields[2].value, "4821");
    }

    #[test]
    fn secret_reaches_the_webview_masked() {
        let s = suggest(&curl_pedido("1")).unwrap();
        assert_eq!(s.fields[0].value, "tok_••••••••");
        assert!(!s.fields[0].value.contains(TOKEN));
        let short = suggest(&format!("curl -u {} https://api.exemplo.dev/", "ana:abc")).unwrap();
        assert_eq!(short.fields[0].value, "••••••••");
    }

    #[test]
    fn apply_builds_the_saved_command_of_the_board() {
        let cmd = curl_pedido("4821");
        let s = suggest(&cmd).unwrap();
        let saved = apply(&cmd, &s, &[Choice::Field, Choice::Fixed, Choice::Field]).unwrap();
        assert_eq!(
            saved,
            "curl -s -H \"Authorization: Bearer {{token}}\" https://api.exemplo.dev/v1/pedidos/{{id}}"
        );
        let env = apply(&cmd, &s, &[Choice::Env, Choice::Field, Choice::Fixed]).unwrap();
        assert_eq!(
            env,
            "curl -s -H \"Authorization: Bearer $API_TOKEN\" https://{{host}}/v1/pedidos/4821"
        );
    }

    #[test]
    fn a_secret_can_never_stay_fixed() {
        let cmd = curl_pedido("4821");
        let s = suggest(&cmd).unwrap();
        assert_eq!(
            apply(&cmd, &s, &[Choice::Fixed, Choice::Fixed, Choice::Fixed]),
            Err(SuggestError::FixedSecret)
        );
        assert_eq!(
            apply(&cmd, &s, &[Choice::Field, Choice::Env, Choice::Fixed]),
            Err(SuggestError::EnvNotSecret)
        );
        assert_eq!(
            apply(&cmd, &s, &[Choice::Field]),
            Err(SuggestError::Choices)
        );
    }

    #[test]
    fn env_inside_single_quotes_still_expands() {
        let cmd = format!("curl -H 'Authorization: Bearer {TOKEN}' https://api.exemplo.dev/x");
        let s = suggest(&cmd).unwrap();
        let out = apply(&cmd, &s, &[Choice::Env, Choice::Fixed]).unwrap();
        assert_eq!(
            out,
            "curl -H 'Authorization: Bearer '\"$API_TOKEN\"'' https://api.exemplo.dev/x"
        );
    }

    #[test]
    fn finds_user_password_query_and_url_secrets() {
        let cmd = format!(
            "curl -u {USER_PASS} https://bob:outra-falsa@api.exemplo.dev/v1/itens?api_key=chave-falsa&page=2"
        );
        let s = suggest(&cmd).unwrap();
        assert_eq!(
            kinds(&s),
            vec![
                (FieldKind::Secret, "token", "-u ana"),
                (FieldKind::Secret, "token2", "user:…@"),
                (FieldKind::Secret, "token3", "api_key="),
                (FieldKind::Host, "host", ""),
            ]
        );
        let out = apply(
            &cmd,
            &s,
            &[Choice::Field, Choice::Field, Choice::Env, Choice::Fixed],
        )
        .unwrap();
        assert_eq!(
            out,
            concat!(
                "curl -u ana",
                ":'{{token}}' https://bob:'{{token2}}'@api.exemplo.dev/v1/itens?api_key=\"$API_TOKEN_3\"&page=2"
            )
        );
        assert_eq!(s.alias, "iten");
    }

    #[test]
    fn redacted_block_command_still_gets_a_secret_field() {
        // O comando do bloco já chega redigido: a marca é o segredo.
        let cmd =
            format!("curl -H \"X-Api-Key: {REDACTION_MARK}\" https://api.exemplo.dev/v1/pedidos/9");
        let s = suggest(&cmd).unwrap();
        assert_eq!(s.fields[0].kind, FieldKind::Secret);
        assert_eq!(s.fields[0].value, "••••••••");
        let out = apply(&cmd, &s, &[Choice::Field, Choice::Fixed, Choice::Fixed]).unwrap();
        assert!(out.contains("X-Api-Key: {{token}}"), "{out}");
    }

    #[test]
    fn any_command_gets_the_secrets_the_redactor_knows() {
        let cmd = "deploy --chave sk-falso000000000000000000000 --env prod";
        let s = suggest(cmd).unwrap();
        assert_eq!(s.alias, "");
        assert_eq!(kinds(&s), vec![(FieldKind::Secret, "token", "")]);
        assert_eq!(
            apply(cmd, &s, &[Choice::Field]).unwrap(),
            "deploy --chave '{{token}}' --env prod"
        );
        let plain = suggest("kubectl -n teste logs deploy/api").unwrap();
        assert!(plain.fields.is_empty());
    }

    #[test]
    fn secret_across_mixed_quotes_is_refused_not_saved() {
        let cmd = "curl -H \"Authorization: Bearer tok_falso_\"0000aaaa https://api.exemplo.dev/";
        assert_eq!(suggest(cmd), Err(SuggestError::Unmappable));
    }

    #[test]
    fn invite_counts_this_run_and_history() {
        let seen = Seen::default();
        assert_eq!(seen.bump("a"), 1);
        assert_eq!(seen.bump("a"), 2);
        assert_eq!(seen.bump("b"), 1);
        // Primeira vez em tudo: sem convite.
        assert_eq!(invite_count(1, 0), 1);
        // Rodou ontem e roda agora: segunda vez.
        assert_eq!(invite_count(1, 1), INVITE_AT);
        // Duas seguidas agora (o histórico não grava a repetida).
        assert_eq!(invite_count(2, 1), 2);
        assert_eq!(invite_count(3, 1), 3);
    }

    #[test]
    fn invite_only_for_the_second_curl_not_refused_nor_saved() {
        let store = crate::session::store::Store::open_in_memory().unwrap();
        let record = |cmd: &str, at: i64| crate::history::CommandRecord {
            session_id: "s1".into(),
            cwd: None,
            command: cmd.into(),
            exit_code: Some(0),
            started_at_ms: at,
            duration_ms: None,
            host_id: None,
        };
        // Endpoint próprio do teste: o contador da abertura é global.
        let first = "curl https://api.exemplo.dev/teste-convite/1";
        let again = "curl https://api.exemplo.dev/teste-convite/2";
        store.insert_command(&record(first, 10)).unwrap();
        let invite = invite_for(&store, again, 20, 7).expect("segunda vez convida");
        assert_eq!(invite.block_id, 7);
        assert!(invite.count >= INVITE_AT);
        assert!(!invite.secret);
        assert_eq!(invite_for(&store, "ls -la", 20, 8), None);

        let sig = signature(again).unwrap();
        store.refuse_snippet_invite(&sig).unwrap();
        assert_eq!(invite_for(&store, again, 30, 9), None, "recusado não volta");
        store.delete_snippet_invite_refusal(&sig).unwrap();

        store
            .save_snippet(&crate::snippet::Snippet {
                id: "s".into(),
                name: "conv".into(),
                command: "curl https://{{host}}/teste-convite/{{id}}".into(),
                description: None,
                tags: Vec::new(),
                source: crate::snippet::Source::Local,
            })
            .unwrap();
        assert_eq!(invite_for(&store, again, 40, 10), None, "já é snippet");
    }

    /// Os campos de segredo de `cmd`, como (detalhe, valor cru).
    fn secrets_of(cmd: &str) -> Vec<(String, String)> {
        let s = suggest(cmd).unwrap();
        s.fields
            .iter()
            .filter(|f| f.kind == FieldKind::Secret)
            .map(|f| (f.detail.clone(), cmd[f.raw.0..f.raw.1].to_string()))
            .collect()
    }

    /// Cada forma vira campo de segredo obrigatório (nunca fixo), e o que
    /// sobra no comando salvo não tem o token.
    #[test]
    fn every_secret_form_becomes_a_mandatory_field() {
        let cases: Vec<(String, &str)> = vec![
            (format!("curl -H 'Cookie: sessao={TOKEN}' https://api.exemplo.dev/x"), "Cookie"),
            (format!("curl -b 'sessao={TOKEN}' https://api.exemplo.dev/x"), "-b"),
            (format!("curl --cookie sessao={TOKEN} https://api.exemplo.dev/x"), "--cookie"),
            (format!("curl -d 'user=ana&password={TOKEN}' https://api.exemplo.dev/x"), "-d password"),
            (format!("curl --data-urlencode client_secret={TOKEN} https://api.exemplo.dev/x"), "--data-urlencode client_secret"),
            (format!("curl -F 'api_key={TOKEN};type=text/plain' https://api.exemplo.dev/x"), "-F api_key"),
            (format!("curl --json '{{\"user\":\"ana\",\"token\":\"{TOKEN}\"}}' https://api.exemplo.dev/x"), "--json token"),
            (format!("curl -d '{{\"secret\": \"{TOKEN}\"}}' https://api.exemplo.dev/x"), "-d secret"),
            (format!("curl 'https://api.exemplo.dev/x?private_token={TOKEN}'"), "private_token="),
            (format!("curl 'https://api.exemplo.dev/x?client_secret={TOKEN}&a=1'"), "client_secret="),
            (format!("curl 'https://api.exemplo.dev/x?refresh_token={TOKEN}'"), "refresh_token="),
            (format!("curl 'https://api.exemplo.dev/x?sig={TOKEN}'"), "sig="),
            (format!("curl -H 'Ocp-Apim-Subscription-Key: {TOKEN}' https://api.exemplo.dev/x"), "Ocp-Apim-Subscription-Key"),
            (format!("curl -H 'X-Session-Id: {TOKEN}' https://api.exemplo.dev/x"), "X-Session-Id"),
            (format!("curl -E cert.pem:{TOKEN} https://api.exemplo.dev/x"), "-E …:"),
            (format!("curl --cert 'C:/certs/c.pem:{TOKEN}' https://api.exemplo.dev/x"), "--cert …:"),
            (format!("curl --pass {TOKEN} --key k.pem https://api.exemplo.dev/x"), "--pass"),
            (format!("curl --proxy-user ana:{TOKEN} https://api.exemplo.dev/x"), "--proxy-user ana"),
            (format!("PGPASSWORD={TOKEN} psql -h db.exemplo.dev"), "PGPASSWORD="),
            (format!("API_TOKEN='{TOKEN}' curl https://api.exemplo.dev/x"), "API_TOKEN="),
            (format!("DEPLOY_KEY={TOKEN} ./deploy.sh"), "DEPLOY_KEY="),
            (format!("export API_TOKEN={TOKEN}"), "API_TOKEN="),
            (format!("env API_TOKEN={TOKEN} curl https://api.exemplo.dev/x"), "API_TOKEN="),
            (format!("mysql -u ana -p{TOKEN} loja"), "-p"),
            (format!("deploy --password={TOKEN} --env prod"), "--password="),
            (format!("curl -d 'pin={TOKEN}' https://api.exemplo.dev/x"), "-d pin"),
            (format!("curl -d otp={TOKEN} https://api.exemplo.dev/x"), "-d otp"),
        ];
        for (cmd, detail) in &cases {
            let found = secrets_of(cmd);
            // Cookie vai inteiro: o nome dele também identifica a sessão.
            let raw = if detail.contains("ookie") || *detail == "-b" {
                format!("sessao={TOKEN}")
            } else {
                TOKEN.to_string()
            };
            assert_eq!(found, vec![(detail.to_string(), raw)], "{cmd}");
            let s = suggest(cmd).unwrap();
            let fixed: Vec<Choice> = s
                .fields
                .iter()
                .map(|f| match f.kind {
                    FieldKind::Secret => Choice::Fixed,
                    _ => Choice::Fixed,
                })
                .collect();
            assert_eq!(
                apply(cmd, &s, &fixed),
                Err(SuggestError::FixedSecret),
                "{cmd}"
            );
            let asked: Vec<Choice> = s
                .fields
                .iter()
                .map(|f| match f.kind {
                    FieldKind::Secret => Choice::Field,
                    _ => Choice::Fixed,
                })
                .collect();
            let saved = apply(cmd, &s, &asked).unwrap();
            assert!(!saved.contains(TOKEN), "{saved}");
            assert!(saved.contains("{{token}}"), "{saved}");
        }
    }

    #[test]
    fn the_env_var_of_an_assignment_is_its_own_name() {
        let cmd = format!("PGPASSWORD={TOKEN} psql -h db.exemplo.dev");
        let s = suggest(&cmd).unwrap();
        assert_eq!(s.fields[0].env.as_deref(), Some("PGPASSWORD"));
        assert_eq!(
            apply(&cmd, &s, &[Choice::Env]).unwrap(),
            "PGPASSWORD=\"$PGPASSWORD\" psql -h db.exemplo.dev"
        );
        assert_eq!(
            apply(&cmd, &s, &[Choice::Field]).unwrap(),
            "PGPASSWORD='{{token}}' psql -h db.exemplo.dev"
        );
        // O curl depois das atribuições continua sendo curl.
        let curl = format!("LANG=C API_TOKEN={TOKEN} curl https://api.exemplo.dev/v1/pedidos/7");
        assert_eq!(
            signature(&curl).as_deref(),
            Some("GET api.exemplo.dev/v1/pedidos/:id")
        );
    }

    #[test]
    fn plain_names_and_file_references_are_not_secrets() {
        for cmd in [
            "curl -H 'Accept: application/json' -H 'X-Author: ana' https://api.exemplo.dev/x?author=ana&page=2",
            "curl -b cookies.txt https://api.exemplo.dev/x",
            "curl -d @corpo.json https://api.exemplo.dev/x",
            "curl -F 'token=@arquivo.txt' https://api.exemplo.dev/x",
            "curl -E cert.pem https://api.exemplo.dev/x",
            "LANG=C ls",
            "curl https://api.exemplo.dev/commits/0123456789abcdef0123456789abcdef01234567",
            "curl https://api.exemplo.dev/v1/pedidos/0f8fad5b-d9cb-469f-a165-70867728950e",
        ] {
            assert_eq!(secrets_of(cmd), vec![], "{cmd}");
        }
    }

    /// Token de webhook no caminho: longo, letras dos dois tamanhos e
    /// dígitos. Sintético, montado por partes.
    const HOOK: &str = concat!("TfalsoHook", "0000aaaa1111ZZ");

    #[test]
    fn an_opaque_path_segment_is_a_secret_and_leaves_the_signature() {
        let cmd = format!("curl -X POST https://hooks.exemplo.dev/services/T000/B000/{HOOK}");
        assert_eq!(
            secrets_of(&cmd),
            vec![("/B000/…".to_string(), HOOK.to_string())]
        );
        let sig = signature(&cmd).unwrap();
        assert_eq!(sig, "POST hooks.exemplo.dev/services/T000/B000/:secret");
        assert!(!sig.contains(HOOK));
        let invite_secret = suggest(&cmd)
            .unwrap()
            .fields
            .iter()
            .any(|f| f.kind == FieldKind::Secret);
        assert!(invite_secret, "o convite diz \"sem o token\"");
    }

    /// Token de bot do Telegram: `bot<id>:<token>`, sintético por partes.
    const BOT: &str = concat!("123456", ":", "AAfalso_Telegram", "0000aaaa");

    #[test]
    fn a_telegram_bot_token_in_the_path_is_a_secret() {
        let cmd = format!("curl https://api.telegram.exemplo/bot{BOT}/sendMessage");
        assert_eq!(secrets_of(&cmd), vec![("//…".to_string(), BOT.to_string())]);
        let sig = signature(&cmd).unwrap();
        assert_eq!(sig, "GET api.telegram.exemplo/:secret/sendMessage");
        let s = suggest(&cmd).unwrap();
        let saved = apply(&cmd, &s, &[Choice::Field, Choice::Fixed]).unwrap();
        assert_eq!(
            saved,
            "curl https://api.telegram.exemplo/bot'{{token}}'/sendMessage"
        );
        // `mysql -p` sozinho pede a senha no terminal: nada a salvar.
        assert_eq!(secrets_of("mysql -u ana -p loja"), vec![]);
        assert_eq!(secrets_of("grep -p padrao arquivo"), vec![]);
    }

    #[test]
    fn an_unquoted_secret_field_is_saved_between_single_quotes() {
        let cmd = format!("curl -H Authorization:{TOKEN} https://api.exemplo.dev/x?a=1");
        let s = suggest(&cmd).unwrap();
        let saved = apply(&cmd, &s, &[Choice::Field, Choice::Fixed]).unwrap();
        assert_eq!(
            saved,
            "curl -H Authorization:'{{token}}' https://api.exemplo.dev/x?a=1"
        );
        let env = apply(&cmd, &s, &[Choice::Env, Choice::Fixed]).unwrap();
        assert_eq!(
            env,
            "curl -H Authorization:\"$API_TOKEN\" https://api.exemplo.dev/x?a=1"
        );
    }

    #[test]
    fn split_follows_shell_quoting() {
        let words = split(r#"curl -H "a \"b\" c" 'd e' f\ g | jq"#);
        let values: Vec<&str> = words.iter().map(|w| w.value.as_str()).collect();
        assert_eq!(values, vec!["curl", "-H", "a \"b\" c", "d e", "f g"]);
    }
}
