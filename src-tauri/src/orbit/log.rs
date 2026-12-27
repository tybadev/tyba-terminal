//! O processo vivo de verdade: o comando roda no PTY (cor, sem buffer de
//! pipe) e o core grava o `log.txt` a partir do fluxo — sem ANSI, redigido
//! linha a linha, com teto e rotação simples. A url que o processo imprime
//! sai daqui também, e a escolha da porta da varredura.
//!
//! Tudo puro e testado com texto escrito à mão; quem liga ao PTY é o
//! [`crate::pty::OutputTap`] que o run monta.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

/// Teto de cada arquivo do log. Passou: o atual vira `log.1.txt` (o de antes
/// sai) e o `log.txt` recomeça — no disco, no máximo duas vezes isto.
pub const LOG_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// Linha sem `\n` que passa disto sai assim mesmo (barra de progresso sem
/// fim não segura memória).
const LINE_MAX_BYTES: usize = 64 * 1024;
/// O "Ver log inteiro" lê até isto do fim (os dois arquivos juntos).
pub const LOG_VIEW_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Onde a sequência de controle está, entre um chunk e outro.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
enum Esc {
    None,
    /// Viu `ESC`.
    Start,
    /// `ESC [` … até o byte final (`@`..`~`).
    Csi,
    /// `ESC ]` … até `BEL` ou `ESC \`.
    Osc,
    /// `ESC` dentro do OSC: `\` fecha.
    OscEsc,
}

/// Fluxo do PTY → linhas de texto: tira CSI/OSC, os outros controles (fica o
/// `\t`), e o `\r` sozinho recomeça a linha como no terminal (a barra de
/// progresso fica só com o último estado).
#[derive(Debug)]
pub struct LineSplitter {
    esc: Esc,
    line: Vec<u8>,
    /// Viu `\r`: se vier `\n` é fim de linha; senão a linha recomeça.
    cr: bool,
}

impl Default for LineSplitter {
    fn default() -> Self {
        Self {
            esc: Esc::None,
            line: Vec::new(),
            cr: false,
        }
    }
}

impl LineSplitter {
    /// Devolve as linhas que fecharam neste chunk.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for &b in bytes {
            match self.esc {
                Esc::Start => {
                    self.esc = match b {
                        b'[' => Esc::Csi,
                        b']' => Esc::Osc,
                        // ESC + um byte (ESC 7, ESC =, ESC ( B…): some junto.
                        _ => Esc::None,
                    };
                    continue;
                }
                Esc::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        self.esc = Esc::None;
                    }
                    continue;
                }
                Esc::Osc => {
                    match b {
                        0x07 => self.esc = Esc::None,
                        0x1b => self.esc = Esc::OscEsc,
                        _ => {}
                    }
                    continue;
                }
                Esc::OscEsc => {
                    self.esc = if b == b'\\' { Esc::None } else { Esc::Osc };
                    continue;
                }
                Esc::None => {}
            }
            if self.cr && b != b'\n' {
                self.cr = false;
                self.line.clear();
            }
            match b {
                0x1b => self.esc = Esc::Start,
                b'\n' => {
                    self.cr = false;
                    out.push(self.take());
                }
                b'\r' => self.cr = true,
                b'\t' => self.line.push(b),
                0x08 => {
                    self.line.pop();
                }
                b if b < 0x20 || b == 0x7f => {}
                b => {
                    self.line.push(b);
                    if self.line.len() >= LINE_MAX_BYTES {
                        out.push(self.take());
                    }
                }
            }
        }
        out
    }

    /// O resto sem `\n` (o fim do processo).
    pub fn finish(&mut self) -> Option<String> {
        (!self.line.is_empty()).then(|| self.take())
    }

    fn take(&mut self) -> String {
        let line = String::from_utf8_lossy(&self.line).into_owned();
        self.line.clear();
        line
    }
}

/// Quem recebe cada linha limpa.
type OnLine = Box<dyn FnMut(&str) + Send>;

