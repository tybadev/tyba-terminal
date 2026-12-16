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

/// Quantos caminhos de ferramenta, do mais recente para trás, se conferem
/// no git atrás da pasta em que o subagente trabalha.
const MAX_WORK_PATHS: usize = 8;

/// O que sai da cauda do JSONL: o último modelo, o último `cwd` e os
/// caminhos absolutos que as ferramentas tocaram, do mais recente para trás.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TranscriptContext {
    pub model: Option<String>,
    pub cwd: Option<String>,
    pub work_paths: Vec<PathBuf>,
}

/// `cd /abs/path && …`, `cd "/a b" ; …`, `cd '/x'`: o caminho absoluto do
/// `cd` no começo do comando. Só lê o texto; nada do comando roda.
fn cd_target(command: &str) -> Option<PathBuf> {
    let rest = command.trim_start().strip_prefix("cd")?;
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let rest = rest.trim_start();
    let (path, after) = match rest.chars().next()? {
        q @ ('"' | '\'') => {
            let body = &rest[1..];
            let end = body.find(q)?;
            (&body[..end], &body[end + 1..])
        }
        _ => {
            let end = rest
                .find(|c: char| c.is_whitespace() || c == ';' || c == '&')
                .unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        }
    };
    let after = after.trim_start();
    let ends_ok = after.is_empty() || after.starts_with("&&") || after.starts_with(';');
    (ends_ok && path.starts_with('/')).then(|| PathBuf::from(path))
}

/// Caminhos absolutos das ferramentas de uma linha `assistant`, do último
/// bloco para o primeiro.
fn tool_paths(v: &Value) -> Vec<PathBuf> {
    let Some(blocks) = v
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    blocks
        .iter()
        .rev()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
        .filter_map(|b| {
            let input = b.get("input")?;
            let field = |k: &str| input.get(k).and_then(Value::as_str);
            let path = match b.get("name").and_then(Value::as_str)? {
                "Bash" => return cd_target(field("command")?),
                "Edit" | "Write" | "Read" => field("file_path")?,
                "NotebookEdit" => field("notebook_path").or_else(|| field("file_path"))?,
                "Grep" | "Glob" => field("path")?,
                _ => return None,
            };
            path.starts_with('/').then(|| PathBuf::from(path))
        })
        .collect()
}

