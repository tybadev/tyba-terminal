//! Onde e com quê um subagente roda: o modelo e a pasta (do JSONL dele) e,
//! pelo git dessa pasta, se é worktree, a branch e quantos arquivos mudaram.
//! A linha de contexto no topo do detalhe (quadro S1 da 2.1).
//!
//! A branch vem do git da pasta, não do `gitBranch` do JSONL: aquele campo é a
//! branch do claude principal. Cada chamada ao git tem prazo; falha ou prazo
//! estourado viram `None` e a tela só esconde o chip.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::completion::generator::run_with_timeout;

const TAIL_BYTES: u64 = 256 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SubagentContext {
    /// Forma curta do modelo (`opus 5.5`).
    pub model: Option<String>,
    /// Pasta em que o subagente roda (caminho inteiro, para o tooltip).
    pub cwd: Option<String>,
    /// Nome curto da pasta: a raiz do worktree, ou a própria pasta.
    pub folder: Option<String>,
    pub is_worktree: bool,
    /// Branch da pasta; destacada, o sha curto.
    pub branch: Option<String>,
    /// Arquivos com mudança não commitada na pasta (`git status`). `None`
    /// quando a pasta é o repositório do claude principal: ali a conta seria
    /// a de todo mundo, não a do subagente.
    pub changed_files: Option<u32>,
}

/// `claude-opus-5-5` → `opus 5.5`; `claude-3-5-sonnet-20241022` →
/// `sonnet 3.5`. Modelo de fora da família Claude volta como veio.
pub fn short_model(id: &str) -> Option<String> {
    let id = id.trim();
    if id.is_empty() || id.starts_with('<') {
        return None;
    }
    let Some(rest) = id.strip_prefix("claude-") else {
        return Some(id.to_string());
    };
    let mut family = None;
    let mut version = Vec::new();
    for part in rest.split('-') {
        let is_num = !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
        if is_num && part.len() < 8 {
            version.push(part);
        } else if !is_num && family.is_none() {
            family = Some(part);
        }
    }
    let family = family?;
    Some(if version.is_empty() {
        family.to_string()
    } else {
        format!("{family} {}", version.join("."))
    })
}

