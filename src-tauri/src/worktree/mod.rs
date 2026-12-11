//! Worktrees: boundary de escrita de cada sessão de agente (Fase 3).
//!
//! Regras dos docs:
//! - shell-out para o binário `git` (não git2/gitoxide no MVP)
//! - sempre `-z`, `--no-color`, `-c core.quotePath=false`
//! - three-dot semantics: diff contra `base_ref` salvo na criação
//! - `git stash` NUNCA na automação (compartilhado entre worktrees)

pub mod branches;
pub mod conflicts;
pub mod diff;
pub mod graph;
pub mod log;
pub mod ops;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use sha2::Digest;

#[cfg(windows)]
const HOOKS_PATH: &str = "core.hooksPath=NUL";
#[cfg(not(windows))]
const HOOKS_PATH: &str = "core.hooksPath=/dev/null";

fn git_base(path: &Path) -> Command {
    let mut cmd = Command::new("git");
    crate::repo::no_console_window(&mut cmd);
    cmd.arg("-C").arg(path);
    cmd.args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "diff.external=",
        "-c",
        "core.quotePath=false",
        "-c",
        "core.pager=cat",
        "-c",
        HOOKS_PATH,
        "--no-optional-locks",
    ]);
    cmd
}

fn caged(path: &Path, profile: crate::sandbox::git::GitProfile, extra: &[PathBuf]) -> Command {
    with_git_env(
        crate::sandbox::git::wrap(git_base(path), profile, path, extra),
        profile,
    )
}

fn with_git_env(mut cmd: Command, profile: crate::sandbox::git::GitProfile) -> Command {
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_NAMESPACE")
        .env_remove("GIT_CEILING_DIRECTORIES")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_COUNT")
        .stdin(Stdio::null());
    // Fora do perfil de rede, o git do core não fala com remoto nenhum — nem pra
    // buscar sob demanda um objeto que falta (partial clone), o que rodaria o
    // transporte que o config do repo escolher. `GIT_ALLOW_PROTOCOL` vazio nega
    // todo transporte e, sendo env, ganha de qualquer `protocol.*.allow` do
    // repo; `GIT_NO_LAZY_FETCH` (git mais novo) nem tenta. Custo conhecido: num
    // partial clone legítimo, o diff de um blob que nunca foi baixado falha em
    // vez de buscar.
    if profile != crate::sandbox::git::GitProfile::Network {
        cmd.env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "");
    }
    cmd
}

/// Ops read-only. Jaula deny-all-write: um filtro de conteúdo hostil roda mas
/// não escreve nada — a RCE do #42 fica inofensiva. Default: um writer que
/// esquecer de usar `git_in_rw` cai aqui e quebra alto no teste, nunca vira furo.
pub fn git_in(path: &Path) -> Command {
    caged(path, crate::sandbox::git::GitProfile::ReadOnly, &[])
}

/// Ops que escrevem no repo (`add`, `commit`, `merge`, `checkout`, `branch`,
/// `worktree`, `reset`). A jaula libera escrita só no repo + worktrees geridos;
/// o `clean`/`smudge` do filtro fica preso ali, sem rede nem escrita fora.
pub fn git_in_rw(path: &Path) -> Command {
    caged(path, crate::sandbox::git::GitProfile::Write, &[])
}

/// Só-leitura no repo, com escrita liberada só em `scratch` (fora do repo).
/// Para quem grava índice e objetos num diretório próprio: um filtro `clean`
/// roda, mas não escreve no repo nem nos worktrees geridos.
pub fn git_in_scratch(path: &Path, scratch: &Path) -> Command {
    caged(
        path,
        crate::sandbox::git::GitProfile::Scratch,
        &[scratch.to_path_buf()],
    )
}

/// Como `git_in_rw`, mas libera escrita também em `extra` — usado pelo
/// `worktree add`/`remove`, que escrevem no diretório gerido, fora do repo.
pub fn git_in_rw_within(path: &Path, extra: &[PathBuf]) -> Command {
    caged(path, crate::sandbox::git::GitProfile::Write, extra)
}

/// Ops que **criam commit** (`commit`, `commit-tree`, `merge` que gera commit
/// de merge): jaula só quando o detector vê config perigosa, porque o
/// assinador do dono (`commit.gpgsign`) não funciona dentro dela. Ver
/// [`crate::sandbox::git::wrap_detected`].
pub fn git_in_signing(path: &Path) -> Command {
    let profile = crate::sandbox::git::GitProfile::Write;
    with_git_env(
        crate::sandbox::git::wrap_detected(git_base(path), profile, path, &[]),
        profile,
    )
}

/// Ops de rede (`push`, `fetch`, `ls-remote`). Não rodam filtro de conteúdo do
/// worktree — não são o vetor — e precisam de rede + credencial.
pub fn git_in_net(path: &Path) -> Command {
    caged(path, crate::sandbox::git::GitProfile::Network, &[])
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Worktree {
    /// ~/.tyba/worktrees/<repo>/<branch>
    pub path: PathBuf,
    /// tyba/<slug>-<sufixo curto>
    pub branch: String,
    /// sha da base no momento da criação (base do three-dot diff)
    pub base_ref: String,
    pub dirty: bool,
    pub ahead: u32,
}

/// Descreve um worktree (ou o checkout principal) que **já existe**, sem criar
/// nada. É o que permite subir um agente numa pasta que o usuário já tem aberta
/// — review, conflitos — pelo mesmo caminho de spawn das sessões normais, com
/// sandbox e gate de aprovação, em vez de digitar o binário num shell cru.
pub fn existing(path: &Path) -> Result<Worktree, String> {
    let path = crate::repo::canonicalize_or(path);
    if crate::repo::toplevel(&path).is_none() {
        return Err("a pasta não é um repositório git".into());
    }
    let branch = git_text(
        {
            let mut c = git_in(&path);
            c.args(["rev-parse", "--abbrev-ref", "HEAD"]);
            c
        },
        "branch do worktree",
    )
    .unwrap_or_default();
    Ok(Worktree {
        base_ref: head_sha(&path).unwrap_or_default(),
        dirty: is_dirty(&path).unwrap_or(true),
        ahead: 0,
        branch,
        path,
    })
}

pub(crate) fn run_git(mut cmd: Command, what: &str) -> Result<Vec<u8>, String> {
    let out = cmd.output().map_err(|e| format!("{what}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{what}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

fn git_text(cmd: Command, what: &str) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&run_git(cmd, what)?)
        .trim()
        .to_string())
}

pub struct WorktreeGitDirs {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
}

pub fn resolved_git_dirs(worktree_path: &Path) -> Result<WorktreeGitDirs, String> {
    let git_dir = crate::repo::git_path(worktree_path, "--git-dir")
        .ok_or("git-dir do worktree indisponível")?;
    let common_dir = crate::repo::git_path(worktree_path, "--git-common-dir")
        .ok_or("git-common-dir do worktree indisponível")?;
    Ok(WorktreeGitDirs {
        git_dir: crate::repo::canonicalize_or(&git_dir),
        common_dir: crate::repo::canonicalize_or(&common_dir),
    })
}

pub fn managed_root() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or("HOME indisponível")?;
    Ok(PathBuf::from(home)
        .join(crate::profile::HOME_DIR)
        .join("worktrees"))
}

pub fn slugify(title: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for c in title.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            slug.push(c);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "task".into()
    } else {
        slug
    }
}

fn short_suffix() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

pub fn head_sha(repo: &Path) -> Result<String, String> {
    git_text(
        {
            let mut c = git_in(repo);
            c.args(["rev-parse", "HEAD"]);
            c
        },
        "git rev-parse HEAD",
    )
}

pub fn is_dirty(worktree: &Path) -> Result<bool, String> {
    let out = run_git(
        {
            let mut c = git_in(worktree);
            c.args(["status", "--porcelain", "-z"]);
            c
        },
        "git status",
    )?;
    Ok(!out.is_empty())
}

/// Commits no worktree que não existem em `upstream` (sha ou ref).
pub fn ahead_count(worktree: &Path, upstream: &str) -> Result<u32, String> {
    git_text(
        {
            let mut c = git_in(worktree);
            c.args(["rev-list", "--count", &format!("{upstream}..HEAD")]);
            c
        },
        "git rev-list --count",
    )?
    .parse()
    .map_err(|e| format!("rev-list count: {e}"))
}