/// O `log.txt` do nó: cada linha limpa passa pela redação antes do disco.
pub struct LogWriter {
    path: PathBuf,
    file: Option<BufWriter<File>>,
    written: u64,
    max: u64,
    split: LineSplitter,
    /// Lembra do bloco de chave aberto: o corpo do PEM vem em linhas próprias.
    redactor: crate::session::redact::LineRedactor,
    /// Cada linha limpa, antes da redação (a url impressa sai dela).
    on_line: Option<OnLine>,
}

impl LogWriter {
    /// Cria (ou zera) o arquivo, 0600.
    pub fn create(path: &Path, max: u64) -> std::io::Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
            file: Some(BufWriter::new(open_private(path)?)),
            written: 0,
            max,
            split: LineSplitter::default(),
            redactor: Default::default(),
            on_line: None,
        })
    }

    /// Continua o arquivo que já existe (0600), contando o que já tem para a
    /// rotação: o processo do nó religado no boot (D5) segue no mesmo log.
    pub fn append(path: &Path, max: u64) -> std::io::Result<Self> {
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path: path.to_path_buf(),
            file: Some(BufWriter::new(file)),
            written,
            max,
            split: LineSplitter::default(),
            redactor: Default::default(),
            on_line: None,
        })
    }

    pub fn on_line(mut self, f: impl FnMut(&str) + Send + 'static) -> Self {
        self.on_line = Some(Box::new(f));
        self
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for line in self.split.feed(bytes) {
            self.line(&line);
        }
        // O card lê o arquivo com o processo rodando: o que fechou vai ao disco.
        if let Some(f) = self.file.as_mut() {
            let _ = f.flush();
        }
    }

    fn line(&mut self, line: &str) {
        if let Some(f) = self.on_line.as_mut() {
            f(line);
        }
        let clean = self.redactor.line(line);
        let size = clean.len() as u64 + 1;
        if self.written > 0 && self.written + size > self.max {
            self.rotate();
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        if writeln!(file, "{clean}").is_ok() {
            self.written += size;
        }
    }

    /// `log.txt` → `log.1.txt` (o de antes sai) e recomeça.
    fn rotate(&mut self) {
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }
        let _ = std::fs::rename(&self.path, rotated(&self.path));
        self.file = open_private(&self.path).ok().map(BufWriter::new);
        self.written = 0;
    }
}

impl crate::pty::Tap for LogWriter {
    fn feed(&mut self, bytes: &[u8]) {
        LogWriter::feed(self, bytes)
    }

    /// O que o app de antes já gravou: refaz a linha aberta, o CSI e o `\r`
    /// em que ele parou; as linhas que fecham aqui já estão no disco, mas
    /// passam pelo redator para ele saber se um PEM ficou aberto.
    fn prime(&mut self, bytes: &[u8]) {
        for line in self.split.feed(bytes) {
            self.redactor.line(&line);
        }
    }

    /// A linha de perda vai ao log, e o redator segue como se houvesse uma
    /// chave aberta: o `BEGIN` pode ter ficado no que se perdeu, e o corpo
    /// que chega depois iria ao disco em claro (princípio 10). O arquivo não
    /// se reescreve para trás quando o `END` aparece; então as primeiras
    /// linhas com cara de corpo viram marca, e a primeira que não parece
    /// corpo encerra.
    fn lost(&mut self, line: &[u8]) {
        LogWriter::feed(self, line);
        self.redactor.assume_open_key();
    }

    /// No ⌘Q a linha aberta não vai ao disco: o boot que religa a refaz
    /// ([`Self::prime`]) e a grava inteira — partida, ela sairia em duas e
    /// um segredo cortado escaparia da redação (princípio 10). Na saída do
    /// processo ela é o fim, e o `Drop` a grava.
    fn end(&mut self, why: crate::pty::TapEnd) {
        if why == crate::pty::TapEnd::Detach {
            self.split = LineSplitter::default();
        }
    }
}

