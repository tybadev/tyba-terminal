//! Segredo de snippet redigido mesmo depois de o app reiniciar.
//!
//! O literal da redação ([`super::redact::set_literal`]) vive só na memória.
//! Com o PTY no daemon, um `curl` com o token que ainda roda quando o app
//! fecha termina sozinho, e o replay do boot grava bloco e histórico num
//! processo que nunca viu o valor. Gravar o valor para redigir depois seria
//! pôr no disco exatamente o que se quer tirar dele.
//!
//! Por isso o que fica é uma impressão: HMAC-SHA256 do valor com uma chave
//! aleatória da instalação, num arquivo `0600` fora do SQLite (o banco vai em
//! backup e export; a chave não). Junto vão o comprimento, para saber que
//! janelas do texto testar, e a validade ([`TTL_MS`]). Na redação, cada
//! trecho do texto que começa e acaba numa fronteira de palavra e tem um dos
//! comprimentos guardados é testado; o que bate vira a marca.
//!
//! O valor nunca é gravado. O mínimo de [`MIN_CHARS`] caracteres deixa a
//! força bruta contra a impressão inviável mesmo para quem lê os dois
//! arquivos.

use std::borrow::Cow;
use std::collections::BTreeSet;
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
    expires_ms: i64,
}

pub(crate) struct Prints {
    key: [u8; KEY_LEN],
    dir: Option<PathBuf>,
    entries: Vec<Print>,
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

/// A chave da instalação em `dir`, criada na primeira vez. Um arquivo
/// ilegível ou de tamanho errado vira chave nova (as impressões antigas
/// deixam de bater, e são descartadas por quem chama).
fn load_key(dir: &Path) -> ([u8; KEY_LEN], bool) {
    let path = dir.join(KEY_FILE);
    if let Ok(bytes) = std::fs::read(&path) {
        if let Ok(key) = <[u8; KEY_LEN]>::try_from(bytes.as_slice()) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            return (key, true);
        }
    }
    let key = random_key();
    if let Err(e) = write_private(&path, &key) {
        eprintln!("tyba: chave da redação não gravou: {e}");
    }
    (key, false)
}

fn parse_entries(text: &str, now: i64) -> Vec<Print> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split(' ');
            let mac = <[u8; 32]>::try_from(unhex(parts.next()?)?.as_slice()).ok()?;
            let len = parts.next()?.parse().ok()?;
            let expires_ms = parts.next()?.parse().ok()?;
            (expires_ms > now).then_some(Print {
                mac,
                len,
                expires_ms,
            })
        })
        .collect()
}

impl Prints {
    /// Sem pasta: só memória, com chave da execução (testes, app sem pasta
    /// de dados).
    fn ephemeral() -> Self {
        Self {
            key: random_key(),
            dir: None,
            entries: Vec::new(),
        }
    }

    /// O estado gravado em `dir`, sem as impressões vencidas.
    pub(crate) fn open(dir: &Path) -> Self {
        let (key, existed) = load_key(dir);
        let entries = if existed {
            std::fs::read_to_string(dir.join(PRINTS_FILE))
                .map(|t| parse_entries(&t, now_ms()))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let prints = Self {
            key,
            dir: Some(dir.to_path_buf()),
            entries,
        };
        prints.save();
        prints
    }

    fn mac(&self, value: &[u8]) -> [u8; 32] {
        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5cu8; 64];
        for (i, k) in self.key.iter().enumerate() {
            ipad[i] ^= k;
            opad[i] ^= k;
        }
        let inner = Sha256::new()
            .chain_update(ipad)
            .chain_update(value)
            .finalize();
        Sha256::new()
            .chain_update(opad)
            .chain_update(inner)
            .finalize()
            .into()
    }

    fn save(&self) {
        let Some(dir) = &self.dir else { return };
        let text: String = self
            .entries
            .iter()
            .map(|p| format!("{} {} {}\n", hex(&p.mac), p.len, p.expires_ms))
            .collect();
        if let Err(e) = write_private(&dir.join(PRINTS_FILE), text.as_bytes()) {
            eprintln!("tyba: impressões da redação não gravaram: {e}");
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
        self.entries.retain(|p| p.expires_ms > now && p.mac != mac);
        self.entries.push(Print {
            mac,
            len: value.len(),
            expires_ms: now + TTL_MS,
        });
        self.save();
    }

    /// Os trechos de `input` cuja impressão está guardada viram a marca.
    pub(crate) fn redact<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if self.entries.is_empty() {
            return Cow::Borrowed(input);
        }
        let now = now_ms();
        let live: Vec<&Print> = self.entries.iter().filter(|p| p.expires_ms > now).collect();
        let lens: BTreeSet<usize> = live.iter().map(|p| p.len).collect();
        let Some(&shortest) = lens.first() else {
            return Cow::Borrowed(input);
        };
        if input.len() < shortest {
            return Cow::Borrowed(input);
        }
        let bytes = input.as_bytes();
        let word = |b: u8| b.is_ascii_alphanumeric();
        // Fronteira em `i`: começo, fim, ou a troca entre letra/dígito e o
        // resto. O segredo não pode ser um pedaço de uma palavra maior.
        let edge = |i: usize| i == 0 || i == bytes.len() || !(word(bytes[i - 1]) && word(bytes[i]));
        let mut out = String::new();
        let mut last = 0;
        let mut i = 0;
        while i < bytes.len() {
            let hit = (edge(i) && input.is_char_boundary(i))
                .then(|| {
                    lens.iter().rev().copied().find(|&len| {
                        let end = i + len;
                        end <= bytes.len() && edge(end) && input.is_char_boundary(end) && {
                            let mac = self.mac(&bytes[i..end]);
                            live.iter().any(|p| p.len == len && p.mac == mac)
                        }
                    })
                })
                .flatten();
            match hit {
                Some(len) => {
                    out.push_str(&input[last..i]);
                    out.push_str(REDACTION_MARK);
                    i += len;
                    last = i;
                }
                None => i += 1,
            }
        }
        if last == 0 {
            return Cow::Borrowed(input);
        }
        out.push_str(&input[last..]);
        Cow::Owned(out)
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
    fn a_broken_key_file_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        Prints::open(dir.path()).remember(&secret());
        std::fs::write(dir.path().join(KEY_FILE), b"torta").unwrap();
        let fresh = Prints::open(dir.path());
        assert!(fresh.entries.is_empty());
        assert_eq!(
            std::fs::read(dir.path().join(KEY_FILE)).unwrap().len(),
            KEY_LEN
        );
    }
}