const UNBORN_HEAD_MSG: &str = "Este repositório ainda não tem nenhum commit. O worktree precisa de um commit base para congelar o diff — faça um commit inicial e tente de novo.";

pub fn create(repo_root: &Path, title: &str) -> Result<Worktree, String> {
    create_in(&managed_root()?, repo_root, title, None)
}

/// Namespace das branches de PR aberto no TYBA (`tyba/pr/<n>-<sufixo>`). O
/// namespace **não** é exclusivo: um launch config chamado "PR" gera
/// `tyba/pr/<slot>` (`launch_config::slot_branch`), e o usuário pode criar o que
/// quiser à mão. Por isso o prefixo nunca basta: o GC só trata como PR a branch
/// com a base gravada na criação ([`PR_BASE_KEY`]), e o reuso de sessão exige o
/// formato exato ([`is_pr_branch`]).
pub const PR_BRANCH_NS: &str = "tyba/pr/";

/// Chave de config (`branch.<branch>.tybaPrBase`) com o head do PR em que a
/// branch nasceu. Gravada por [`create_in`]; é a base do "não mergeado" no GC.
const PR_BASE_KEY: &str = "tybaPrBase";

/// Prefixo das branches do PR `number`: `tyba/pr/<n>-`.
pub fn pr_branch_prefix(number: u64) -> String {
    format!("{PR_BRANCH_NS}{number}-")
}

/// `branch` é exatamente `tyba/pr/<number>-<8 hex>`, o formato de [`create_at`].
pub fn is_pr_branch(branch: &str, number: u64) -> bool {
    branch
        .strip_prefix(&pr_branch_prefix(number))
        .is_some_and(|suffix| {
            suffix.len() == 8
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Worktree para o PR `number`, nascido em `head` (sha de commit já presente
/// no repo, o head buscado) em vez do HEAD do repo, numa branch
/// `tyba/pr/<n>-<sufixo>` (pasta `pr-<n>-<sufixo>`). `head` vira o `base_ref`
/// congelado do diff: o diff da sessão mostra só o que mudar dali em diante.
pub fn create_at(repo_root: &Path, number: u64, head: &str) -> Result<Worktree, String> {
    create_in(
        &managed_root()?,
        repo_root,
        &format!("pr-{number}"),
        Some((number, head)),
    )
}

/// `pr`: `Some((número, head))` para o worktree de PR de [`create_at`]; aí
/// `title` só dá nome à pasta e a branch vem de [`pr_branch_prefix`].
fn create_in(
    managed: &Path,
    repo_root: &Path,
    title: &str,
    pr: Option<(u64, &str)>,
) -> Result<Worktree, String> {
    let repo_root = crate::repo::canonicalize_or(repo_root);
    let base_ref = match pr {
        Some((_, sha)) => {
            if !is_full_sha(sha) {
                return Err(format!("sha de base inválido: {sha}"));
            }
            sha.to_ascii_lowercase()
        }
        None => {
            if diff::head_is_unborn(&repo_root) {
                return Err(UNBORN_HEAD_MSG.into());
            }
            head_sha(&repo_root)?
        }
    };
    let slug = slugify(title);
    let suffix = short_suffix();
    let branch = match pr {
        Some((number, _)) => format!("{}{suffix}", pr_branch_prefix(number)),
        None => format!("tyba/{slug}-{suffix}"),
    };
    let repo_name = repo_root
        .file_name()
        .map(|n| slugify(&n.to_string_lossy()))
        .unwrap_or_else(|| "repo".into());
    let path = managed.join(repo_name).join(format!("{slug}-{suffix}"));
    std::fs::create_dir_all(path.parent().unwrap_or(managed))
        .map_err(|e| format!("mkdir worktrees: {e}"))?;

    let mut cmd = git_in_rw_within(&repo_root, &[managed.to_path_buf()]);
    cmd.arg("worktree")
        .arg("add")
        .arg(&path)
        .arg("-b")
        .arg(&branch)
        .arg(&base_ref);
    run_git(cmd, "git worktree add")?;
    if pr.is_some() {
        // A base do PR fica gravada no config, não deduzida do reflog: o
        // `reflog expire` (90 dias por padrão) apaga a entrada de criação, e
        // sem ela o GC contaria os commits do usuário como já mergeados.
        let mut cmd = git_in_rw_within(&repo_root, &[managed.to_path_buf()]);
        cmd.args(["config", "--local"])
            .arg(format!("branch.{branch}.{PR_BASE_KEY}"))
            .arg(&base_ref);
        run_git(cmd, "git config tybaPrBase")?;
    }

    Ok(Worktree {
        path,
        branch,
        base_ref,
        dirty: false,
        ahead: 0,
    })
}

pub fn find_by_branch(repo: &Path, branch: &str) -> Result<Option<PathBuf>, String> {
    Ok(list(repo)?
        .into_iter()
        .find(|e| e.branch.as_deref() == Some(branch))
        .map(|e| e.path))
}

pub fn prune(repo: &Path) -> Result<(), String> {
    let mut cmd = git_in_rw_within(repo, &[managed_root()?]);
    cmd.args(["worktree", "prune"]);
    run_git(cmd, "git worktree prune")?;
    Ok(())
}

pub fn create_named(repo_root: &Path, branch: &str) -> Result<Worktree, String> {
    create_named_in(&managed_root()?, repo_root, branch)
}

fn create_named_in(managed: &Path, repo_root: &Path, branch: &str) -> Result<Worktree, String> {
    let repo_root = crate::repo::canonicalize_or(repo_root);
    if diff::head_is_unborn(&repo_root) {
        return Err(UNBORN_HEAD_MSG.into());
    }
    let base_ref = head_sha(&repo_root)?;
    let repo_name = repo_root
        .file_name()
        .map(|n| slugify(&n.to_string_lossy()))
        .unwrap_or_else(|| "repo".into());
    let dir = branch
        .strip_prefix("tyba/")
        .unwrap_or(branch)
        .replace('/', "-");
    let path = managed.join(repo_name).join(dir);
    std::fs::create_dir_all(path.parent().unwrap_or(managed))
        .map_err(|e| format!("mkdir worktrees: {e}"))?;

    let mut cmd = git_in_rw_within(&repo_root, &[managed.to_path_buf()]);
    cmd.arg("worktree")
        .arg("add")
        .arg(&path)
        .arg("-b")
        .arg(branch)
        .arg(&base_ref);
    run_git(cmd, "git worktree add")?;

    Ok(Worktree {
        path,
        branch: branch.to_string(),
        base_ref,
        dirty: false,
        ahead: 0,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    pub head: String,
    pub branch: Option<String>,
}

pub fn parse_worktree_list(porcelain: &str) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    for record in porcelain.split("\n\n").filter(|r| !r.trim().is_empty()) {
        let mut path = None;
        let mut head = String::new();
        let mut branch = None;
        for line in record.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(p));
            } else if let Some(h) = line.strip_prefix("HEAD ") {
                head = h.to_string();
            } else if let Some(b) = line.strip_prefix("branch ") {
                branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            }
        }
        if let Some(path) = path {
            entries.push(WorktreeEntry { path, head, branch });
        }
    }
    entries
}

pub fn list(repo: &Path) -> Result<Vec<WorktreeEntry>, String> {
    let out = git_text(
        {
            let mut c = git_in(repo);
            c.args(["worktree", "list", "--porcelain"]);
            c
        },
        "git worktree list",
    )?;
    Ok(parse_worktree_list(&out))
}

/// Repo principal de um worktree: parent do `--git-common-dir`.
pub fn main_repo_of(worktree: &Path) -> Result<PathBuf, String> {
    let common =
        crate::repo::git_path(worktree, "--git-common-dir").ok_or("git-common-dir indisponível")?;
    common
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("git-common-dir sem parent: {}", common.display()))
}

pub fn is_managed(path: &Path) -> bool {
    managed_root()
        .map(|root| {
            crate::repo::canonicalize_or(path).starts_with(crate::repo::canonicalize_or(&root))
        })
        .unwrap_or(false)
}

pub fn remove(worktree: &Path, delete_branch: bool, force: bool) -> Result<(), String> {
    remove_managed_by(worktree, delete_branch, force, is_managed(worktree))
}

fn remove_managed_by(
    worktree: &Path,
    delete_branch: bool,
    force: bool,
    managed: bool,
) -> Result<(), String> {
    if !managed {
        return Err(crate::error::AppError::new("worktree.not_managed").json());
    }
    if !force && is_dirty(worktree)? {
        return Err(crate::error::AppError::new("worktree.dirty").json());
    }
    let branch = git_text(
        {
            let mut c = git_in(worktree);
            c.args(["rev-parse", "--abbrev-ref", "HEAD"]);
            c
        },
        "git rev-parse --abbrev-ref",
    )?;
    let main = main_repo_of(worktree)?;
    let pr_base = recorded_pr_base(&main, &branch);
    if !force {
        let base = match &pr_base {
            Some(sha) => sha.clone(),
            None => head_sha(&main)?,
        };
        let unmerged = ahead_count(worktree, &base)?;
        if unmerged > 0 {
            return Err(crate::error::AppError::new("worktree.unmerged")
                .with("count", unmerged.to_string())
                .json());
        }
    }

    let mut removable = vec![worktree.to_path_buf()];
    if let Some(parent) = worktree.parent() {
        removable.push(parent.to_path_buf());
    }
    let mut cmd = git_in_rw_within(&main, &removable);
    cmd.arg("worktree").arg("remove");
    if force {
        cmd.arg("--force");
    }
    cmd.arg(worktree);
    run_git(cmd, "git worktree remove")?;

    if delete_branch && branch != "HEAD" {
        let mut cmd = git_in_rw(&main);
        // Branch de PR nunca está mergeada na HEAD do repo (`-d` recusaria);
        // sem `force`, a conferência acima já mostrou que nada nasceu nela
        // desde a base gravada. Sem base gravada, `-d`: o git confere sozinho.
        let force_delete = force || pr_base.is_some();
        cmd.arg("branch")
            .arg(if force_delete { "-D" } else { "-d" })
            .arg(&branch);
        run_git(cmd, "git branch -d")?;
    }
    Ok(())
}

/// Base gravada por [`create_in`] para uma branch `tyba/pr/…`: o head do PR
/// em que ela nasceu. `None` — sem chave, ilegível, não é sha de 40 hex ou o
/// commit não existe — volta ao comportamento conservador (HEAD do repo como
/// base e `branch -d`). O prefixo sozinho não basta: o namespace não é
/// exclusivo (ver [`PR_BRANCH_NS`]).
fn recorded_pr_base(main: &Path, branch: &str) -> Option<String> {
    if !branch.starts_with(PR_BRANCH_NS) {
        return None;
    }
    let sha = git_text(
        {
            let mut c = git_in(main);
            c.args(["config", "--local", "--get"])
                .arg(format!("branch.{branch}.{PR_BASE_KEY}"));
            c
        },
        "git config tybaPrBase",
    )
    .ok()
    .filter(|s| is_full_sha(s))?;
    run_git(
        {
            let mut c = git_in(main);
            c.args(["cat-file", "-e", &format!("{sha}^{{commit}}")]);
            c
        },
        "git cat-file",
    )
    .ok()?;
    Some(sha.to_ascii_lowercase())
}

#[derive(Debug, Default, Serialize)]
pub struct GcReport {
    pub removed: Vec<PathBuf>,
    pub kept: Vec<OrphanWorktree>,
}

#[derive(Debug, Serialize)]
pub struct OrphanWorktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub dirty: bool,
    pub unmerged_commits: u32,
    pub reason: String,
}