impl Drop for LogWriter {
    fn drop(&mut self) {
        if let Some(rest) = self.split.finish() {
            self.line(&rest);
        }
        if let Some(f) = self.file.as_mut() {
            let _ = f.flush();
        }
    }
}

/// O arquivo de antes da rotação.
pub fn rotated(path: &Path) -> PathBuf {
    path.with_file_name("log.1.txt")
}

fn open_private(path: &Path) -> std::io::Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// O log inteiro do nó (o rotacionado antes do atual), até `max` bytes do
/// fim. `true` quando o começo ficou de fora. O texto já foi gravado limpo
/// e redigido; passa pela redação de novo assim mesmo (o `log.txt` de antes
/// desta versão era cru).
pub fn read_whole(path: &Path, max: u64) -> Option<(String, bool)> {
    let mut bytes = std::fs::read(rotated(path)).unwrap_or_default();
    let current = std::fs::read(path).ok();
    if current.is_none() && bytes.is_empty() {
        return None;
    }
    bytes.extend(current.unwrap_or_default());
    let cut = bytes.len() as u64 > max;
    if cut {
        bytes.drain(..bytes.len() - max as usize);
    }
    let text = super::orchestrator::strip_ansi(&String::from_utf8_lossy(&bytes));
    let mut text = redact_after_gaps(&crate::session::redact::redact(&text));
    if cut {
        // A primeira linha veio pela metade.
        text = text
            .split_once('\n')
            .map(|(_, rest)| rest.to_string())
            .unwrap_or(text);
    }
    Some((text, cut))
}

/// O `log.txt` gravado antes de o [`LogWriter`] tratar o buraco
/// ([`crate::pty::Tap::lost`]): depois de uma linha de perda, as linhas com
/// cara de corpo de chave viram marca até a primeira que não parece corpo —
/// o `BEGIN` delas ficou no que se perdeu e o [`redact`] não as reconhece.
///
/// [`redact`]: crate::session::redact::redact
fn redact_after_gaps(text: &str) -> String {
    use crate::session::redact::{looks_like_key_body, REDACTION_MARK};
    let lost = [
        crate::pty::TAP_LOST_LINE,
        crate::pty::TAP_LOST_AT_SPAWN_LINE,
    ];
    let mut out = String::with_capacity(text.len());
    let mut gap = false;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        if lost.contains(&line.as_bytes()) {
            gap = true;
        } else if gap && looks_like_key_body(body) {
            out.push_str(REDACTION_MARK);
            out.push_str(&line[body.len()..]);
            continue;
        } else {
            gap = false;
        }
        out.push_str(line);
    }
    out
}

/// A primeira url local que a linha traz (`Local: http://localhost:5173/`,
/// `Uvicorn running on http://0.0.0.0:8000`, `(http://[::]:8000/)`). O
/// endereço de todas as interfaces vira `localhost`; o que não é local
/// ([`super::service::is_local_url`]) fica de fora.
pub fn printed_url(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find("http").map(|i| i + from) {
        from = at + 4;
        let rest = &lower[at..];
        if !(rest.starts_with("http://") || rest.starts_with("https://")) {
            continue;
        }
        let end = line[at..]
            .find(|c: char| c.is_whitespace() || "\"'<>`".contains(c))
            .map_or(line.len(), |i| i + at);
        let mut url = &line[at..end];
        // Pontuação de quem escreveu a frase, não da url.
        loop {
            let trimmed = url.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '}']);
            let trimmed = match trimmed.strip_suffix(']') {
                Some(t) if !t.contains('[') => t,
                _ => trimmed,
            };
            if trimmed.len() == url.len() {
                break;
            }
            url = trimmed;
        }
        let url = without_secrets(&any_interface_to_localhost(url));
        if super::service::is_local_url(&url) {
            return Some(url);
        }
    }
    None
}

