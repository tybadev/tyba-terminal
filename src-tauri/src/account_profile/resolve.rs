//! Qual perfil pega uma pasta.
//!
//! - `~/x/*` (ou `~/x`): toda pasta dentro de `~/x` e a própria `~/x`.
//! - `~/clients/acme-*`: curinga só no **último** componente; casa a pasta
//!   cujo nome bate, e tudo dentro dela. Curinga no meio é recusado.
//! - Mais de um perfil pega a pasta: vence o prefixo literal mais longo;
//!   empate, o perfil criado antes (a ordem da lista).
//! - Compara caminho canônico (symlink resolvido) dos dois lados.

use std::path::{Component, Path, PathBuf};

use super::AccountProfile;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternError {
    Empty,
    /// Nem `~/…` nem absoluto.
    NotAbsolute,
    WildcardInMiddle,
}

/// Um padrão de pasta já lido: a base canônica e o curinga do último
/// componente (`None` = a base e tudo dentro).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    base: PathBuf,
    glob: Option<String>,
}

fn expand(raw: &str, home: &Path) -> Option<PathBuf> {
    if raw == "~" {
        return Some(home.to_path_buf());
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return Some(home.join(rest));
    }
    let path = PathBuf::from(raw);
    path.is_absolute().then_some(path)
}

impl Pattern {
    pub fn parse(raw: &str, home: &Path) -> Result<Self, PatternError> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(PatternError::Empty);
        }
        let path = expand(raw, home).ok_or(PatternError::NotAbsolute)?;
        let parts: Vec<Component> = path.components().collect();
        let Some((last, parents)) = parts.split_last() else {
            return Err(PatternError::Empty);
        };
        if parents
            .iter()
            .any(|c| c.as_os_str().to_string_lossy().contains('*'))
        {
            return Err(PatternError::WildcardInMiddle);
        }
        let last_text = last.as_os_str().to_string_lossy().into_owned();
        let parent: PathBuf = parents.iter().collect();
        let (base, glob) = if !last_text.contains('*') {
            (path.clone(), None)
        } else if last_text.chars().all(|c| c == '*') {
            (parent, None)
        } else {
            (parent, Some(last_text))
        };
        Ok(Self {
            base: crate::repo::canonicalize_or(&base),
            glob,
        })
    }

    /// A pasta concreta do padrão: a base de `~/x/*`, o pai de `~/c/acme-*`.
    pub fn anchor(&self) -> &Path {
        &self.base
    }

    /// Mesmo padrão depois de lido (`~/x` e `~/x/*` são o mesmo).
    pub fn same_as(&self, other: &Pattern) -> bool {
        self == other
    }

    /// Tamanho do prefixo literal, para o "mais específico vence".
    pub fn literal_len(&self) -> usize {
        let base = self.base.as_os_str().len();
        match &self.glob {
            None => base,
            Some(glob) => base + 1 + glob.find('*').unwrap_or(glob.len()),
        }
    }

    /// `path` já canônico.
    pub fn matches(&self, path: &Path) -> bool {
        let Ok(rest) = path.strip_prefix(&self.base) else {
            return false;
        };
        match &self.glob {
            None => true,
            Some(glob) => rest
                .components()
                .next()
                .is_some_and(|first| glob_match(glob, &first.as_os_str().to_string_lossy())),
        }
    }
}

/// `*` casa qualquer sequência (inclusive vazia); o resto é literal.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pieces: Vec<&str> = pattern.split('*').collect();
    let (first, rest) = pieces.split_first().expect("split devolve ao menos um");
    let Some(mut tail) = text.strip_prefix(first) else {
        return false;
    };
    let Some((last, middle)) = rest.split_last() else {
        return tail.is_empty();
    };
    for piece in middle {
        match tail.find(piece) {
            Some(at) => tail = &tail[at + piece.len()..],
            None => return false,
        }
    }
    tail.len() >= last.len() && tail.ends_with(last)
}