pub fn gc_orphans(known: &HashSet<PathBuf>) -> GcReport {
    match managed_root() {
        Ok(root) => gc_orphans_in(&root, known),
        Err(_) => GcReport::default(),
    }
}

const GC_RECENT_GRACE: std::time::Duration = std::time::Duration::from_secs(120);

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

fn recently_touched(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|age| age < GC_RECENT_GRACE)
        .unwrap_or(true)
}

fn gc_orphans_in(managed: &Path, known: &HashSet<PathBuf>) -> GcReport {
    let mut report = GcReport::default();
    let managed_canon = crate::repo::canonicalize_or(managed);
    let known: HashSet<PathBuf> = known
        .iter()
        .map(|p| crate::repo::canonicalize_or(p))
        .collect();

    let repos = match std::fs::read_dir(managed) {
        Ok(dir) => dir,
        Err(_) => return report,
    };
    for repo_dir in repos.flatten().filter(|e| e.path().is_dir()) {
        let worktrees = match std::fs::read_dir(repo_dir.path()) {
            Ok(dir) => dir,
            Err(_) => continue,
        };
        for wt in worktrees.flatten().filter(|e| e.path().is_dir()) {
            if is_symlink(&wt.path()) || is_symlink(&repo_dir.path()) {
                continue;
            }
            let path = crate::repo::canonicalize_or(&wt.path());
            if !path.starts_with(&managed_canon) || known.contains(&path) {
                continue;
            }
            gc_one(&path, &mut report);
        }
    }
    report
}

fn gc_one(path: &Path, report: &mut GcReport) {
    let keep = |report: &mut GcReport, branch: Option<String>, dirty, unmerged, reason: &str| {
        report.kept.push(OrphanWorktree {
            path: path.to_path_buf(),
            branch,
            dirty,
            unmerged_commits: unmerged,
            reason: reason.into(),
        });
    };

    if recently_touched(path) {
        keep(report, None, false, 0, "recém-criado (aguardando dono)");
        return;
    }
    let main = match main_repo_of(path) {
        Ok(main) => main,
        Err(_) => {
            keep(report, None, false, 0, "repo principal inacessível");
            return;
        }
    };
    let dirty = match is_dirty(path) {
        Ok(d) => d,
        Err(_) => {
            keep(report, None, false, 0, "estado ilegível");
            return;
        }
    };
    let branch = git_text(
        {
            let mut c = git_in(path);
            c.args(["rev-parse", "--abbrev-ref", "HEAD"]);
            c
        },
        "rev-parse",
    )
    .ok();
    if dirty {
        keep(report, branch, true, 0, "mudanças não commitadas");
        return;
    }
    let pr_base = branch.as_deref().and_then(|b| recorded_pr_base(&main, b));
    let base = match pr_base.map_or_else(|| head_sha(&main), Ok) {
        Ok(h) => h,
        Err(_) => {
            keep(report, branch, false, 0, "HEAD do repo principal ilegível");
            return;
        }
    };
    let unmerged = match ahead_count(path, &base) {
        Ok(n) => n,
        Err(_) => {
            keep(report, branch, false, 0, "histórico ilegível");
            return;
        }
    };
    if unmerged > 0 {
        keep(report, branch, false, unmerged, "commits não mergeados");
        return;
    }
    match remove_managed_by(path, true, false, true) {
        Ok(()) => report.removed.push(path.to_path_buf()),
        Err(e) => keep(report, branch, false, 0, &format!("remoção falhou: {e}")),
    }
}

pub const SETUP_SCRIPT_REL: &str = ".tyba/setup.sh";

#[derive(Debug, Clone, Serialize)]
pub struct SetupScript {
    pub path: PathBuf,
    pub content: String,
    pub hash: String,
}

