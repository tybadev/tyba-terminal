//! O `tyba-ptyd` que o bundle leva para o host (bloco R1.7) e o sha256
//! esperado de cada alvo.
//!
//! O hash vem **compilado no app** (`TYBA_PTYD_SHA256_<TRIPLO>`, posto pelo
//! job do release), nunca de um arquivo ao lado do binário: no Linux o
//! `resource_dir` pode cair numa pasta que outro usuário local planta (um
//! tarball rodado de `/tmp/x/tyba` resolve `/tmp/lib/Tyba`), e um manifesto lá
//! dentro só provaria que a cópia não corrompeu, não de onde veio. O arquivo
//! do bundle é só a fonte dos bytes, conferidos contra o hash compilado antes
//! de sair daqui. Build sem as variáveis (dev) não tem hash: todo alvo é
//! `Unsupported`.

use std::path::{Path, PathBuf};

use super::Target;

/// Pasta dos binários dentro do `resource_dir`.
pub const BUNDLE_DIR: &str = "remote-server";

/// O triplo Rust do binário de cada alvo no bundle. Só Linux: o macOS remoto
/// só usa o TYBA que já estiver lá (decisão 3), e o bundle não leva Mac.
pub fn bundle_triple(target: Target) -> Option<&'static str> {
    match target {
        Target::LinuxX86_64 => Some("x86_64-unknown-linux-musl"),
        Target::LinuxAarch64 => Some("aarch64-unknown-linux-musl"),
        Target::MacosX86_64 | Target::MacosAarch64 => None,
    }
}

/// O hash como o build recebeu, por alvo. `rerun-if-env-changed` no
/// `build.rs` recompila quando muda.
fn compiled(target: Target) -> Option<&'static str> {
    match target {
        Target::LinuxX86_64 => option_env!("TYBA_PTYD_SHA256_X86_64_UNKNOWN_LINUX_MUSL"),
        Target::LinuxAarch64 => option_env!("TYBA_PTYD_SHA256_AARCH64_UNKNOWN_LINUX_MUSL"),
        Target::MacosX86_64 | Target::MacosAarch64 => None,
    }
}

/// 64 hex minúsculo, nada mais.
fn parse_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn expected_with(
    target: Target,
    source: &dyn Fn(Target) -> Option<&'static str>,
) -> Option<[u8; 32]> {
    parse_hex(source(target)?)
}

/// O sha256 esperado do `tyba-ptyd` do alvo; é o `expected` do
/// `locate`/`install`. `None` (sem binário, ou valor fora do formato) =
/// `Unsupported`.
pub fn expected(target: Target) -> Option<[u8; 32]> {
    expected_with(target, &compiled)
}

/// O arquivo a enviar: `<resource_dir>/remote-server/tyba-ptyd-<versão do
/// app>-<triplo>`. Só a fonte dos bytes; o `install` confere contra
/// [`expected`] antes de enviar.
pub fn binary(resource_dir: &Path, target: Target) -> Option<PathBuf> {
    Some(resource_dir.join(BUNDLE_DIR).join(format!(
        "tyba-ptyd-{}-{}",
        tyba_ptyd::VERSION,
        bundle_triple(target)?
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::install::{read_verified, InstallError};
    use sha2::{Digest, Sha256};

    const ALL: [Target; 4] = [
        Target::LinuxX86_64,
        Target::LinuxAarch64,
        Target::MacosX86_64,
        Target::MacosAarch64,
    ];

    #[test]
    fn valor_compilado_estrito() {
        let a = "0123456789abcdef".repeat(4);
        let mut want = [0u8; 32];
        for (i, byte) in want.iter_mut().enumerate() {
            *byte = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef][i % 8];
        }
        let leaked: &'static str = Box::leak(a.into_boxed_str());
        assert_eq!(
            expected_with(Target::LinuxX86_64, &|_| Some(leaked)),
            Some(want)
        );
        for bad in [
            "",
            "A".repeat(64).leak() as &str,
            "a".repeat(63).leak(),
            "a".repeat(65).leak(),
            format!("{}g", "a".repeat(63)).leak(),
            format!("{} ", "a".repeat(63)).leak(),
            format!("{}\n", "a".repeat(64)).leak(),
            format!("{}  tyba-ptyd", "a".repeat(64)).leak(),
        ] {
            assert_eq!(
                expected_with(Target::LinuxX86_64, &|_| Some(bad)),
                None,
                "{bad:?}"
            );
        }
        assert_eq!(expected_with(Target::LinuxX86_64, &|_| None), None);
    }

    #[test]
    fn mac_nunca_tem_hash_nem_binario() {
        let res = tempfile::tempdir().unwrap();
        for t in [Target::MacosX86_64, Target::MacosAarch64] {
            assert_eq!(compiled(t), None);
            assert_eq!(expected(t), None);
            assert_eq!(binary(res.path(), t), None);
        }
    }

    #[test]
    fn valor_do_build_e_hex_valido_ou_ausente() {
        // Se o build recebeu a variável, ela tem de valer; se não, é dev.
        for t in ALL {
            assert_eq!(compiled(t).is_some(), expected(t).is_some(), "{t:?}");
        }
    }

    #[test]
    fn binario_do_bundle_conferido_contra_o_hash_compilado() {
        let res = tempfile::tempdir().unwrap();
        let path = binary(res.path(), Target::LinuxAarch64).unwrap();
        assert_eq!(
            path,
            res.path().join(BUNDLE_DIR).join(format!(
                "tyba-ptyd-{}-aarch64-unknown-linux-musl",
                tyba_ptyd::VERSION
            ))
        );
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"tyba-ptyd de teste").unwrap();
        let hex: String = Sha256::digest(b"tyba-ptyd de teste")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let hex: &'static str = hex.leak();
        let want = expected_with(Target::LinuxAarch64, &|_| Some(hex)).unwrap();
        assert_eq!(read_verified(&path, &want).unwrap(), b"tyba-ptyd de teste");

        // Bytes trocados no bundle (pasta plantada): recusa antes de enviar.
        std::fs::write(&path, b"binario plantado").unwrap();
        assert!(matches!(
            read_verified(&path, &want),
            Err(InstallError::LocalMismatch)
        ));
    }
}
