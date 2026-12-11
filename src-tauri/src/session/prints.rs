//! Segredo de snippet redigido mesmo depois de o app reiniciar.
//!
//! O literal da redação ([`super::redact::set_literal`]) vive só na memória.
//! Com o PTY no daemon, um `curl` com o token que ainda roda quando o app
//! fecha termina sozinho, e o replay do boot grava bloco e histórico num
//! processo que nunca viu o valor. Gravar o valor para redigir depois seria
//! pôr no disco exatamente o que se quer tirar dele.
//!
//! Por isso o que fica é uma impressão: HMAC-SHA256 do valor com uma chave
//! aleatória da instalação, num arquivo `0600` fora do SQLite. A chave mora
//! na mesma pasta de dados do `tyba.db`: um backup da pasta leva as duas, e
//! quem tem as duas pode testar palpites contra a impressão — daí o mínimo
//! de [`MIN_CHARS`] caracteres, que deixa essa força bruta inviável. Junto vão
//! o comprimento (que janelas do texto testar), uma etiqueta de 16 bits (o
//! filtro barato, ver [`Prints::redact`]) e a validade ([`TTL_MS`]).
//!
//! O valor nunca é gravado.

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use parking_lot::RwLock;
use sha2::{Digest, Sha256};

use super::redact::REDACTION_MARK;

/// Segredo de snippet mais curto que isto é recusado na hora de rodar.
pub const MIN_CHARS: usize = 12;

/// Quanto a impressão vale depois do último uso: cobre um app fechado por
/// semanas com o comando ainda no anel do daemon.
pub const TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;

const KEY_FILE: &str = "redact.key";
const PRINTS_FILE: &str = "redact-prints";
const KEY_LEN: usize = 32;

#[derive(Clone, PartialEq, Debug)]
struct Print {
    mac: [u8; 32],
    len: usize,
    tag: u16,
    expires_ms: i64,
}

/// As impressões de um comprimento, com `B^len` para o hash rolante.
struct Group {
    len: usize,
    pow: u64,
    /// (etiqueta, índice em `entries`)
    tags: Vec<(u16, usize)>,
}

pub(crate) struct Prints {
    /// Estados do SHA-256 já com o `ipad`/`opad` da chave: cada HMAC é só o
    /// valor e o fechamento.
    inner: Sha256,
    outer: Sha256,
    /// Base e mistura do hash rolante, derivadas da chave.
    base: u64,
    mix: u64,
    dir: Option<PathBuf>,
    entries: Vec<Print>,
    /// Por comprimento, do maior para o menor.
    groups: Vec<Group>,
}

static PRINTS: LazyLock<RwLock<Prints>> = LazyLock::new(|| RwLock::new(Prints::ephemeral()));

/// Testes que trocam a pasta global ([`load`]) seguram isto.
#[cfg(test)]
pub(crate) static TEST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 32 bytes do gerador do sistema (o mesmo do `Uuid::new_v4`).
fn random_key() -> [u8; KEY_LEN] {
    let mut key = [0u8; KEY_LEN];
    key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Cria `path` com `0600` (só o dono lê) e grava `data`, trocando o antigo
/// de uma vez.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(data)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// O que a pasta deu de chave.
enum Key {
    /// A de antes: as impressões gravadas valem.
    Existing([u8; KEY_LEN]),
    /// Nova, gravada: as impressões antigas (se havia) se perdem.
    Fresh([u8; KEY_LEN]),
    /// Não deu para ler nem gravar: chave só desta execução, e nada da
    /// pasta é tocado.
    MemoryOnly([u8; KEY_LEN]),
}

/// A chave da instalação em `dir`, criada na primeira vez.
///
/// Falha fechada: um erro de leitura que não seja "não existe" (permissão,
/// disco) NUNCA troca a chave — a de disco pode estar boa, e sobrescrevê-la
/// jogaria fora as impressões. Fica só memória nesta execução. Arquivo de
/// tamanho errado é guardado como `.corrupt` antes de nascer a nova.
fn load_key(dir: &Path) -> Key {
    let path = dir.join(KEY_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => {
            if let Ok(key) = <[u8; KEY_LEN]>::try_from(bytes.as_slice()) {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                }
                return Key::Existing(key);
            }
            eprintln!(
                "tyba: chave da redação com tamanho errado; guardada como {KEY_FILE}.corrupt"
            );
            if let Err(e) = std::fs::rename(&path, path.with_extension("key.corrupt")) {
                eprintln!(
                    "tyba: chave da redação não foi posta de lado ({:?})",
                    e.kind()
                );
                return Key::MemoryOnly(random_key());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            eprintln!(
                "tyba: chave da redação ilegível ({:?}); só memória nesta execução",
                e.kind()
            );
            return Key::MemoryOnly(random_key());
        }
    }
    let key = random_key();
    match write_private(&path, &key) {
        Ok(()) => Key::Fresh(key),
        Err(e) => {
            eprintln!("tyba: chave da redação não gravou ({:?})", e.kind());
            Key::MemoryOnly(key)
        }
    }
}

fn parse_entries(text: &str, now: i64) -> Vec<Print> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split(' ');
            let mac = <[u8; 32]>::try_from(unhex(parts.next()?)?.as_slice()).ok()?;
            let len = parts.next()?.parse().ok()?;
            let tag = parts.next()?.parse().ok()?;
            let expires_ms = parts.next()?.parse().ok()?;
            (expires_ms > now).then_some(Print {
                mac,
                len,
                tag,
                expires_ms,
            })
        })
        .collect()
}