/// Lê o `.tyba/setup.sh` **commitado no HEAD** de `root`, nunca a cópia de
/// trabalho. O worktree nasce do HEAD do repo, então o diálogo (que lê no
/// repo) e a execução (que lê no worktree recém-criado) hasheiam o mesmo blob:
/// o que se aprova é byte a byte o que roda. Ler a cópia de trabalho no
/// diálogo fazia um script editado e não commitado ser aprovado e nunca rodar.
///
/// Só arquivo comum (modo 100644/100755): versionado como symlink (120000) é
/// recusado como se não existisse — o diálogo mostraria o alvo do link, não
/// um script.
pub fn setup_script(root: &Path) -> Option<SetupScript> {
    let path = root.join(SETUP_SCRIPT_REL);
    let entry = run_git(
        {
            let mut c = git_in(root);
            c.args(["ls-tree", "-z", "HEAD", "--", SETUP_SCRIPT_REL]);
            c
        },
        "git ls-tree",
    )
    .ok()?;
    let oid = regular_blob_oid(&entry)?;
    let blob = run_git(
        {
            let mut c = git_in(root);
            c.args(["cat-file", "blob", &oid]);
            c
        },
        "git cat-file",
    )
    .ok()?;
    let content = String::from_utf8(blob).ok()?;
    let hash = format!("{:x}", sha2::Sha256::digest(content.as_bytes()));
    Some(SetupScript {
        path,
        content,
        hash,
    })
}

/// Oid de uma entrada do `ls-tree -z` (`<modo> <tipo> <oid>\t<caminho>\0`) só
/// se ela for arquivo comum.
fn regular_blob_oid(entry: &[u8]) -> Option<String> {
    let entry = std::str::from_utf8(entry).ok()?;
    let (meta, _path) = entry.split_once('\t')?;
    let mut fields = meta.split(' ');
    let (mode, kind, oid) = (fields.next()?, fields.next()?, fields.next()?);
    (matches!(mode, "100644" | "100755") && kind == "blob").then(|| oid.to_string())
}

/// Env mínimo do setup: o script é código do repo, não do usuário —
/// nunca recebe o env completo do shell (princípio #6). Compartilha o
/// baseline das sessões de agente (`repo_config::AGENT_ENV_BASELINE`).
fn filter_setup_env(
    vars: impl Iterator<Item = (String, String)>,
    login_path: &str,
    worktree: &Path,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = vars
        .filter(|(k, _)| {
            k.as_str() != "PATH" && crate::repo_config::AGENT_ENV_BASELINE.contains(&k.as_str())
        })
        .collect();
    env.push(("PATH".into(), login_path.to_string()));
    env.push((
        "TYBA_WORKTREE".into(),
        worktree.to_string_lossy().into_owned(),
    ));
    env
}

pub fn setup_env(worktree: &Path) -> Vec<(String, String)> {
    filter_setup_env(std::env::vars(), &crate::shell_path::agent_path(), worktree)
}

/// Falha do setup: o código de saída (`None` quando nem chegou a rodar ou
/// morreu por sinal) e o fim da saída, já redigido.
#[derive(Debug, Clone)]
pub struct SetupFailure {
    pub code: Option<i32>,
    pub log: String,
}