/// A url impressa vira url do nó (vai ao `url.txt`, ao banco, à ligação e ao
/// `orbit_node_status`): fica só `scheme://host:porta/caminho`, sem query nem
/// fragmento (onde mora o `?token=` do Jupyter e do login), e sem o caminho
/// quando ele carrega um segredo (`/callback/sk-…`).
fn without_secrets(url: &str) -> String {
    let Some(i) = url.find("://") else {
        return url.to_string();
    };
    let rest = &url[i + 3..];
    let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let path = &rest[authority_end..];
    let keep = if crate::session::redact::contains_secret(path) {
        &rest[..authority_end]
    } else {
        rest
    };
    format!("{}{keep}", &url[..i + 3])
}

fn any_interface_to_localhost(url: &str) -> String {
    let (scheme, rest) = match url.find("://") {
        Some(i) => (&url[..i + 3], &url[i + 3..]),
        None => return url.to_string(),
    };
    for any in ["0.0.0.0", "[::]", "[::0]"] {
        if let Some(after) = rest.strip_prefix(any) {
            if after.is_empty() || after.starts_with([':', '/']) {
                return format!("{scheme}localhost{after}");
            }
        }
    }
    url.to_string()
}

/// A porta da varredura: só a que ficou aberta em duas varreduras seguidas
/// (dá ~1 s para a url impressa chegar antes), e entre elas a que apareceu
/// primeiro — não a menor (o Caddy abre a de admin junto). Empate no mesmo
/// retrato: a menor.
#[derive(Debug, Default)]
pub struct PortPick {
    /// Na ordem em que apareceram.
    order: Vec<u16>,
    previous: Vec<u16>,
}

