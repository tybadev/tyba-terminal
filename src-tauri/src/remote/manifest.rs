//! O manifesto do `tyba-ptyd` que o bundle leva (bloco R1.7):
//! `<resource_dir>/remote-server/tyba-ptyd.sha256`, no formato do
//! `sha256sum` — uma linha `<64 hex minúsculo><2 espaços>tyba-ptyd-<versão>-<alvo>`
//! por binário, que fica ao lado com esse mesmo nome. Só vale a linha da
//! versão do app: uma instalação por tarball pode achar o `/usr/lib/Tyba` de
//! outra versão, e esse bundle não serve. O parser é estrito: qualquer linha
//! fora do formato invalida o arquivo inteiro.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use super::locate::candidate_path;
use super::Target;

/// Pasta dos binários dentro do `resource_dir`.
pub const BUNDLE_DIR: &str = "remote-server";
/// O manifesto dentro de [`BUNDLE_DIR`].
pub const MANIFEST_FILE: &str = "tyba-ptyd.sha256";
/// Bem mais que duas linhas de 64 + nome; o resto é lixo.
const MAX_MANIFEST: u64 = 4096;

/// O triplo Rust do binário de cada alvo no bundle. Só Linux: o macOS remoto
/// só usa o TYBA que já estiver lá (decisão 3), e o bundle não leva Mac.
pub fn bundle_triple(target: Target) -> Option<&'static str> {
    match target {
        Target::LinuxX86_64 => Some("x86_64-unknown-linux-musl"),
        Target::LinuxAarch64 => Some("aarch64-unknown-linux-musl"),
        Target::MacosX86_64 | Target::MacosAarch64 => None,
    }
}

/// `tyba-ptyd-<versão>-<triplo>`: o nome no manifesto e o do arquivo.
pub fn bundle_file(version: &str, target: Target) -> Option<String> {
    Some(format!("tyba-ptyd-{version}-{}", bundle_triple(target)?))
}

/// `(versão, alvo)` de um nome bem formado; versão que não cabe num nome de
/// arquivo ou triplo desconhecido é `None`.
fn split_name(name: &str) -> Option<(&str, Target)> {
    let rest = name.strip_prefix("tyba-ptyd-")?;
    [Target::LinuxX86_64, Target::LinuxAarch64]
        .into_iter()
        .find_map(|t| {
            let version = rest.strip_suffix(bundle_triple(t)?)?.strip_suffix('-')?;
            candidate_path(version).map(|_| (version, t))
        })
}

/// Os sha256 do bundle por alvo, da versão do app. Vazio = build sem os
/// binários (dev) ou bundle de outra versão: todo alvo vira `Unsupported`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    dir: PathBuf,
    version: String,
    hashes: HashMap<Target, [u8; 32]>,
}

impl Manifest {
    /// O sha256 esperado do alvo; é o `expected` do `locate`/`install`.
    pub fn expected(&self, target: Target) -> Option<[u8; 32]> {
        self.hashes.get(&target).copied()
    }

    /// O binário local do alvo (o arquivo com o nome exato da linha), só se
    /// o manifesto o lista.
    pub fn binary(&self, target: Target) -> Option<PathBuf> {
        self.hashes.get(&target)?;
        Some(self.dir.join(bundle_file(&self.version, target)?))
    }
}

#[derive(Debug)]
pub enum ManifestError {
    Read(std::io::Error),
    Malformed(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(e) => write!(f, "falha ao ler o manifesto do tyba-ptyd: {e}"),
            Self::Malformed(d) => write!(f, "manifesto do tyba-ptyd inválido: {d}"),
        }
    }
}

impl std::error::Error for ManifestError {}