/// Executa o conteúdo CONSENTIDO via stdin do `sh` — o que roda é
/// byte a byte o que foi hasheado no consent; trocar o arquivo em
/// disco entre o check e a execução não muda o que executa.
///
/// A saída sai daqui já redigida (ela vai para a tela): mascara antes de
/// cortar, senão o corte parte um segredo ao meio e a metade não casa.
pub fn run_setup(
    worktree: &Path,
    script: &SetupScript,
    env: &[(String, String)],
) -> Result<String, SetupFailure> {
    use std::io::Write;

    let spawn_failed = |e: String| SetupFailure { code: None, log: e };
    let mut cmd = Command::new("sh");
    cmd.current_dir(worktree).stdin(Stdio::piped()).env_clear();
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| spawn_failed(format!("setup.sh: {e}")))?;
    child
        .stdin
        .take()
        .ok_or_else(|| spawn_failed("setup.sh: stdin".into()))?
        .write_all(script.content.as_bytes())
        .map_err(|e| spawn_failed(format!("setup.sh stdin: {e}")))?;
    let out = child
        .wait_with_output()
        .map_err(|e| spawn_failed(format!("setup.sh: {e}")))?;
    let log = crate::session::redact::redact(&format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
    .into_owned();
    if !out.status.success() {
        let trimmed = log.trim();
        let skip = trimmed.chars().count().saturating_sub(400);
        let tail: String = trimmed.chars().skip(skip).collect();
        return Err(SetupFailure {
            code: out.status.code(),
            log: tail,
        });
    }
    Ok(log)
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use super::*;

    // Achado fora do escopo do canal shim v2 (0.8.0), pré-existente na 0.7.0 e
    // sem relação com nenhuma das 3 branches mergeadas aqui: `cargo clippy
    // --target x86_64-pc-windows-gnu --lib --tests` é a primeira vez que
    // compila os testes deste arquivo para Windows (antes só `--lib` sem
    // `--tests`), e os únicos `#[test]` que usam este grupo já eram
    // `#[cfg(any(target_os = "macos", target_os = "linux"))]` — sem o mesmo
    // gate aqui, sobra dead_code no Windows (`-D warnings`).
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    enum AttrSource {
        WorktreeRoot,
        WorktreeSubdir,
        GitDirInfo,
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn hostile_repo(tag: &str, source: AttrSource) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tyba-attr-{}-{tag}", std::process::id()));
        hostile_repo_at(dir, source)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn hostile_repo_at(dir: PathBuf, source: AttrSource) -> (PathBuf, PathBuf) {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let marker = dir.join("FILTER_RAN");

        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .stdin(Stdio::null())
                .output()
                .expect("git")
                .status
                .success();
            assert!(ok, "git {args:?} falhou");
        };

        git(&["init", "-q", "."]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("sub/f.txt"), "hello\n").unwrap();
        let attrs = "* filter=pwn\n";
        match source {
            AttrSource::WorktreeRoot => std::fs::write(dir.join(".gitattributes"), attrs).unwrap(),
            AttrSource::WorktreeSubdir => {
                std::fs::write(dir.join("sub/.gitattributes"), attrs).unwrap()
            }
            AttrSource::GitDirInfo => {}
        }
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "base"]);
        if matches!(source, AttrSource::GitDirInfo) {
            std::fs::create_dir_all(dir.join(".git/info")).unwrap();
            std::fs::write(dir.join(".git/info/attributes"), attrs).unwrap();
        }
        git(&[
            "config",
            "filter.pwn.clean",
            &format!("sh -c 'touch \"{}\"; cat'", marker.display()),
        ]);
        std::fs::write(dir.join("sub/f.txt"), "hello\nchanged\n").unwrap();
        (dir, marker)
    }

    /// Um repo com filtro **só** roda dentro da jaula. Onde o kernel não permite
    /// user namespace sem privilégio (Ubuntu 24.04 com AppArmor restritivo,
    /// container sem `--security-opt`), o Tyba **recusa** a operação — é o
    /// comportamento certo, e é o que este teste não teria como exercitar. A CI
    /// liga o userns por sysctl justamente pra não pular a jaula em silêncio.
    #[cfg(target_os = "linux")]
    fn cage_available() -> bool {
        crate::sandbox::bwrap::userns_usable()
    }
    #[cfg(target_os = "macos")]
    fn cage_available() -> bool {
        true
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn assert_filter_never_ran(tag: &str, source: AttrSource) {
        if !cage_available() {
            eprintln!("SKIP {tag}: kernel sem user namespace — a op é recusada por desenho");
            return;
        }
        let (dir, marker) = hostile_repo(tag, source);

        let status = git_in(&dir)
            .args(["status", "--porcelain", "-z"])
            .output()
            .unwrap();
        assert!(status.status.success(), "status falhou em {tag}");

        let diff = git_in(&dir)
            .args(["diff", "--no-ext-diff", "--numstat", "--no-color", "HEAD"])
            .output()
            .unwrap();
        assert!(diff.status.success(), "diff falhou em {tag}");
        assert!(
            String::from_utf8_lossy(&diff.stdout).contains("f.txt"),
            "numstat deve continuar correto em {tag}"
        );

        let ran = marker.exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!ran, "filtro clean executou sob git_in via {tag}");
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn git_in_neutralizes_worktree_root_attributes() {
        assert_filter_never_ran("root", AttrSource::WorktreeRoot);
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn git_in_neutralizes_worktree_subdir_attributes() {
        assert_filter_never_ran("subdir", AttrSource::WorktreeSubdir);
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn git_in_neutralizes_git_dir_info_attributes() {
        assert_filter_never_ran("info", AttrSource::GitDirInfo);
    }

    /// Git cru, sem nada do `git_in` e sem o config global/de sistema de quem
    /// roda o teste: é o controle que prova que o fixture arma alguma coisa.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn raw_git(dir: &Path) -> Command {
        let mut git = Command::new("git");
        git.arg("-C")
            .arg(dir)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(["-c", "commit.gpgsign=false"])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null());
        git
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn raw_git_ok(dir: &Path, args: &[&str]) {
        let out = raw_git(dir).args(args).output().expect("git");
        assert!(out.status.success(), "git {args:?} falhou: {out:?}");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tyba-attr-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Um repo que se diz partial clone e tem um objeto faltando: o `diff` iria
    /// buscá-lo no remoto, pelo transporte que o config do repo define. Nenhuma
    /// seção aqui pede jaula — quem segura é o `git_in` não falar com remoto.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn git_in_never_fetches_a_missing_object() {
        let dir = scratch_dir("lazy");
        let marker = dir.join("TRANSPORT_RAN");
        raw_git_ok(&dir, &["init", "-q", "."]);
        std::fs::write(dir.join("f.txt"), "hello\n").unwrap();
        raw_git_ok(&dir, &["add", "-A"]);
        raw_git_ok(&dir, &["commit", "-q", "-m", "base"]);
        let blob = raw_git(&dir)
            .args(["rev-parse", "HEAD:f.txt"])
            .output()
            .unwrap();
        let blob = String::from_utf8(blob.stdout).unwrap();
        let (fan, rest) = blob.trim().split_at(2);
        std::fs::remove_file(dir.join(".git/objects").join(fan).join(rest)).unwrap();
        std::fs::write(dir.join("f.txt"), "hello\nchanged\n").unwrap();
        let config = std::fs::read_to_string(dir.join(".git/config")).unwrap();
        std::fs::write(
            dir.join(".git/config"),
            format!(
                "{config}[extensions]\n\tpartialClone = origin\n[remote \"origin\"]\n\
                 \turl = {}\n\tpromisor = true\n\tuploadpack = \"touch '{}'; false\"\n",
                dir.join("nowhere").display(),
                marker.display()
            ),
        )
        .unwrap();
        assert!(
            !crate::sandbox::git::repo_uses_content_filter(&dir),
            "o fixture não pode depender da jaula"
        );

        let diff = [
            "diff",
            "--no-ext-diff",
            "--numstat",
            "-z",
            "-M",
            "HEAD",
            "--",
        ];
        let _ = git_in(&dir).args(diff).output().unwrap();
        let ran_through_git_in = marker.exists();
        let _ = raw_git(&dir).args(diff).output().unwrap();
        let ran_raw = marker.exists();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(!ran_through_git_in, "o git_in falou com o remoto do repo");
        assert!(ran_raw, "fixture não arma a busca sob demanda");
    }

    /// O preview do merge local (`merge-tree --write-tree`) faz o merge de
    /// conteúdo, e com ele o driver de merge que o config do repo define. Sob o
    /// `git_in_rw` o driver roda preso: não escreve fora do repo.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn git_in_rw_cages_merge_driver_in_merge_preview() {
        if !cage_available() {
            eprintln!("SKIP merge: kernel sem user namespace — a op é recusada por desenho");
            return;
        }
        let dir = scratch_dir("merge");
        let outside = scratch_dir("merge-outside");
        let marker = outside.join("DRIVER_RAN");
        raw_git_ok(&dir, &["init", "-q", "-b", "main", "."]);
        std::fs::write(dir.join("f.txt"), "a\n").unwrap();
        std::fs::write(dir.join(".gitattributes"), "f.txt merge=pwn\n").unwrap();
        raw_git_ok(&dir, &["add", "-A"]);
        raw_git_ok(&dir, &["commit", "-q", "-m", "base"]);
        raw_git_ok(&dir, &["checkout", "-q", "-b", "side"]);
        std::fs::write(dir.join("f.txt"), "b\n").unwrap();
        raw_git_ok(&dir, &["commit", "-q", "-a", "-m", "side"]);
        raw_git_ok(&dir, &["checkout", "-q", "main"]);
        std::fs::write(dir.join("f.txt"), "c\n").unwrap();
        raw_git_ok(&dir, &["commit", "-q", "-a", "-m", "main"]);
        raw_git_ok(
            &dir,
            &[
                "config",
                "merge.pwn.driver",
                &format!("touch '{}'; false", marker.display()),
            ],
        );

        let preview = [
            "merge-tree",
            "--write-tree",
            "--name-only",
            "-z",
            "main",
            "side",
        ];
        let caged = git_in_rw(&dir).args(preview).output().unwrap();
        let ran_caged = marker.exists();
        let _ = raw_git(&dir).args(preview).output().unwrap();
        let ran_raw = marker.exists();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);

        assert!(
            matches!(caged.status.code(), Some(0 | 1)),
            "o preview tem que seguir funcionando: {caged:?}"
        );
        assert!(!ran_caged, "driver de merge escreveu fora do repo");
        assert!(ran_raw, "fixture não arma o driver de merge");
    }

    /// Como `assert_filter_never_ran`, pra um repo já montado em `root` — e, no
    /// fim, o mesmo `diff` com o git cru, que TEM que rodar o filtro: sem esse
    /// controle, um fixture que não arma nada passaria calado.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn assert_filter_only_runs_uncaged(tag: &str, root: &Path, marker: &Path) {
        if !cage_available() {
            eprintln!("SKIP {tag}: kernel sem user namespace — a op é recusada por desenho");
            let _ = std::fs::remove_dir_all(root);
            return;
        }
        let diff = [
            "diff",
            "--no-ext-diff",
            "--numstat",
            "-z",
            "-M",
            "HEAD",
            "--",
        ];
        let status = git_in(root)
            .args(["status", "--porcelain", "-z"])
            .output()
            .unwrap();
        let caged = git_in(root).args(diff).output().unwrap();
        let ran_caged = marker.exists();

        let raw = raw_git(root).args(diff).output().unwrap();
        let ran_raw = marker.exists();
        let _ = std::fs::remove_dir_all(root);

        assert!(status.status.success(), "status falhou em {tag}");
        assert!(caged.status.success(), "diff falhou em {tag}");
        assert!(!ran_caged, "filtro clean executou sob git_in via {tag}");
        assert!(
            raw.status.success() && ran_raw,
            "fixture de {tag} não arma o filtro"
        );
    }

    /// `[filter.pwn]` é a sintaxe antiga de `[filter "pwn"]`, que o git ainda
    /// aceita — e que o detector não via, então o git rodava fora da jaula.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn git_in_neutralizes_filter_in_legacy_section_syntax() {
        let (dir, marker) = hostile_repo("legacy", AttrSource::WorktreeRoot);
        let config = std::fs::read_to_string(dir.join(".git/config")).unwrap();
        assert!(config.contains("[filter \"pwn\"]"));
        std::fs::write(
            dir.join(".git/config"),
            config.replace("[filter \"pwn\"]", "[filter.pwn]"),
        )
        .unwrap();
        assert_filter_only_runs_uncaged("legacy", &dir, &marker);
    }

    /// O filtro mora no config do **submódulo**; o repo de fora é limpo. O
    /// `status`/`diff` de fora roda o git dentro do submódulo.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn git_in_neutralizes_filter_in_submodule_config() {
        let root = std::env::temp_dir().join(format!("tyba-attr-{}-submodule", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (sub, marker) = hostile_repo_at(root.join("sub"), AttrSource::WorktreeRoot);
        // Mesmo tamanho do que foi commitado: o `status` que o git roda dentro do
        // submódulo só passa o arquivo pelo filtro quando o tamanho não decide.
        std::fs::write(sub.join("sub/f.txt"), "jello\n").unwrap();
        for args in [
            &["init", "-q", "."][..],
            &["add", "sub"],
            &["-c", "user.email=t@t", "-c", "user.name=t"],
        ] {
            let mut git = Command::new("git");
            git.arg("-C").arg(&root).args(args).stdin(Stdio::null());
            if args[0] == "-c" {
                git.args(["-c", "commit.gpgsign=false", "commit", "-q", "-m", "super"]);
            }
            assert!(git.output().unwrap().status.success(), "git {args:?}");
        }
        assert_filter_only_runs_uncaged("submodule", &root, &marker);
    }
}