impl PortPick {
    pub fn observe(&mut self, now: &[u16]) -> Option<u16> {
        let mut fresh: Vec<u16> = now
            .iter()
            .copied()
            .filter(|p| *p > 0 && !self.order.contains(p))
            .collect();
        fresh.sort_unstable();
        fresh.dedup();
        self.order.extend(fresh);
        let pick = self
            .order
            .iter()
            .copied()
            .find(|p| now.contains(p) && self.previous.contains(p));
        self.previous = now.to_vec();
        pick
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(chunks: &[&[u8]]) -> Vec<String> {
        let mut s = LineSplitter::default();
        let mut out: Vec<String> = chunks.iter().flat_map(|c| s.feed(c)).collect();
        out.extend(s.finish());
        out
    }

    #[test]
    fn splitter_drops_color_and_osc_even_across_chunks() {
        assert_eq!(
            lines(&[b"\x1b[32mok\x1b[0", b"m feito\r\n", b"\x1b]0;titulo\x07fim"]),
            vec!["ok feito", "fim"]
        );
        // OSC fechado por ESC \ partido entre chunks.
        assert_eq!(lines(&[b"a\x1b]133;A\x1b", b"\\b\n"]), vec!["ab"]);
    }

    #[test]
    fn carriage_return_keeps_the_last_progress_state() {
        assert_eq!(
            lines(&[b"baixando 10%\rbaixando 50%\r", b"baixando 100%\n"]),
            vec!["baixando 100%"]
        );
        // \r\n partido entre chunks é fim de linha, não recomeço.
        assert_eq!(lines(&[b"um\r", b"\ndois\n"]), vec!["um", "dois"]);
    }

    #[test]
    fn writer_redacts_and_strips_before_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        let key = format!("sk-{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6");
        {
            let mut w = LogWriter::create(&path, LOG_MAX_BYTES).unwrap();
            w.feed(format!("\x1b[1mchave {key}\x1b[0m\r\nsem fim").as_bytes());
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(&key), "{text}");
        assert!(!text.contains('\x1b'), "{text}");
        assert!(text.starts_with("chave "), "{text}");
        assert!(text.ends_with("sem fim\n"), "o resto sai no fim: {text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    /// D5: o processo religado no boot continua o `log.txt` do nó (não o
    /// zera) e a rotação conta o que já estava lá.
    #[test]
    fn append_continues_the_log_and_counts_it_for_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        LogWriter::create(&path, 40)
            .unwrap()
            .feed(b"antes do app fechar\n");
        {
            let mut w = LogWriter::append(&path, 40).unwrap();
            w.feed(b"depois\n");
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "antes do app fechar\ndepois\n"
        );
        LogWriter::append(&path, 40)
            .unwrap()
            .feed(b"passa do teto\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "passa do teto\n");
        assert_eq!(
            std::fs::read_to_string(rotated(&path)).unwrap(),
            "antes do app fechar\ndepois\n"
        );
    }

    /// ⌘Q com o daemon no meio de uma linha: o app de antes recebe `before`
    /// e para com [`crate::pty::TapEnd::Detach`]; o boot religa com o anel
    /// (o visto, desde o começo de uma linha) em `prime` e segue com `after`.
    fn quit_mid_line(path: &Path, before: &[u8], after: &[u8]) -> String {
        use crate::pty::{Tap, TapEnd};
        {
            let mut w = LogWriter::create(path, LOG_MAX_BYTES).unwrap();
            Tap::feed(&mut w, before);
            w.end(TapEnd::Detach);
        }
        {
            let mut w = LogWriter::append(path, LOG_MAX_BYTES).unwrap();
            w.prime(before);
            Tap::feed(&mut w, after);
            w.end(TapEnd::Exit);
        }
        std::fs::read_to_string(path).unwrap()
    }

    /// Princípio 10: o segredo partido pelo ⌘Q não sai em claro em pedaços
    /// que a redação não reconhece.
    #[test]
    fn secret_cut_by_quit_is_redacted_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        // Falso, escrito à mão: `sk-` + lixo inventado.
        let head = "sk-FAKEfake01";
        let tail = "23456789FAKEfakeZZ";
        let text = quit_mid_line(
            &path,
            format!("pronto\ntoken: {head}").as_bytes(),
            format!("{tail} ok\n").as_bytes(),
        );
        assert!(!text.contains(head), "{text:?}");
        assert!(!text.contains(tail), "{text:?}");
        assert_eq!(text, "pronto\ntoken: [REDACTED] ok\n");
    }

    /// PEM falso, escrito à mão: o corpo não é base64 de chave nenhuma.
    const FAKE_BODY: [&str; 3] = [
        "FAKEpemBODYlinha1naoEhChaveNenhumaAAAAAAAAAAAAAAAAAAAA",
        "FAKEpemBODYlinha2inventadaAmaoBBBBBBBBBBBBBBBBBBBBBBBB",
        "FAKEpemBODYlinha3fimCCCC==",
    ];

    fn fake_pem() -> String {
        format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            FAKE_BODY.join("\n")
        )
    }

    fn assert_no_body(text: &str) {
        for body in FAKE_BODY {
            assert!(!text.contains(body), "corpo em claro: {text:?}");
        }
    }

    /// Princípio 10: o corpo do PEM — a chave em si — chega em linhas
    /// próprias e não pode ir ao disco em claro.
    #[test]
    fn pem_body_is_redacted_before_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        {
            let mut w = LogWriter::create(&path, LOG_MAX_BYTES).unwrap();
            w.feed(format!("antes\n{}depois\n", fake_pem()).as_bytes());
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert_no_body(&text);
        assert!(text.starts_with("antes\n"), "{text:?}");
        assert!(text.ends_with("depois\n"), "{text:?}");
    }