/// Byte que um segredo pode ter ([`crate::snippet::check_secret`]): a
/// janela candidata nunca atravessa outro.
fn secret_byte(b: u8) -> bool {
    SECRET_BYTES[usize::from(b)]
}

/// [`secret_byte`] em tabela: é o laço mais quente da redação.
static SECRET_BYTES: [bool; 256] = {
    let mut table = [false; 256];
    let mut b = 0;
    while b < 256 {
        let c = b as u8;
        table[b] = c.is_ascii_alphanumeric()
            || matches!(
                c,
                b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b':' | b'@' | b'%' | b'-'
            );
        b += 1;
    }
    table
};

thread_local! {
    /// Prefixos do hash rolante, reaproveitados entre chamadas.
    static PREFIX: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

impl Prints {
    fn with_key(key: [u8; KEY_LEN], dir: Option<PathBuf>, entries: Vec<Print>) -> Self {
        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5cu8; 64];
        for (i, k) in key.iter().enumerate() {
            ipad[i] ^= k;
            opad[i] ^= k;
        }
        let mut prints = Self {
            inner: Sha256::new().chain_update(ipad),
            outer: Sha256::new().chain_update(opad),
            base: 0,
            mix: 0,
            dir,
            entries,
            groups: Vec::new(),
        };
        let derive = |prints: &Self, label: &[u8]| {
            let mac = prints.mac(label);
            u64::from_le_bytes(mac[..8].try_into().unwrap()) | 1
        };
        prints.base = derive(&prints, b"tyba-prints-base");
        prints.mix = derive(&prints, b"tyba-prints-mix");
        prints.reindex();
        prints
    }

    /// Sem pasta: só memória, com chave da execução (testes, app sem pasta
    /// de dados).
    fn ephemeral() -> Self {
        Self::with_key(random_key(), None, Vec::new())
    }

    /// O estado gravado em `dir`, sem as impressões vencidas.
    pub(crate) fn open(dir: &Path) -> Self {
        match load_key(dir) {
            Key::Existing(key) => {
                let entries = std::fs::read_to_string(dir.join(PRINTS_FILE))
                    .map(|t| parse_entries(&t, now_ms()))
                    .unwrap_or_default();
                let prints = Self::with_key(key, Some(dir.to_path_buf()), entries);
                prints.save();
                prints
            }
            Key::Fresh(key) => {
                let prints = Self::with_key(key, Some(dir.to_path_buf()), Vec::new());
                prints.save();
                prints
            }
            Key::MemoryOnly(key) => Self::with_key(key, None, Vec::new()),
        }
    }

    fn mac(&self, value: &[u8]) -> [u8; 32] {
        let inner = self.inner.clone().chain_update(value).finalize();
        self.outer.clone().chain_update(inner).finalize().into()
    }

    /// Hash polinomial de `bytes` (mod 2^64), o mesmo que a janela rolante
    /// calcula.
    fn rolling(&self, bytes: &[u8]) -> u64 {
        bytes.iter().fold(0u64, |h, &b| {
            h.wrapping_mul(self.base).wrapping_add(u64::from(b) + 1)
        })
    }

    fn tag(&self, hash: u64) -> u16 {
        (hash.wrapping_mul(self.mix) >> 48) as u16
    }

    fn reindex(&mut self) {
        let mut groups: Vec<Group> = Vec::new();
        for (i, p) in self.entries.iter().enumerate() {
            match groups.iter_mut().find(|g| g.len == p.len) {
                Some(g) => g.tags.push((p.tag, i)),
                None => groups.push(Group {
                    len: p.len,
                    pow: (0..p.len).fold(1u64, |acc, _| acc.wrapping_mul(self.base)),
                    tags: vec![(p.tag, i)],
                }),
            }
        }
        groups.sort_by_key(|g| std::cmp::Reverse(g.len));
        self.groups = groups;
    }

    fn save(&self) {
        let Some(dir) = &self.dir else { return };
        let text: String = self
            .entries
            .iter()
            .map(|p| format!("{} {} {} {}\n", hex(&p.mac), p.len, p.tag, p.expires_ms))
            .collect();
        if let Err(e) = write_private(&dir.join(PRINTS_FILE), text.as_bytes()) {
            eprintln!("tyba: impressões da redação não gravaram ({:?})", e.kind());
        }
    }

    /// Passa a redigir `value`, agora e depois de reiniciar. Curto demais
    /// não entra (quem roda o snippet já recusou).
    pub(crate) fn remember(&mut self, value: &str) {
        if value.chars().count() < MIN_CHARS {
            return;
        }
        let now = now_ms();
        let mac = self.mac(value.as_bytes());
        let tag = self.tag(self.rolling(value.as_bytes()));
        self.entries.retain(|p| p.expires_ms > now && p.mac != mac);
        self.entries.push(Print {
            mac,
            len: value.len(),
            tag,
            expires_ms: now + TTL_MS,
        });
        self.reindex();
        self.save();
    }

    /// Os trechos de `input` cuja impressão está guardada viram a marca.
    ///
    /// O caro é o HMAC, e ele quase nunca roda. Uma janela só é candidata se
    /// fica inteira num trecho de bytes que um segredo pode ter, começa e
    /// acaba numa fronteira de palavra e tem um dos comprimentos guardados.
    /// Dela sai um hash rolante (O(1) por janela) e a etiqueta de 16 bits; só
    /// quando a etiqueta bate (1 em 65 536 por impressão) o HMAC confirma.
    ///
    /// A etiqueta é um hash com chave: sem a chave não diz nada do valor; com
    /// ela, quem já pode testar palpites pelo HMAC só ganha um filtro mais
    /// barato, um fator constante que não chega perto de compensar os 12
    /// caracteres mínimos (77^12 ≈ 2^75 palpites).
    pub(crate) fn redact<'a>(&self, input: &'a str) -> Cow<'a, str> {
        let Some(shortest) = self.groups.last().map(|g| g.len) else {
            return Cow::Borrowed(input);
        };
        let bytes = input.as_bytes();
        if bytes.len() < shortest {
            return Cow::Borrowed(input);
        }
        let word = |b: u8| b.is_ascii_alphanumeric();
        // Fronteira em `i` (dentro do trecho): começo, fim, ou a troca entre
        // letra/dígito e o resto. O segredo não é pedaço de palavra maior.
        let edge = |i: usize| i == 0 || i == bytes.len() || !(word(bytes[i - 1]) && word(bytes[i]));
        let mut out: Option<String> = None;
        let mut last = 0;
        PREFIX.with(|prefix| {
            let mut prefix = prefix.borrow_mut();
            let mut run = 0;
            while run < bytes.len() {
                if !secret_byte(bytes[run]) {
                    run += 1;
                    continue;
                }
                let end = run + bytes[run..].iter().take_while(|&&b| secret_byte(b)).count();
                if end - run >= shortest {
                    prefix.clear();
                    prefix.push(0);
                    let mut h = 0u64;
                    for &b in &bytes[run..end] {
                        h = h.wrapping_mul(self.base).wrapping_add(u64::from(b) + 1);
                        prefix.push(h);
                    }
                    let mut s = run;
                    while s + shortest <= end {
                        let hit = edge(s)
                            .then(|| {
                                self.groups.iter().find(|g| {
                                    let e = s + g.len;
                                    e <= end && edge(e) && {
                                        let hash = prefix[e - run]
                                            .wrapping_sub(prefix[s - run].wrapping_mul(g.pow));
                                        let tag = self.tag(hash);
                                        g.tags.iter().any(|&(t, i)| {
                                            t == tag && {
                                                let p = &self.entries[i];
                                                p.mac == self.mac(&bytes[s..e])
                                                    && p.expires_ms > now_ms()
                                            }
                                        })
                                    }
                                })
                            })
                            .flatten();
                        match hit {
                            Some(g) => {
                                let o = out.get_or_insert_with(String::new);
                                o.push_str(&input[last..s]);
                                o.push_str(REDACTION_MARK);
                                s += g.len;
                                last = s;
                            }
                            None => s += 1,
                        }
                    }
                }
                run = end;
            }
        });
        match out {
            None => Cow::Borrowed(input),
            Some(mut o) => {
                o.push_str(&input[last..]);
                Cow::Owned(o)
            }
        }
    }
}