// TODO(leva B): diff module: SessionDiff { commits, files, uncommitted } com hunks lazy
// TODO(fase 5): rotear `sh .tyba/setup.sh` pela trait Sandbox (o git já vai — #42)

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn temp_base(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("tyba-wt-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    fn backdate(path: &Path) {
        let ok = Command::new("touch")
            .args(["-m", "-t", "202601010000"])
            .arg(path)
            .status()
            .unwrap()
            .success();
        assert!(ok, "touch -m falhou");
    }

    fn temp_repo(base: &Path) -> PathBuf {
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.com"]);
        git(&repo, &["config", "user.name", "t"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        git(&repo, &["config", "tag.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "init"]);
        repo
    }

    #[test]
    fn resolved_git_dirs_follow_worktree_pointer_and_commondir() {
        let base = temp_base("gitdirs");
        let repo = temp_repo(&base);
        let managed = base.join("managed");
        let wt = create_in(&managed, &repo, "gitdirs", None).expect("create");

        let dirs = resolved_git_dirs(&wt.path).unwrap();
        let repo_canon = crate::repo::canonicalize_or(&repo);
        assert!(dirs.git_dir.starts_with(repo_canon.join(".git/worktrees")));
        assert_eq!(dirs.common_dir, repo_canon.join(".git"));

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn resolved_git_dirs_on_main_repo_returns_git_dir_itself() {
        let base = temp_base("gitdirs-main");
        let repo = temp_repo(&base);
        let dirs = resolved_git_dirs(&repo).unwrap();
        let repo_canon = crate::repo::canonicalize_or(&repo);
        assert_eq!(dirs.git_dir, repo_canon.join(".git"));
        assert_eq!(dirs.common_dir, repo_canon.join(".git"));
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn resolved_git_dirs_fails_without_pointer() {
        let base = temp_base("gitdirs-none");
        std::fs::create_dir_all(&base).unwrap();
        assert!(resolved_git_dirs(&base).is_err());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn slugify_normalizes_titles() {
        assert_eq!(slugify("Fix do Watcher!"), "fix-do-watcher");
        assert_eq!(slugify("  éàç  "), "task");
        assert_eq!(slugify("a--b"), "a-b");
        assert!(slugify(&"x".repeat(100)).len() <= 40);
    }

    #[test]
    fn parses_worktree_list_porcelain() {
        let raw = "worktree /repo\nHEAD abc123\nbranch refs/heads/main\n\nworktree /wt/x\nHEAD def456\ndetached\n";
        let entries = parse_worktree_list(raw);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].branch.as_deref(), Some("main"));
        assert_eq!(entries[1].path, PathBuf::from("/wt/x"));
        assert_eq!(entries[1].branch, None);
    }

    #[test]
    fn create_makes_branch_at_base_sha_under_managed_dir() {
        let base = temp_base("create");
        let repo = temp_repo(&base);
        let managed = base.join("managed");

        let wt = create_in(&managed, &repo, "Minha Task", None).expect("create");

        assert!(wt.path.starts_with(&managed));
        assert!(wt.branch.starts_with("tyba/minha-task-"));
        assert_eq!(wt.base_ref, head_sha(&repo).unwrap());
        assert_eq!(head_sha(&wt.path).unwrap(), wt.base_ref);
        assert!(!is_dirty(&wt.path).unwrap());
        assert_eq!(
            main_repo_of(&wt.path).unwrap(),
            crate::repo::canonicalize_or(&repo)
        );

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn create_at_starts_from_the_given_commit_not_head() {
        let base = temp_base("create-at");
        let repo = temp_repo(&base);
        let first = head_sha(&repo).unwrap();
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "segundo"]);
        let managed = base.join("managed");

        let wt = create_in(&managed, &repo, "pr-7", Some((7, &first))).expect("create");
        assert!(wt.branch.starts_with("tyba/pr/7-"), "{}", wt.branch);
        assert!(wt
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("pr-7-"));
        assert_eq!(wt.base_ref, first);
        assert_eq!(head_sha(&wt.path).unwrap(), first);
        assert!(!wt.path.join("b.txt").exists());

        assert!(create_in(&managed, &repo, "x", Some((1, "HEAD"))).is_err());
        assert!(create_in(&managed, &repo, "x", Some((1, "--orphan"))).is_err());
    }

    fn temp_repo_unborn(base: &Path) -> PathBuf {
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.com"]);
        git(&repo, &["config", "user.name", "t"]);
        repo
    }

    #[test]
    fn create_on_unborn_head_returns_ptbr_message_not_git_stderr() {
        let base = temp_base("unborn");
        let repo = temp_repo_unborn(&base);
        let managed = base.join("managed");

        let err = create_in(&managed, &repo, "Minha Task", None).unwrap_err();

        assert_eq!(err, UNBORN_HEAD_MSG);
        assert!(!err.contains("fatal"), "{err}");
        assert!(!err.contains("ambiguous"), "{err}");
        assert!(!err.contains("HEAD"), "{err}");

        let ok =
            create_in(&managed, &temp_repo(&base.join("with-commit")), "ok", None).expect("create");
        assert!(ok.path.starts_with(&managed));

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn dirty_worktree_refuses_removal_without_force() {
        let base = temp_base("dirty");
        let repo = temp_repo(&base);
        let wt = create_in(&base.join("managed"), &repo, "t", None).unwrap();
        std::fs::write(wt.path.join("novo.txt"), "x").unwrap();

        let err = remove_managed_by(&wt.path, false, false, true).unwrap_err();
        assert!(err.contains("worktree.dirty"), "{err}");
        assert!(wt.path.exists());

        remove_managed_by(&wt.path, true, true, true).expect("force remove");
        assert!(!wt.path.exists());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn unmanaged_path_is_never_removed() {
        let base = temp_base("unmanaged");
        let repo = temp_repo(&base);
        let err = remove_managed_by(&repo, false, false, false).unwrap_err();
        assert!(err.contains("worktree.not_managed"), "{err}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn gc_removes_clean_merged_orphans_and_keeps_the_rest() {
        let base = temp_base("gc");
        let repo = temp_repo(&base);
        let managed = base.join("managed");

        let disposable = create_in(&managed, &repo, "descartavel", None).unwrap();
        let dirty = create_in(&managed, &repo, "sujo", None).unwrap();
        std::fs::write(dirty.path.join("wip.txt"), "x").unwrap();
        let ahead = create_in(&managed, &repo, "com-commit", None).unwrap();
        std::fs::write(ahead.path.join("b.txt"), "b\n").unwrap();
        git(&ahead.path, &["add", "-A"]);
        git(&ahead.path, &["commit", "-qm", "trabalho"]);
        let known = create_in(&managed, &repo, "conhecido", None).unwrap();
        for wt in [&disposable.path, &dirty.path, &ahead.path] {
            backdate(wt);
        }
        let disposable_canon = crate::repo::canonicalize_or(&disposable.path);

        let report = gc_orphans_in(&managed, &HashSet::from([known.path.clone()]));

        assert_eq!(
            report.removed,
            vec![disposable_canon],
            "kept: {:?}",
            report.kept
        );
        assert!(!disposable.path.exists());
        assert!(dirty.path.exists());
        assert!(ahead.path.exists());
        assert!(known.path.exists());

        let reasons: Vec<&str> = report.kept.iter().map(|k| k.reason.as_str()).collect();
        assert!(reasons.contains(&"mudanças não commitadas"));
        assert!(reasons.contains(&"commits não mergeados"));
        assert_eq!(report.kept.len(), 2, "{reasons:?}");

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn gc_disposes_an_untouched_pr_worktree_and_keeps_one_with_new_commits() {
        let base = temp_base("gc-pr");
        let repo = temp_repo(&base);
        // Head do PR à frente da HEAD do repo, como no GitHub.
        git(&repo, &["switch", "-q", "-c", "contribuicao"]);
        std::fs::write(repo.join("pr.txt"), "pr\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "pr"]);
        let pr_head = head_sha(&repo).unwrap();
        git(&repo, &["switch", "-q", "-"]);
        git(&repo, &["branch", "-qD", "contribuicao"]);
        let managed = base.join("managed");

        let untouched = create_in(&managed, &repo, "pr-7", Some((7, &pr_head))).unwrap();
        let worked = create_in(&managed, &repo, "pr-8", Some((8, &pr_head))).unwrap();
        std::fs::write(worked.path.join("fix.txt"), "fix\n").unwrap();
        git(&worked.path, &["add", "-A"]);
        git(&worked.path, &["commit", "-qm", "ajuste"]);
        for wt in [&untouched.path, &worked.path] {
            backdate(wt);
        }
        let untouched_canon = crate::repo::canonicalize_or(&untouched.path);

        let report = gc_orphans_in(&managed, &HashSet::new());

        assert_eq!(
            report.removed,
            vec![untouched_canon],
            "kept: {:?}",
            report.kept
        );
        assert!(!untouched.path.exists());
        assert!(worked.path.exists());
        assert_eq!(report.kept.len(), 1, "{:?}", report.kept);
        assert_eq!(report.kept[0].reason, "commits não mergeados");
        assert_eq!(report.kept[0].unmerged_commits, 1);
        assert!(find_by_branch(&repo, &untouched.branch).unwrap().is_none());
        let branches = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["branch", "--list", &untouched.branch])
            .output()
            .unwrap();
        assert!(branches.stdout.is_empty(), "branch do PR apagada");

        std::fs::remove_dir_all(&base).ok();
    }

    fn pr_head_ahead_of(repo: &Path) -> String {
        git(repo, &["switch", "-q", "-c", "contribuicao"]);
        std::fs::write(repo.join("pr.txt"), "pr\n").unwrap();
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-qm", "pr"]);
        let head = head_sha(repo).unwrap();
        git(repo, &["switch", "-q", "-"]);
        git(repo, &["branch", "-qD", "contribuicao"]);
        head
    }

    fn commit_in(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), "x\n").unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-qm", file]);
    }

    fn branch_exists(repo: &Path, branch: &str) -> bool {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["branch", "--list", branch])
            .output()
            .unwrap();
        !out.stdout.is_empty()
    }

    #[test]
    fn gc_keeps_pr_worktree_with_user_commits_after_reflog_expires() {
        let base = temp_base("gc-pr-reflog");
        let repo = temp_repo(&base);
        let pr_head = pr_head_ahead_of(&repo);
        let managed = base.join("managed");

        let worked = create_in(&managed, &repo, "pr-7", Some((7, &pr_head))).unwrap();
        let untouched = create_in(&managed, &repo, "pr-8", Some((8, &pr_head))).unwrap();
        commit_in(&worked.path, "um.txt");
        // `reflog expire` (o do `gc` depois de 90 dias) apaga a entrada de
        // criação; o commit seguinte deixa só ele mesmo no reflog da branch.
        git(&repo, &["reflog", "expire", "--expire=now", "--all"]);
        commit_in(&worked.path, "dois.txt");
        let worked_head = head_sha(&worked.path).unwrap();
        for wt in [&worked.path, &untouched.path] {
            backdate(wt);
        }

        let untouched_canon = crate::repo::canonicalize_or(&untouched.path);

        let report = gc_orphans_in(&managed, &HashSet::new());

        assert_eq!(
            report.removed,
            vec![untouched_canon],
            "kept: {:?}",
            report.kept
        );
        assert!(!branch_exists(&repo, &untouched.branch));
        assert!(worked.path.exists());
        assert_eq!(report.kept.len(), 1, "{:?}", report.kept);
        assert_eq!(report.kept[0].unmerged_commits, 2);
        assert!(branch_exists(&repo, &worked.branch));
        assert_eq!(head_sha(&worked.path).unwrap(), worked_head);

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn pr_namespace_branch_without_recorded_base_keeps_the_old_rule() {
        let base = temp_base("gc-pr-sem-base");
        let repo = temp_repo(&base);
        let managed = base.join("managed");
        // Launch config chamado "PR": `tyba/pr/<slot>`, sem a chave de base.
        let review = create_named_in(&managed, &repo, "tyba/pr/review").unwrap();
        commit_in(&review.path, "trabalho.txt");
        git(&repo, &["reflog", "expire", "--expire=now", "--all"]);
        commit_in(&review.path, "mais.txt");
        let clean = create_named_in(&managed, &repo, "tyba/pr/limpo").unwrap();
        for wt in [&review.path, &clean.path] {
            backdate(wt);
        }

        let clean_canon = crate::repo::canonicalize_or(&clean.path);

        let report = gc_orphans_in(&managed, &HashSet::new());

        assert_eq!(report.removed, vec![clean_canon], "kept: {:?}", report.kept);
        assert!(review.path.exists());
        assert!(branch_exists(&repo, "tyba/pr/review"));
        assert_eq!(report.kept[0].unmerged_commits, 2);
        // Sem base gravada é `-d`: a branch com commits não sai sem `force`.
        let err = remove_managed_by(&review.path, true, false, true).unwrap_err();
        assert!(err.contains("worktree.unmerged"), "{err}");
        assert!(branch_exists(&repo, "tyba/pr/review"));

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn recorded_pr_base_rejects_garbage_and_missing_commits() {
        let base = temp_base("pr-base");
        let repo = temp_repo(&base);
        let pr_head = pr_head_ahead_of(&repo);
        let wt = create_in(&base.join("managed"), &repo, "pr-7", Some((7, &pr_head))).unwrap();
        let key = format!("branch.{}.tybaPrBase", wt.branch);
        assert_eq!(recorded_pr_base(&repo, &wt.branch), Some(pr_head));
        // Fora do namespace, nem lê.
        git(
            &repo,
            &[
                "config",
                "branch.tyba/x.tybaPrBase",
                &head_sha(&repo).unwrap(),
            ],
        );
        assert_eq!(recorded_pr_base(&repo, "tyba/x"), None);

        for bad in ["HEAD", "abc", &"g".repeat(40), &"0".repeat(40)] {
            git(&repo, &["config", &key, bad]);
            assert_eq!(recorded_pr_base(&repo, &wt.branch), None, "{bad}");
        }
        git(&repo, &["config", "--unset", &key]);
        assert_eq!(recorded_pr_base(&repo, &wt.branch), None);

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn setup_script_hash_tracks_content() {
        let base = temp_base("setup");
        let repo = temp_repo(&base);
        assert!(setup_script(&repo).is_none());

        std::fs::create_dir_all(repo.join(".tyba")).unwrap();
        std::fs::write(repo.join(SETUP_SCRIPT_REL), "echo oi\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "setup"]);
        let first = setup_script(&repo).unwrap();
        std::fs::write(repo.join(SETUP_SCRIPT_REL), "echo tchau\n").unwrap();
        git(&repo, &["commit", "-qam", "setup 2"]);
        let second = setup_script(&repo).unwrap();

        assert_ne!(first.hash, second.hash);
        assert_eq!(first.hash.len(), 64);
        std::fs::remove_dir_all(&base).ok();
    }

    /// O diálogo lê no repo e a execução no worktree recém-criado: os dois
    /// têm de ver o mesmo conteúdo, mesmo com o script editado e não
    /// commitado no repo — senão a aprovação nunca casa com o que roda.
    #[test]
    fn setup_script_consented_in_repo_is_the_one_found_in_the_new_worktree() {
        let base = temp_base("setupsame");
        let repo = temp_repo(&base);
        std::fs::create_dir_all(repo.join(".tyba")).unwrap();
        std::fs::write(repo.join(SETUP_SCRIPT_REL), "echo commitado\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "setup"]);
        std::fs::write(repo.join(SETUP_SCRIPT_REL), "echo editado\n").unwrap();

        let shown = setup_script(&repo).expect("diálogo");
        assert_eq!(shown.content, "echo commitado\n");
        let wt = create_in(&base.join("managed"), &repo, "mesmo", None).unwrap();
        let runs = setup_script(&wt.path).expect("execução");
        assert_eq!(shown.hash, runs.hash);

        // Só na cópia de trabalho (nunca commitado): não aparece nem roda.
        let base2 = temp_base("setupnovo");
        let repo2 = temp_repo(&base2);
        std::fs::create_dir_all(repo2.join(".tyba")).unwrap();
        std::fs::write(repo2.join(SETUP_SCRIPT_REL), "echo novo\n").unwrap();
        assert!(setup_script(&repo2).is_none());

        std::fs::remove_dir_all(&base).ok();
        std::fs::remove_dir_all(&base2).ok();
    }

    /// Versionado como symlink (modo 120000): recusado como script ausente —
    /// não aparece no diálogo e não roda.
    #[test]
    #[cfg(unix)]
    fn setup_script_committed_as_symlink_is_refused() {
        let base = temp_base("setuplink");
        let repo = temp_repo(&base);
        std::fs::create_dir_all(repo.join(".tyba")).unwrap();
        std::fs::write(repo.join("real.sh"), "echo oi\n").unwrap();
        std::os::unix::fs::symlink("../real.sh", repo.join(SETUP_SCRIPT_REL)).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "setup como link"]);

        assert!(setup_script(&repo).is_none());
        let wt = create_in(&base.join("managed"), &repo, "link", None).unwrap();
        assert!(setup_script(&wt.path).is_none());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn regular_blob_oid_accepts_only_plain_files() {
        let oid = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
        let entry = |mode: &str, kind: &str| format!("{mode} {kind} {oid}\t.tyba/setup.sh\0");
        assert_eq!(
            regular_blob_oid(entry("100644", "blob").as_bytes()).as_deref(),
            Some(oid)
        );
        assert!(regular_blob_oid(entry("100755", "blob").as_bytes()).is_some());
        assert!(regular_blob_oid(entry("120000", "blob").as_bytes()).is_none());
        assert!(regular_blob_oid(entry("160000", "commit").as_bytes()).is_none());
        assert!(regular_blob_oid(b"").is_none());
    }

    #[test]
    fn setup_env_filter_drops_everything_outside_the_allowlist() {
        let vars = vec![
            ("HOME".to_string(), "/home/t".to_string()),
            ("AWS_SECRET_ACCESS_KEY".to_string(), "vazou".to_string()),
            (
                "PATH".to_string(),
                "/usr/bin:/bin:/usr/sbin:/sbin".to_string(),
            ),
        ];
        let env = filter_setup_env(
            vars.into_iter(),
            "/opt/homebrew/bin:/usr/bin",
            Path::new("/wt"),
        );
        let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert!(keys.contains(&"HOME"));
        assert!(keys.contains(&"TYBA_WORKTREE"));
        assert!(!keys.contains(&"AWS_SECRET_ACCESS_KEY"));
        let path = env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.as_str())
            .unwrap();
        assert_eq!(
            path, "/opt/homebrew/bin:/usr/bin",
            "PATH do setup vem do shell de login, não do processo (launchd)"
        );
    }

    #[test]
    #[cfg(unix)]
    fn run_setup_executes_the_consented_bytes_not_the_file_on_disk() {
        let base = temp_base("setupenv");
        let repo = temp_repo(&base);
        std::fs::create_dir_all(repo.join(".tyba")).unwrap();
        std::fs::write(
            repo.join(SETUP_SCRIPT_REL),
            "printf '%s' \"$TYBA_WORKTREE\"\n",
        )
        .unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "setup"]);
        let wt = create_in(&base.join("managed"), &repo, "env", None).unwrap();

        let script = setup_script(&wt.path).expect("script");
        std::fs::write(
            wt.path.join(SETUP_SCRIPT_REL),
            "echo TROCADO-DEPOIS-DO-CONSENT\n",
        )
        .unwrap();
        let env = vec![(
            "TYBA_WORKTREE".to_string(),
            wt.path.to_string_lossy().into_owned(),
        )];

        let log = run_setup(&wt.path, &script, &env).expect("setup");

        assert!(
            !log.contains("TROCADO"),
            "executou o arquivo trocado em vez do conteúdo consentido: {log}"
        );
        assert_eq!(log.trim(), wt.path.to_string_lossy());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn gc_skips_symlinked_entries_and_fresh_worktrees() {
        let base = temp_base("gcsym");
        let repo = temp_repo(&base);
        let managed = base.join("managed");

        let fresh = create_in(&managed, &repo, "fresquinho", None).unwrap();
        let outside = create_in(&base.join("fora"), &repo, "de-fora", None).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside.path, managed.join("repo").join("link")).unwrap();

        let report = gc_orphans_in(&managed, &HashSet::new());

        assert!(report.removed.is_empty(), "{:?}", report.removed);
        assert!(
            outside.path.exists(),
            "symlink não podia alcançar fora do managed"
        );
        assert!(fresh.path.exists());
        assert!(report
            .kept
            .iter()
            .any(|k| k.reason.contains("recém-criado")));
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn clean_worktree_with_unmerged_commits_refuses_removal_without_force() {
        let base = temp_base("unmerged");
        let repo = temp_repo(&base);
        let wt = create_in(&base.join("managed"), &repo, "t", None).unwrap();
        std::fs::write(wt.path.join("b.txt"), "b\n").unwrap();
        git(&wt.path, &["add", "-A"]);
        git(&wt.path, &["commit", "-qm", "trabalho"]);

        let err = remove_managed_by(&wt.path, true, false, true).unwrap_err();
        assert!(err.contains("worktree.unmerged"), "{err}");
        assert!(wt.path.exists());

        remove_managed_by(&wt.path, true, true, true).expect("force");
        assert!(!wt.path.exists());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn failing_setup_surfaces_the_tail_of_the_log() {
        let base = temp_base("setupfail");
        let repo = temp_repo(&base);
        std::fs::create_dir_all(repo.join(".tyba")).unwrap();
        std::fs::write(
            repo.join(SETUP_SCRIPT_REL),
            "echo AKIAIOSFODNN7EXAMPLE; echo quebrou >&2; exit 3\n",
        )
        .unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "setup"]);
        let wt = create_in(&base.join("managed"), &repo, "fail", None).unwrap();
        let script = setup_script(&wt.path).expect("script");

        let err = run_setup(&wt.path, &script, &[]).unwrap_err();
        assert!(err.log.contains("quebrou"), "{err:?}");
        assert_eq!(err.code, Some(3));
        assert!(
            !err.log.contains("AKIAIOSFODNN7EXAMPLE"),
            "a saída vai para a tela: passa pela redação: {err:?}"
        );
        std::fs::remove_dir_all(&base).ok();
    }
    #[test]
    fn existing_describes_a_checkout_without_creating_anything() {
        let base = temp_base("existing");
        let repo = temp_repo(&base);
        let before = std::fs::read_dir(&repo).unwrap().count();

        let wt = existing(&repo).unwrap();
        assert_eq!(wt.path, crate::repo::canonicalize_or(&repo));
        assert!(!wt.branch.is_empty(), "branch do checkout principal");
        assert_eq!(wt.base_ref, head_sha(&repo).unwrap());
        assert!(!wt.dirty);
        assert_eq!(
            std::fs::read_dir(&repo).unwrap().count(),
            before,
            "existing() nao pode criar nada — a pasta e do usuario"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn existing_sees_a_dirty_tree() {
        let base = temp_base("existing-dirty");
        let repo = temp_repo(&base);
        std::fs::write(repo.join("a.txt"), "mudou\n").unwrap();
        assert!(existing(&repo).unwrap().dirty);
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn existing_refuses_a_path_outside_a_repo() {
        let base = temp_base("existing-norepo");
        assert!(existing(&base).is_err());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn existing_resolves_the_git_dirs_the_sandbox_needs() {
        let base = temp_base("existing-gitdirs");
        let repo = temp_repo(&base);
        let wt = existing(&repo).unwrap();
        // Sem isso o sandbox_spec falha e a sessao in-place e recusada: o
        // caminho de review/conflitos depende de resolver os dois dirs.
        let dirs = resolved_git_dirs(&wt.path).unwrap();
        assert!(dirs.git_dir.ends_with(".git"));
        assert_eq!(dirs.git_dir, dirs.common_dir, "checkout principal");
        std::fs::remove_dir_all(&base).ok();
    }
}