/// Varre as linhas de trás para frente. Linha que não é JSON é ignorada.
fn scan_lines(text: &str) -> TranscriptContext {
    let mut ctx = TranscriptContext::default();
    for line in text.lines().rev() {
        if ctx.model.is_some() && ctx.cwd.is_some() && ctx.work_paths.len() >= MAX_WORK_PATHS {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if ctx.cwd.is_none() {
            ctx.cwd = v
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if ctx.model.is_none() {
            ctx.model = v
                .get("message")
                .and_then(|m| m.get("model"))
                .and_then(Value::as_str)
                .and_then(short_model);
        }
        if ctx.work_paths.len() < MAX_WORK_PATHS {
            ctx.work_paths.extend(tool_paths(&v));
            ctx.work_paths.truncate(MAX_WORK_PATHS);
        }
    }
    ctx
}

/// Modelo, pasta e caminhos de ferramenta do JSONL do subagente. Lê a cauda;
/// se ela não bastar (uma linha gigante de resultado), lê o arquivo inteiro
/// uma vez.
pub fn transcript_context(path: &Path) -> TranscriptContext {
    let Ok(mut file) = File::open(path) else {
        return TranscriptContext::default();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TAIL_BYTES);
    let mut buf = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_to_end(&mut buf).is_err() {
        return TranscriptContext::default();
    }
    let found = scan_lines(&String::from_utf8_lossy(&buf));
    if start == 0 || (found.model.is_some() && found.cwd.is_some()) {
        return found;
    }
    let mut all = Vec::new();
    if file.seek(SeekFrom::Start(0)).is_err() || file.read_to_end(&mut all).is_err() {
        return found;
    }
    let full = scan_lines(&String::from_utf8_lossy(&all));
    TranscriptContext {
        model: full.model.or(found.model),
        cwd: full.cwd.or(found.cwd),
        work_paths: if found.work_paths.is_empty() {
            full.work_paths
        } else {
            found.work_paths
        },
    }
}

/// Onde o subagente está trabalhando: a raiz do repo/worktree do caminho de
/// ferramenta mais recente que ainda existe e cai dentro de um repo git. O
/// `cwd` do JSONL fica na pasta em que a sessão começou (o `cd` do Bash não
/// persiste), então ele só vale quando não há sinal.
pub fn working_dir(work_paths: &[PathBuf], cwd: Option<&str>) -> Option<PathBuf> {
    work_paths
        .iter()
        .find_map(|p| {
            if !p.exists() {
                return None;
            }
            let dir = if p.is_dir() { p.as_path() } else { p.parent()? };
            git_line(
                dir,
                &["rev-parse", "--path-format=absolute", "--show-toplevel"],
            )
            .map(PathBuf::from)
        })
        .or_else(|| cwd.map(PathBuf::from))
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
        let ctx = transcript_context(&path);
        assert_eq!(ctx.model.as_deref(), Some("opus 5.5"));
        assert_eq!(
            ctx.cwd.as_deref(),
            Some("/tmp/repo/.claude/worktrees/agent-a1")
        );
        assert!(ctx.work_paths.is_empty());
        assert_eq!(
            transcript_context(&dir.path().join("nada.jsonl")),
            TranscriptContext::default()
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
    fn cd_target_reads_only_absolute_leading_cd() {
        let p = |s: &str| cd_target(s).map(|p| p.to_string_lossy().into_owned());
        assert_eq!(p("cd /a/wt && cargo test").as_deref(), Some("/a/wt"));
        assert_eq!(p("cd /a/wt; ls").as_deref(), Some("/a/wt"));
        assert_eq!(p("cd /a/wt ; ls").as_deref(), Some("/a/wt"));
        assert_eq!(p("cd /a/wt").as_deref(), Some("/a/wt"));
        assert_eq!(p(r#"cd "/a/b c" && ls"#).as_deref(), Some("/a/b c"));
        assert_eq!(p("cd '/a/b c'; ls").as_deref(), Some("/a/b c"));
        assert_eq!(p("cd ../wt && ls"), None);
        assert_eq!(p("cd wt"), None);
        assert_eq!(p("cd /a/wt | cat"), None);
        assert_eq!(p("echo cd /a/wt"), None);
        assert_eq!(p("cdx /a/wt"), None);
    }

    fn tool_line(name: &str, input: Value) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {
                "model": "claude-opus-5-5",
                "content": [{"type": "tool_use", "id": "t", "name": name, "input": input}]
            }
        })
        .to_string()
    }

    #[test]
    fn tool_paths_newest_first_and_relative_skipped() {
        let lines = [
            tool_line("Read", serde_json::json!({"file_path": "/r/one.rs"})),
            tool_line(
                "Bash",
                serde_json::json!({"command": "cd \"/r/b c\" && ls"}),
            ),
            tool_line("Grep", serde_json::json!({"pattern": "x", "path": "/r/g"})),
            tool_line("Glob", serde_json::json!({"pattern": "*", "path": "rel"})),
            tool_line("Bash", serde_json::json!({"command": "ls -la"})),
            tool_line("Edit", serde_json::json!({"file_path": "/r/two.rs"})),
            tool_line(
                "NotebookEdit",
                serde_json::json!({"notebook_path": "/r/n.ipynb"}),
            ),
        ];
        let ctx = scan_lines(&lines.join("\n"));
        let got: Vec<_> = ctx
            .work_paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            got,
            ["/r/n.ipynb", "/r/two.rs", "/r/g", "/r/b c", "/r/one.rs"]
        );
        assert_eq!(ctx.cwd, None);
    }

    /// Repo `repo` em `main` e worktree `wt_name` em `fix/sub`.
    fn repo_with_worktree(base: &Path, wt_name: &str) -> (PathBuf, PathBuf) {
        let repo = base.join("repo");
        fs::create_dir(&repo).unwrap();
        sh_git(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("a.txt"), "um\n").unwrap();
        sh_git(&repo, &["add", "."]);
        sh_git(&repo, &["commit", "-q", "-m", "c"]);
        let wt = base.join(wt_name);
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
        fs::create_dir(wt.join("src")).unwrap();
        fs::write(wt.join("src/lib.rs"), "x\n").unwrap();
        (
            crate::repo::canonicalize_or(&repo),
            crate::repo::canonicalize_or(&wt),
        )
    }

    fn write_jsonl(dir: &Path, cwd: &Path, tools: &[(&str, Value)]) -> PathBuf {
        let mut lines = vec![serde_json::json!({
            "type": "user",
            "cwd": cwd,
            "message": {"content": "tarefa"}
        })
        .to_string()];
        lines.extend(tools.iter().map(|(n, i)| tool_line(n, i.clone())));
        let path = dir.join("agent-x.jsonl");
        fs::write(&path, lines.join("\n")).unwrap();
        path
    }

    fn resolve(path: &Path) -> Option<PathBuf> {
        let found = transcript_context(path);
        working_dir(&found.work_paths, found.cwd.as_deref())
    }

    #[test]
    fn cd_into_worktree_moves_folder_and_branch() {
        let base = TempDir::new().unwrap();
        let (repo, wt) = repo_with_worktree(base.path(), "wt dir");
        // Sem aspas o caminho não pode ter espaço: um worktree sem espaço.
        let plain = base.path().join("wt-plain");
        sh_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "fix/plain",
                plain.to_str().unwrap(),
            ],
        );
        let plain = crate::repo::canonicalize_or(&plain);
        let jsonl = write_jsonl(
            base.path(),
            &repo,
            &[(
                "Bash",
                serde_json::json!({"command": format!("cd {} && git status", plain.display())}),
            )],
        );
        let dir = resolve(&jsonl).unwrap();
        assert_eq!(crate::repo::canonicalize_or(&dir), plain);
        assert_eq!(
            git_context(&dir, Some(&repo)).branch.as_deref(),
            Some("fix/plain")
        );

        for cmd in [
            format!("cd \"{}\" && git status", wt.join("src").display()),
            format!("cd \"{}\"; cargo test", wt.display()),
            format!("cd '{}'", wt.display()),
        ] {
            let jsonl = write_jsonl(
                base.path(),
                &repo,
                &[("Bash", serde_json::json!({ "command": cmd }))],
            );
            let dir = resolve(&jsonl).unwrap();
            assert_eq!(crate::repo::canonicalize_or(&dir), wt, "{cmd}");
            let ctx = git_context(&dir, Some(&repo));
            assert!(ctx.is_worktree, "{cmd}");
            assert_eq!(ctx.folder.as_deref(), Some("wt dir"));
            assert_eq!(ctx.branch.as_deref(), Some("fix/sub"));
        }
    }

    #[test]
    fn edit_inside_other_worktree_wins() {
        let base = TempDir::new().unwrap();
        let (repo, wt) = repo_with_worktree(base.path(), "wt dir");
        let jsonl = write_jsonl(
            base.path(),
            &repo,
            &[(
                "Edit",
                serde_json::json!({"file_path": wt.join("src/lib.rs")}),
            )],
        );
        let dir = resolve(&jsonl).unwrap();
        assert_eq!(crate::repo::canonicalize_or(&dir), wt);
    }

    #[test]
    fn newest_signal_wins() {
        let base = TempDir::new().unwrap();
        let (repo, wt) = repo_with_worktree(base.path(), "wt dir");
        let jsonl = write_jsonl(
            base.path(),
            &repo,
            &[
                (
                    "Edit",
                    serde_json::json!({"file_path": wt.join("src/lib.rs")}),
                ),
                ("Read", serde_json::json!({"file_path": repo.join("a.txt")})),
            ],
        );
        let dir = resolve(&jsonl).unwrap();
        assert_eq!(crate::repo::canonicalize_or(&dir), repo);
        let ctx = git_context(&dir, Some(&repo));
        assert_eq!(ctx.branch.as_deref(), Some("main"));
    }

    #[test]
    fn missing_path_and_loose_file_fall_back_to_cwd() {
        let base = TempDir::new().unwrap();
        let (repo, _wt) = repo_with_worktree(base.path(), "wt dir");
        let loose = TempDir::new().unwrap();
        let loose_file = loose.path().join("x");
        fs::write(&loose_file, "solto\n").unwrap();
        let jsonl = write_jsonl(
            base.path(),
            &repo,
            &[
                (
                    "Bash",
                    serde_json::json!({"command": format!("cd {} && ls", base.path().join("apagado").display())}),
                ),
                ("Read", serde_json::json!({"file_path": loose_file})),
            ],
        );
        assert_eq!(resolve(&jsonl), Some(repo.clone()));
        let none = write_jsonl(base.path(), &repo, &[]);
        assert_eq!(resolve(&none), Some(repo));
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