/// O perfil da pasta `path`, entre `profiles` na ordem de criação.
pub fn resolve<'a>(
    profiles: &'a [AccountProfile],
    path: &Path,
    home: &Path,
) -> Option<&'a AccountProfile> {
    let path = crate::repo::canonicalize_or(path);
    let mut best: Option<(usize, &AccountProfile)> = None;
    for profile in profiles {
        for raw in &profile.folders {
            let Ok(pattern) = Pattern::parse(raw, home) else {
                continue;
            };
            if !pattern.matches(&path) {
                continue;
            }
            let len = pattern.literal_len();
            if best.is_none_or(|(b, _)| len > b) {
                best = Some((len, profile));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// A pasta que conta para o perfil: a do repo quando a sessão roda num
/// worktree (nunca o caminho em `~/.tyba/worktrees`), senão a pedida.
pub fn folder_for(requested: &Path, repo_root: Option<&Path>) -> PathBuf {
    if let Some(root) = repo_root {
        return root.to_path_buf();
    }
    if crate::worktree::is_managed(requested) {
        if let Ok(main) = crate::worktree::main_repo_of(requested) {
            return main;
        }
    }
    requested.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::super::{GitAccess, ProfileColor};
    use super::*;

    fn profile(id: &str, folders: &[&str]) -> AccountProfile {
        AccountProfile {
            id: id.into(),
            name: id.into(),
            color: ProfileColor::Blue,
            folders: folders.iter().map(|s| s.to_string()).collect(),
            git_access: GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: Vec::new(),
        }
    }

    fn mkdir(p: &Path) -> PathBuf {
        std::fs::create_dir_all(p).unwrap();
        p.to_path_buf()
    }

    #[test]
    fn glob_matches_only_star() {
        assert!(glob_match("acme-*", "acme-web"));
        assert!(glob_match("acme-*", "acme-"));
        assert!(!glob_match("acme-*", "acm"));
        assert!(!glob_match("acme-*", "xacme-web"));
        assert!(glob_match("*-api", "acme-api"));
        assert!(glob_match("a*b*c", "aXbYc"));
        assert!(!glob_match("a*b*c", "aXbY"));
        assert!(glob_match("exato", "exato"));
        assert!(!glob_match("exato", "exatos"));
    }

    #[test]
    fn wildcard_only_in_the_last_component() {
        let home = Path::new("/h");
        assert_eq!(
            Pattern::parse("~/*/acme", home),
            Err(PatternError::WildcardInMiddle)
        );
        assert_eq!(
            Pattern::parse("~/a*/b/*", home),
            Err(PatternError::WildcardInMiddle)
        );
        assert_eq!(
            Pattern::parse("acme/*", home),
            Err(PatternError::NotAbsolute)
        );
        assert!(Pattern::parse("~/clients/acme-*", home).is_ok());
        assert!(Pattern::parse("~/acme/*", home).is_ok());
        // `~/x/*` e `~/x` são o mesmo padrão.
        assert!(Pattern::parse("~/x/*", home)
            .unwrap()
            .same_as(&Pattern::parse("~/x", home).unwrap()));
    }

    #[test]
    fn longest_literal_prefix_wins_and_tie_goes_to_the_older() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let web = mkdir(&home.join("clients/acme-web/src"));
        let other = mkdir(&home.join("clients/zeta"));
        let profiles = vec![
            profile("clientes", &["~/clients/*"]),
            profile("acme", &["~/clients/acme-*"]),
        ];
        assert_eq!(resolve(&profiles, &web, home).unwrap().id, "acme");
        assert_eq!(resolve(&profiles, &other, home).unwrap().id, "clientes");
        // A própria `~/clients` é do `~/clients/*`; `~/clients-old` não.
        assert_eq!(
            resolve(&profiles, &home.join("clients"), home).unwrap().id,
            "clientes"
        );
        let old = mkdir(&home.join("clients-old"));
        assert!(resolve(&profiles, &old, home).is_none());

        // Empate: o criado antes.
        let tie = vec![
            profile("primeiro", &["~/clients/acme-*"]),
            profile("segundo", &["~/clients/acme-*"]),
        ];
        assert_eq!(resolve(&tie, &web, home).unwrap().id, "primeiro");
    }

    #[test]
    fn literal_beats_shorter_wildcard() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let deep = mkdir(&home.join("work/acme/app"));
        let profiles = vec![
            profile("work", &["~/work/*"]),
            profile("acme", &["~/work/acme"]),
        ];
        assert_eq!(resolve(&profiles, &deep, home).unwrap().id, "acme");
    }

    #[test]
    fn symlink_is_resolved_on_both_sides() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let real = mkdir(&home.join("real/acme"));
        mkdir(&real.join("app"));
        #[cfg(unix)]
        {
            // O padrão aponta o link; a pasta chega pelo caminho real.
            std::os::unix::fs::symlink(home.join("real"), home.join("link")).unwrap();
            let profiles = vec![profile("acme", &["~/link/acme/*"])];
            assert_eq!(
                resolve(&profiles, &real.join("app"), home).unwrap().id,
                "acme"
            );
            // E o contrário: padrão no real, pasta pelo link.
            let profiles = vec![profile("acme", &["~/real/acme/*"])];
            assert_eq!(
                resolve(&profiles, &home.join("link/acme/app"), home)
                    .unwrap()
                    .id,
                "acme"
            );
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// Worktree fora das pastas do perfil resolve pelo repo, não pelo
    /// caminho do worktree.
    #[test]
    fn worktree_resolves_by_its_repo_root() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let repo = mkdir(&home.join("acme/app"));
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "x"]);
        let wt = home.join("elsewhere/wt");
        mkdir(&home.join("elsewhere"));
        git(&repo, &["worktree", "add", "-q", wt.to_str().unwrap()]);

        let profiles = vec![profile("acme", &["~/acme/*"])];
        assert!(resolve(&profiles, &wt, home).is_none());
        let main = crate::worktree::main_repo_of(&wt).unwrap();
        let folder = folder_for(&wt, Some(&main));
        assert_eq!(resolve(&profiles, &folder, home).unwrap().id, "acme");
        // Sem repo_root e fora da pasta de worktrees do TYBA: vale a pedida.
        assert_eq!(folder_for(&wt, None), wt);
    }
}