/// Carrega (ou cria) o estado da pasta de dados do app. O arranque chama
/// antes de qualquer replay gravar.
pub fn load(dir: &Path) {
    *PRINTS.write() = Prints::open(dir);
}

/// Ver [`Prints::remember`].
pub fn remember(value: &str) {
    PRINTS.write().remember(value);
}

pub(crate) fn redact(input: &str) -> Cow<'_, str> {
    PRINTS.read().redact(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sintético, montado por partes: não é token de serviço nenhum.
    fn secret() -> String {
        format!("{}-{}", "segredo_falso", "9f8e7d6c5b4a")
    }

    #[test]
    fn a_new_process_redacts_what_the_old_one_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let value = secret();
        let mut before = Prints::open(dir.path());
        before.remember(&value);
        drop(before);

        for name in [KEY_FILE, PRINTS_FILE] {
            let disk = std::fs::read(dir.path().join(name)).unwrap();
            assert!(
                !String::from_utf8_lossy(&disk).contains(&value),
                "o valor foi para {name}"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(dir.path().join(name))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o600, "{name}");
            }
        }

        let after = Prints::open(dir.path());
        for line in [
            format!("curl -H 'Authorization: Bearer {value}' https://api.exemplo.test/x"),
            format!("> Authorization: Bearer {value}\r"),
            format!("{{\"token\":\"{value}\"}}"),
            format!("?key={value}&page=2"),
            value.clone(),
        ] {
            let out = after.redact(&line);
            assert!(!out.contains(&value), "{out}");
            assert!(out.contains(REDACTION_MARK), "{out}");
        }
        // Pedaço de uma palavra maior não é o segredo.
        let glued = format!("x{value}");
        assert_eq!(after.redact(&glued), glued);
        assert_eq!(after.redact("nada aqui"), "nada aqui");
    }

    #[test]
    fn another_install_key_does_not_match() {
        let value = secret();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        Prints::open(a.path()).remember(&value);
        assert_eq!(Prints::open(b.path()).redact(&value), value);
    }

    #[test]
    fn expired_and_short_prints_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut prints = Prints::open(dir.path());
        prints.remember("curtinho");
        assert!(prints.entries.is_empty());
        prints.remember(&secret());
        prints.entries[0].expires_ms = now_ms() - 1;
        prints.save();
        assert_eq!(prints.redact(&secret()), secret());
        assert!(Prints::open(dir.path()).entries.is_empty());
    }

    #[test]
    fn a_broken_key_file_is_kept_aside_and_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        Prints::open(dir.path()).remember(&secret());
        std::fs::write(dir.path().join(KEY_FILE), b"torta").unwrap();
        let fresh = Prints::open(dir.path());
        assert!(fresh.entries.is_empty());
        assert_eq!(
            std::fs::read(dir.path().join(KEY_FILE)).unwrap().len(),
            KEY_LEN
        );
        assert_eq!(
            std::fs::read(dir.path().join("redact.key.corrupt")).unwrap(),
            b"torta"
        );
    }

    /// Erro de leitura que não é "não existe" não troca a chave: a pasta
    /// fica como estava, e esta execução usa só memória.
    #[test]
    fn an_unreadable_key_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        Prints::open(dir.path()).remember(&secret());
        let prints_before = std::fs::read(dir.path().join(PRINTS_FILE)).unwrap();
        // Uma pasta no lugar do arquivo: o `read` falha sem ser NotFound.
        let key = dir.path().join(KEY_FILE);
        std::fs::rename(&key, dir.path().join("guardada")).unwrap();
        std::fs::create_dir(&key).unwrap();
        let mut prints = Prints::open(dir.path());
        assert!(prints.dir.is_none());
        prints.remember(&format!("{}{}", "outro_falso_", "0000aaaa"));
        assert!(key.is_dir(), "a chave não foi trocada");
        assert_eq!(
            std::fs::read(dir.path().join(PRINTS_FILE)).unwrap(),
            prints_before
        );
    }

    /// Pega regressão grosseira de desempenho: 2 000 linhas de log com 20
    /// impressões de comprimentos diferentes. Antes do filtro (HMAC por
    /// janela) isto levava segundos mesmo em release; agora são poucos ms, e
    /// o teto é folgado para o build de debug.
    #[test]
    fn redacting_with_many_prints_stays_cheap() {
        let mut prints = Prints::ephemeral();
        for n in 0..20 {
            prints.remember(&format!("{}{}", "imp_falsa_", "x".repeat(4 + n * 3)));
        }
        let line = "INFO request id=4821 path=/v1/pedidos/77 status=200 GET \
                    https://api.exemplo.dev/v1/x?page=2 {\"ok\":true, elapsed=12ms \
                    [worker-3] 2026-12-11T10:00:00Z src/main.rs:42: compiling foo_bar";
        let started = std::time::Instant::now();
        for _ in 0..2_000 {
            assert!(matches!(prints.redact(line), Cow::Borrowed(_)));
        }
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }
}
