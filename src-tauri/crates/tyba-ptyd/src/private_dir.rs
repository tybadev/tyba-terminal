//! Pasta privada do dono (0700, dele, sem symlink): a do canal, a do
//! socket do daemon e as da shell integration.

use std::path::Path;

fn integration_denied(reason: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!("diretório de shell integration {reason}"),
    )
}

pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let result = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(dir)
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir(dir)
        }
    };
    match result {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
pub fn verify_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(integration_denied("não é um diretório"));
    }
    if meta.uid() != unsafe { libc::getuid() } {
        return Err(integration_denied("pertence a outro usuário"));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        if std::fs::symlink_metadata(dir)?.permissions().mode() & 0o077 != 0 {
            return Err(integration_denied("acessível a outros usuários"));
        }
    }
    Ok(())
}

/// O que impede `dir` de ser pasta privada de `own_uid`, pelos dados do
/// `lstat` (symlink não é diretório). Puro: o teste usa dados sintéticos,
/// inclusive um dono que só o root criaria.
#[cfg(unix)]
pub fn private_dir_problem(
    is_dir: bool,
    owner: u32,
    mode: u32,
    own_uid: u32,
) -> Option<&'static str> {
    if !is_dir {
        Some("não é um diretório")
    } else if owner != own_uid {
        Some("pertence a outro usuário")
    } else if mode & 0o077 != 0 {
        Some("acessível a outros usuários")
    } else {
        None
    }
}

/// Confere que `dir` já é pasta privada do dono (dele, 0700, sem symlink).
/// Só olha: ao contrário de [`verify_private_dir`], nunca faz `chmod` —
/// serve para pasta que não foi o TYBA que criou (`--socket`, remoto).
#[cfg(unix)]
pub fn check_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let meta = std::fs::symlink_metadata(dir)?;
    match private_dir_problem(meta.is_dir(), meta.uid(), meta.mode(), unsafe {
        libc::getuid()
    }) {
        None => Ok(()),
        Some(reason) => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("a pasta {} {reason}", dir.display()),
        )),
    }
}

#[cfg(not(unix))]
pub fn verify_private_dir(dir: &Path) -> std::io::Result<()> {
    if !std::fs::symlink_metadata(dir)?.is_dir() {
        return Err(integration_denied("não é um diretório"));
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn private_dir_is_an_own_dir_closed_to_others() {
        assert_eq!(private_dir_problem(true, 501, 0o40700, 501), None);
        assert_eq!(
            private_dir_problem(false, 501, 0o120777, 501),
            Some("não é um diretório")
        );
        assert_eq!(
            private_dir_problem(true, 0, 0o40700, 501),
            Some("pertence a outro usuário")
        );
        assert_eq!(
            private_dir_problem(true, 501, 0o40777, 501),
            Some("acessível a outros usuários")
        );
        assert_eq!(
            private_dir_problem(true, 501, 0o40750, 501),
            Some("acessível a outros usuários")
        );
    }

    /// Conferir nunca aperta a permissão: a pasta 0777 continua 0777.
    #[test]
    fn check_private_dir_never_chmods() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(check_private_dir(&dir).is_err());
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o777);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(check_private_dir(&dir).is_ok());
        let link = root.path().join("l");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(check_private_dir(&link).is_err());
    }
}