/// O último modelo (de `assistant`, sem o `<synthetic>`) e o último `cwd`
/// vistos nas linhas. Linha que não é JSON é ignorada.
fn scan_lines(text: &str) -> (Option<String>, Option<String>) {
    let mut model = None;
    let mut cwd = None;
    for line in text.lines().rev() {
        if model.is_some() && cwd.is_some() {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if cwd.is_none() {
            cwd = v
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if model.is_none() && v.get("type").and_then(Value::as_str) == Some("assistant") {
            model = v
                .get("message")
                .and_then(|m| m.get("model"))
                .and_then(Value::as_str)
                .and_then(short_model);
        }
    }
    (model, cwd)
}

/// Modelo e pasta do JSONL do subagente. Lê a cauda; se ela não bastar (uma
/// linha gigante de resultado), lê o arquivo inteiro uma vez.
pub fn transcript_context(path: &Path) -> (Option<String>, Option<String>) {
    let Ok(mut file) = File::open(path) else {
        return (None, None);
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TAIL_BYTES);
    let mut buf = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_to_end(&mut buf).is_err() {
        return (None, None);
    }
    let found = scan_lines(&String::from_utf8_lossy(&buf));
    if start == 0 || (found.0.is_some() && found.1.is_some()) {
        return found;
    }
    let mut all = Vec::new();
    if file.seek(SeekFrom::Start(0)).is_err() || file.read_to_end(&mut all).is_err() {
        return found;
    }
    let full = scan_lines(&String::from_utf8_lossy(&all));
    (full.0.or(found.0), full.1.or(found.1))
}

fn git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = crate::worktree::git_in(dir);
    cmd.args(["-c", "color.ui=false"]).args(args);
    run_with_timeout(cmd, GIT_TIMEOUT)
}

fn git_line(dir: &Path, args: &[&str]) -> Option<String> {
    let out = git(dir, args)?;
    let line = String::from_utf8_lossy(&out).trim().to_string();
    (!line.is_empty()).then_some(line)
}

/// Pasta, worktree, branch e arquivos mudados, pelo git de `cwd`.
/// `parent_root` é a raiz do repositório do claude principal, quando se sabe.
pub fn git_context(cwd: &Path, parent_root: Option<&Path>) -> SubagentContext {
    let mut ctx = SubagentContext {
        cwd: Some(cwd.to_string_lossy().into_owned()),
        folder: cwd.file_name().map(|n| n.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let Some(dirs) = git_line(
        cwd,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
        ],
    ) else {
        return ctx;
    };
    let dirs: Vec<PathBuf> = dirs
        .lines()
        .map(|l| crate::repo::canonicalize_or(Path::new(l.trim())))
        .collect();
    let [top, git_dir, common] = dirs.as_slice() else {
        return ctx;
    };
    ctx.is_worktree = git_dir != common;
    if ctx.is_worktree {
        ctx.folder = top.file_name().map(|n| n.to_string_lossy().into_owned());
    }
    ctx.branch = git_line(cwd, &["symbolic-ref", "--short", "-q", "HEAD"])
        .or_else(|| git_line(cwd, &["rev-parse", "--short", "HEAD"]));
    let same_as_parent = parent_root.is_some_and(|p| crate::repo::canonicalize_or(p) == *top);
    if !same_as_parent {
        ctx.changed_files = git(cwd, &["status", "--porcelain", "-z"])
            .map(|out| crate::repo::count_status_entries(&out));
    }
    ctx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use tempfile::TempDir;

    #[test]
    fn short_model_names() {
        assert_eq!(short_model("claude-opus-5-5").as_deref(), Some("opus 5.5"));
        assert_eq!(
            short_model("claude-haiku-5-5-20260101").as_deref(),
            Some("haiku 5.5")
        );
        assert_eq!(
            short_model("claude-3-5-sonnet-20241022").as_deref(),
            Some("sonnet 3.5")
        );
        assert_eq!(short_model("<synthetic>"), None);
        assert_eq!(short_model("gpt-5.5").as_deref(), Some("gpt-5.5"));
    }

    #[test]
    fn last_model_and_cwd_win_and_synthetic_is_skipped() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("agent-x.jsonl");
        let lines = [
            r#"{"type":"user","cwd":"/tmp/repo","message":{"content":"tarefa"}}"#,
            r#"{"type":"assistant","cwd":"/tmp/repo","message":{"model":"claude-haiku-5-5","content":[]}}"#,
            r#"{"type":"assistant","cwd":"/tmp/repo/.claude/worktrees/agent-a1","message":{"model":"claude-opus-5-5","content":[]}}"#,
            r#"{"type":"assistant","message":{"model":"<synthetic>","content":[]}}"#,
            "{corrompido",
        ];
        fs::write(&path, lines.join("\n")).unwrap();
        let (model, cwd) = transcript_context(&path);
        assert_eq!(model.as_deref(), Some("opus 5.5"));
        assert_eq!(cwd.as_deref(), Some("/tmp/repo/.claude/worktrees/agent-a1"));
        assert_eq!(
            transcript_context(&dir.path().join("nada.jsonl")),
            (None, None)
        );
    }

    fn sh_git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn worktree_branch_and_changed_files_come_from_the_folder() {
        let base = TempDir::new().unwrap();
        let repo = base.path().join("repo");
        fs::create_dir(&repo).unwrap();
        sh_git(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("a.txt"), "um\n").unwrap();
        sh_git(&repo, &["add", "."]);
        sh_git(&repo, &["commit", "-q", "-m", "c"]);
        let wt = base.path().join("agent-a1");
        sh_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "fix/sub",
                wt.to_str().unwrap(),
            ],
        );
        fs::write(wt.join("a.txt"), "dois\n").unwrap();
        fs::write(wt.join("novo.txt"), "oi\n").unwrap();
        fs::create_dir(wt.join("src")).unwrap();

        let ctx = git_context(&wt.join("src"), Some(&repo));
        assert!(ctx.is_worktree);
        assert_eq!(ctx.folder.as_deref(), Some("agent-a1"));
        assert_eq!(ctx.branch.as_deref(), Some("fix/sub"));
        assert_eq!(ctx.changed_files, Some(2));

        // A pasta do claude principal: não é worktree e não conta arquivos.
        let main = git_context(&repo, Some(&repo));
        assert!(!main.is_worktree);
        assert_eq!(main.branch.as_deref(), Some("main"));
        assert_eq!(main.folder.as_deref(), Some("repo"));
        assert_eq!(main.changed_files, None);

        // Destacada: o sha curto.
        sh_git(&wt, &["checkout", "-q", "--detach"]);
        let detached = git_context(&wt, Some(&repo));
        let sha = detached.branch.unwrap();
        assert!(
            sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit()),
            "{sha}"
        );
    }

    #[test]
    fn folder_outside_git_has_no_branch() {
        let dir = TempDir::new().unwrap();
        let ctx = git_context(dir.path(), None);
        assert!(!ctx.is_worktree);
        assert_eq!(ctx.branch, None);
        assert_eq!(ctx.changed_files, None);
        assert!(ctx.folder.is_some());
    }
}