fn hex32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Cada linha terminada em `\n` e no formato, sem nome repetido; ao menos
/// uma. Só as linhas de `app_version` entram; as de outra versão são
/// conferidas e ignoradas.
fn parse(raw: &[u8], app_version: &str) -> Result<HashMap<Target, [u8; 32]>, ManifestError> {
    let bad = ManifestError::Malformed;
    let text = std::str::from_utf8(raw).map_err(|_| bad("não é UTF-8".into()))?;
    let body = text
        .strip_suffix('\n')
        .ok_or_else(|| bad("sem a quebra final".into()))?;
    let mut seen = HashSet::new();
    let mut out = HashMap::new();
    for line in body.split('\n') {
        let (hex, name) = line
            .split_once("  ")
            .ok_or_else(|| bad(format!("linha {line:?}")))?;
        let hash = hex32(hex).ok_or_else(|| bad(format!("hash {hex:?}")))?;
        let (version, target) = split_name(name).ok_or_else(|| bad(format!("arquivo {name:?}")))?;
        if !seen.insert(name) {
            return Err(bad(format!("{name} repetido")));
        }
        if version == app_version {
            out.insert(target, hash);
        }
    }
    Ok(out)
}

/// Lê `<resource_dir>/remote-server/tyba-ptyd.sha256` e fica com as linhas
/// de `app_version` (= `tyba_ptyd::VERSION`). Sem o arquivo (dev build)
/// devolve o manifesto vazio; arquivo ilegível ou fora do formato é erro, e
/// quem chama não oferece instalar.
pub fn load(resource_dir: &Path, app_version: &str) -> Result<Manifest, ManifestError> {
    let dir = resource_dir.join(BUNDLE_DIR);
    let empty = |dir| Manifest {
        dir,
        version: app_version.to_string(),
        hashes: HashMap::new(),
    };
    let file = match std::fs::File::open(dir.join(MANIFEST_FILE)) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(empty(dir)),
        Err(e) => return Err(ManifestError::Read(e)),
    };
    let mut raw = Vec::new();
    file.take(MAX_MANIFEST + 1)
        .read_to_end(&mut raw)
        .map_err(ManifestError::Read)?;
    if raw.len() as u64 > MAX_MANIFEST {
        return Err(ManifestError::Malformed("grande demais".into()));
    }
    let hashes = parse(&raw, app_version)?;
    Ok(Manifest {
        hashes,
        ..empty(dir)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: &str = "9.9.9";
    const X86: &str = "tyba-ptyd-9.9.9-x86_64-unknown-linux-musl";
    const ARM: &str = "tyba-ptyd-9.9.9-aarch64-unknown-linux-musl";

    fn write(dir: &Path, content: &[u8]) {
        let rs = dir.join(BUNDLE_DIR);
        std::fs::create_dir_all(&rs).unwrap();
        std::fs::write(rs.join(MANIFEST_FILE), content).unwrap();
    }

    #[test]
    fn manifesto_do_release() {
        let res = tempfile::tempdir().unwrap();
        let a = "0123456789abcdef".repeat(4);
        let b = "f".repeat(64);
        write(res.path(), format!("{a}  {X86}\n{b}  {ARM}\n").as_bytes());

        let m = load(res.path(), V).unwrap();
        let mut want_a = [0u8; 32];
        for (i, byte) in want_a.iter_mut().enumerate() {
            *byte = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef][i % 8];
        }
        assert_eq!(m.expected(Target::LinuxX86_64), Some(want_a));
        assert_eq!(m.expected(Target::LinuxAarch64), Some([0xff; 32]));
        assert_eq!(m.expected(Target::MacosAarch64), None);
        assert_eq!(m.expected(Target::MacosX86_64), None);
        assert_eq!(
            m.binary(Target::LinuxAarch64),
            Some(res.path().join(BUNDLE_DIR).join(ARM))
        );
        assert_eq!(m.binary(Target::MacosAarch64), None);
    }

    #[test]
    fn versao_com_hifen_e_a_do_crate() {
        let res = tempfile::tempdir().unwrap();
        let name = "tyba-ptyd-1.0.0-beta.2-x86_64-unknown-linux-musl";
        write(
            res.path(),
            format!("{}  {name}\n", "a".repeat(64)).as_bytes(),
        );
        let m = load(res.path(), "1.0.0-beta.2").unwrap();
        assert_eq!(m.expected(Target::LinuxX86_64), Some([0xaa; 32]));
        assert_eq!(
            m.binary(Target::LinuxX86_64),
            Some(res.path().join(BUNDLE_DIR).join(name))
        );
        let ours = bundle_file(tyba_ptyd::VERSION, Target::LinuxX86_64).unwrap();
        assert_eq!(
            split_name(&ours),
            Some((tyba_ptyd::VERSION, Target::LinuxX86_64))
        );
    }

    #[test]
    fn so_um_alvo_vale_e_o_outro_fica_sem() {
        let res = tempfile::tempdir().unwrap();
        write(
            res.path(),
            format!("{}  {ARM}\n", "a".repeat(64)).as_bytes(),
        );
        let m = load(res.path(), V).unwrap();
        assert_eq!(m.expected(Target::LinuxAarch64), Some([0xaa; 32]));
        assert_eq!(m.expected(Target::LinuxX86_64), None);
        assert_eq!(m.binary(Target::LinuxX86_64), None);
    }

    #[test]
    fn bundle_de_outra_versao_nao_serve() {
        let res = tempfile::tempdir().unwrap();
        let a = "a".repeat(64);
        write(
            res.path(),
            format!("{a}  tyba-ptyd-1.0.0-x86_64-unknown-linux-musl\n{a}  {ARM}\n").as_bytes(),
        );
        let m = load(res.path(), V).unwrap();
        assert_eq!(
            m.expected(Target::LinuxX86_64),
            None,
            "linha de outra versão"
        );
        assert_eq!(m.expected(Target::LinuxAarch64), Some([0xaa; 32]));
        let m = load(res.path(), "9.9.10").unwrap();
        assert_eq!(m.expected(Target::LinuxAarch64), None);
        assert_eq!(m.binary(Target::LinuxAarch64), None);
    }

    #[test]
    fn sem_pasta_e_dev_build() {
        let res = tempfile::tempdir().unwrap();
        let m = load(&res.path().join("nao-existe"), V).unwrap();
        for t in [
            Target::LinuxX86_64,
            Target::LinuxAarch64,
            Target::MacosX86_64,
            Target::MacosAarch64,
        ] {
            assert_eq!(m.expected(t), None);
            assert_eq!(m.binary(t), None);
        }
    }

    #[test]
    fn qualquer_desvio_invalida_o_arquivo() {
        let a = "a".repeat(64);
        for bad in [
            String::new(),
            "\n".into(),
            format!("{a}  {X86}"),
            format!("{a}  {X86}\r\n"),
            format!("{a} {X86}\n"),
            format!("{a}   {X86}\n"),
            format!("{a} *{X86}\n"),
            format!("{}  {X86}\n", a.to_uppercase()),
            format!("{}  {X86}\n", &a[..63]),
            format!("{a}a  {X86}\n"),
            format!("{}g  {X86}\n", &a[..63]),
            // O formato anterior, sem versão.
            format!("{a}  tyba-ptyd-x86_64-unknown-linux-musl\n"),
            format!("{a}  tyba-ptyd-9.9.9-x86_64-unknown-linux-gnu\n"),
            format!("{a}  tyba-ptyd-9 9-x86_64-unknown-linux-musl\n"),
            format!("{a}  tyba-ptyd-9/../9-x86_64-unknown-linux-musl\n"),
            format!("{a}  ../{X86}\n"),
            format!("{a}  {X86}\n{a}  {X86}\n"),
            format!("{a}  {X86}\n\n{a}  {ARM}\n"),
            format!("# comentario\n{a}  {X86}\n"),
            // Linha ruim de outra versão também derruba o arquivo.
            format!("{a}  {X86}\nzz  tyba-ptyd-1.0.0-x86_64-unknown-linux-musl\n"),
            format!("{a}  {X86}\n").repeat(100),
        ] {
            let res = tempfile::tempdir().unwrap();
            write(res.path(), bad.as_bytes());
            assert!(
                matches!(load(res.path(), V), Err(ManifestError::Malformed(_))),
                "{bad:?}"
            );
        }
        let res = tempfile::tempdir().unwrap();
        write(res.path(), b"\xff\n");
        assert!(matches!(
            load(res.path(), V),
            Err(ManifestError::Malformed(_))
        ));
    }
}