    /// O PEM cortado pelo ⌘Q segue redigido depois do religar: o `prime`
    /// refaz o bloco aberto, com o corte entre linhas e no meio de uma.
    #[test]
    fn pem_cut_by_quit_stays_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        let pem = fake_pem();
        let begin = pem.find('\n').unwrap() + 1;
        let mid = pem.find(FAKE_BODY[1]).unwrap() + 10;
        for cut in [begin, mid] {
            let (before, after) = pem.as_bytes().split_at(cut);
            let text = quit_mid_line(&path, before, &[after, b"depois\n"].concat());
            assert_no_body(&text);
            assert!(text.ends_with("depois\n"), "{text:?}");
        }
    }

    /// A linha cortada no ⌘Q vira uma linha só, e CSI, UTF-8 e `\r`
    /// cortados seguem o estado de antes (nada vira texto).
    #[test]
    fn line_cut_by_quit_stays_one_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        // `ó` é \xc3\xb3: o corte cai entre os dois bytes; o CSI `ESC [32m`
        // é cortado depois do `3`.
        let text = quit_mid_line(
            &path,
            b"baixando 10%\rcompilando m\xc3",
            b"\xb3dulo \x1b[32mverde\x1b[0m\n",
        );
        assert_eq!(text, "compilando m\u{f3}dulo verde\n");
        let text = quit_mid_line(&path, b"x \x1b[3", b"2mverde\x1b[0m\n");
        assert_eq!(text, "x verde\n");
        let text = quit_mid_line(&path, b"baixando 10%\r", b"baixando 90%\n");
        assert_eq!(text, "baixando 90%\n");
    }

    /// O log de um tap que começa num buraco: a linha de perda e depois
    /// `after`, que o anel entrega desde o começo de uma linha.
    fn after_gap(path: &Path, lost: &[u8], after: &[u8]) -> String {
        use crate::pty::{Tap, TapEnd};
        {
            let mut w = LogWriter::append(path, LOG_MAX_BYTES).unwrap();
            w.lost(lost);
            Tap::feed(&mut w, after);
            w.end(TapEnd::Exit);
        }
        std::fs::read_to_string(path).unwrap()
    }

    fn lost_lines() -> [&'static [u8]; 2] {
        [
            crate::pty::TAP_LOST_LINE,
            crate::pty::TAP_LOST_AT_SPAWN_LINE,
        ]
    }

    /// Princípio 10: o `BEGIN` ficou no que se perdeu; o corpo que chega
    /// depois do buraco não vai ao disco em claro, e a linha de perda fica.
    #[test]
    fn pem_body_after_a_gap_is_redacted_before_disk() {
        for lost in lost_lines() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("log.txt");
            let pem = fake_pem();
            // Do meio do corpo em diante, em linha inteira.
            let tail = &pem[pem.find(FAKE_BODY[1]).unwrap()..];
            let text = after_gap(&path, lost, format!("{tail}depois\n").as_bytes());
            assert_no_body(&text);
            assert!(!text.contains("END PRIVATE KEY"), "{text:?}");
            assert!(
                text.starts_with(std::str::from_utf8(lost).unwrap()),
                "{text:?}"
            );
            assert!(text.ends_with("depois\n"), "{text:?}");
        }
    }

    /// Buraco seguido de saída comum: nada a mais vira marca.
    #[test]
    fn plain_output_after_a_gap_is_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        let lost = crate::pty::TAP_LOST_LINE;
        let after = "GET /health 200 em 3ms\nFAKEsoltoDepoisDoTexto0000\n\nfim\n";
        let text = after_gap(&path, lost, after.as_bytes());
        assert_eq!(text, format!("{}{after}", String::from_utf8_lossy(lost)));
    }

    /// Depois do buraco, só as primeiras linhas com cara de corpo viram
    /// marca: a primeira que não parece corpo encerra, e base64 solto mais
    /// adiante passa como sempre.
    #[test]
    fn only_the_body_like_head_after_a_gap_is_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        let lost = crate::pty::TAP_LOST_LINE;
        let after = format!(
            "{}\n{}\nservidor pronto na porta 3000\n{}\n",
            FAKE_BODY[1], FAKE_BODY[2], FAKE_BODY[0]
        );
        let text = after_gap(&path, lost, after.as_bytes());
        let mark = crate::session::redact::REDACTION_MARK;
        assert_eq!(
            text,
            format!(
                "{}{mark}\n{mark}\nservidor pronto na porta 3000\n{}\n",
                String::from_utf8_lossy(lost),
                FAKE_BODY[0]
            )
        );
    }

    /// Sem buraco, corpo sem `BEGIN` segue como sempre (base64 solto não é
    /// tocado), e a linha de perda impressa pelo próprio processo é só texto.
    #[test]
    fn without_a_gap_headless_base64_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        let out = format!(
            "{}{}\nfim\n",
            String::from_utf8_lossy(crate::pty::TAP_LOST_LINE),
            FAKE_BODY[0]
        );
        LogWriter::create(&path, LOG_MAX_BYTES)
            .unwrap()
            .feed(out.as_bytes());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), out);
    }

    /// O "Ver log inteiro" de um `log.txt` gravado antes desta correção: o
    /// corpo depois da linha de perda não aparece.
    #[test]
    fn whole_log_redacts_the_body_after_a_gap() {
        for lost in lost_lines() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("log.txt");
            let lost = String::from_utf8_lossy(lost);
            let raw = format!(
                "antes\n{lost}{}\n{}\n-----END PRIVATE KEY-----\ndepois\n{}\n",
                FAKE_BODY[1], FAKE_BODY[2], FAKE_BODY[0]
            );
            std::fs::write(&path, &raw).unwrap();
            let (text, cut) = read_whole(&path, LOG_VIEW_MAX_BYTES).unwrap();
            assert!(!cut);
            assert!(
                !text.contains(FAKE_BODY[1]) && !text.contains(FAKE_BODY[2]),
                "{text:?}"
            );
            assert!(text.starts_with(&format!("antes\n{lost}")), "{text:?}");
            // Fora do buraco, base64 solto fica; o número de linhas também.
            assert!(
                text.ends_with(&format!("depois\n{}\n", FAKE_BODY[0])),
                "{text:?}"
            );
            assert_eq!(text.lines().count(), raw.lines().count());
        }
    }

    /// A saída do processo (não o ⌘Q) grava a linha aberta, como sempre.
    #[test]
    fn process_exit_writes_the_open_line() {
        use crate::pty::{Tap, TapEnd};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        {
            let mut w = LogWriter::create(&path, LOG_MAX_BYTES).unwrap();
            Tap::feed(&mut w, b"um\nsem fim");
            w.end(TapEnd::Exit);
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "um\nsem fim\n");
    }

    #[test]
    fn writer_rotates_at_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        {
            let mut w = LogWriter::create(&path, 100).unwrap();
            for i in 0..30 {
                w.feed(format!("linha {i:02}\n").as_bytes());
            }
        }
        let now = std::fs::metadata(&path).unwrap().len();
        let old = std::fs::metadata(rotated(&path)).unwrap().len();
        assert!(now <= 100 && old <= 100, "{now} {old}");
        let current = std::fs::read_to_string(&path).unwrap();
        assert!(current.ends_with("linha 29\n"), "{current}");
        // O inteiro junta os dois, na ordem.
        let (whole, cut) = read_whole(&path, LOG_VIEW_MAX_BYTES).unwrap();
        assert!(!cut);
        let first = whole.lines().next().unwrap();
        let last = whole.lines().last().unwrap();
        assert!(first < last && last == "linha 29", "{whole}");
        // Com teto menor: só o fim, sem a linha pela metade.
        let (tail, cut) = read_whole(&path, 25).unwrap();
        assert!(cut);
        assert_eq!(tail, "linha 28\nlinha 29\n");
    }

    #[test]
    fn writer_hands_clean_lines_before_redaction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        {
            let sink = std::sync::Arc::clone(&seen);
            let mut w = LogWriter::create(&path, LOG_MAX_BYTES)
                .unwrap()
                .on_line(move |l| sink.lock().push(l.to_string()));
            w.feed(b"  \x1b[32m\xe2\x9e\x9c\x1b[39m  Local:   \x1b[36mhttp://localhost:\x1b[1m5173\x1b[22m/\x1b[39m\n");
        }
        let seen = seen.lock();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            printed_url(&seen[0]).as_deref(),
            Some("http://localhost:5173/")
        );
    }

    #[test]
    fn printed_url_finds_local_addresses() {
        let cases = [
            (
                "  Local:   http://localhost:5173/",
                Some("http://localhost:5173/"),
            ),
            (
                "Uvicorn running on http://0.0.0.0:8000 (Press CTRL+C to quit)",
                Some("http://localhost:8000"),
            ),
            (
                "Serving HTTP on :: port 8000 (http://[::]:8000/) ...",
                Some("http://localhost:8000/"),
            ),
            (
                "Listening on http://127.0.0.1:3000.",
                Some("http://127.0.0.1:3000"),
            ),
            (
                "site em https://code.muriki.test",
                Some("https://code.muriki.test"),
            ),
            (
                "abra http://app.localhost:8080/login",
                Some("http://app.localhost:8080/login"),
            ),
            ("ipv6 em http://[::1]:5432", Some("http://[::1]:5432")),
            // Não local primeiro: segue para a próxima da linha.
            (
                "Network: http://192.168.0.5:5173/ Local: http://localhost:5173/",
                Some("http://localhost:5173/"),
            ),
            ("docs em https://vitejs.dev/guide", None),
            ("Network: http://192.168.0.5:5173/", None),
            ("sem url nenhuma, só httpbin", None),
            ("http://user@localhost:3000", None),
        ];
        for (line, want) in cases {
            assert_eq!(printed_url(line).as_deref(), want, "{line}");
        }
    }

    /// A url impressa com token (Jupyter, callback de login) não vira url
    /// do nó com o segredo: sai sem query nem fragmento, e sem o caminho
    /// quando ele é o segredo.
    #[test]
    fn printed_url_drops_query_fragment_and_secret_path() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJlX2Zha2U";
        let key = "sk-abcdefghij0123456789ABCD";
        let cases = [
            (
                format!("Jupyter em http://localhost:8888/lab?token={jwt}"),
                "http://localhost:8888/lab".to_string(),
            ),
            (
                format!("abra http://127.0.0.1:3000/?token={jwt}#x"),
                "http://127.0.0.1:3000/".to_string(),
            ),
            (
                format!("callback: http://localhost:5173/callback/{key}"),
                "http://localhost:5173".to_string(),
            ),
            (
                "http://0.0.0.0:8000/docs#/rotas".to_string(),
                "http://localhost:8000/docs".to_string(),
            ),
        ];
        for (line, want) in cases {
            let got = printed_url(&line).unwrap();
            assert_eq!(got, want, "{line}");
            assert!(!crate::session::redact::contains_secret(&got), "{got}");
        }
    }

    #[test]
    fn port_pick_waits_one_scan_and_keeps_the_first_seen() {
        let mut p = PortPick::default();
        assert_eq!(p.observe(&[]), None);
        assert_eq!(p.observe(&[5173]), None, "uma varredura só ainda espera");
        // A do HMR abre depois: a primeira continua sendo a escolhida.
        assert_eq!(p.observe(&[5173, 24678]), Some(5173));

        // Primeira que aparece ganha, mesmo maior que a de depois.
        let mut p = PortPick::default();
        p.observe(&[8080]);
        assert_eq!(p.observe(&[3000, 8080]), Some(8080));

        // Fechou antes da segunda varredura: não vale.
        let mut p = PortPick::default();
        p.observe(&[4000]);
        assert_eq!(p.observe(&[]), None);
        assert_eq!(p.observe(&[4000]), None);
        assert_eq!(p.observe(&[4000]), Some(4000));

        // Empate no mesmo retrato: a menor.
        let mut p = PortPick::default();
        p.observe(&[2019, 443, 80]);
        assert_eq!(p.observe(&[80, 443, 2019]), Some(80));
    }
}
