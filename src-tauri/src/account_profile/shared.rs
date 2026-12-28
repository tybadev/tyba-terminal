//! O perfil não compartilha nada com a config do dono.
//!
//! O perfil aponta `CLAUDE_CONFIG_DIR`, `CODEX_HOME` e `GH_CONFIG_DIR` para
//! pastas próprias, e elas nascem vazias: conta nova, ambiente novo. Skill,
//! agent, hook, plugin, `CLAUDE.md` e `settings.json` do dono não entram no
//! perfil, e o que se instala no perfil não volta para o dono.
//!
//! Até a 2.1 o TYBA ligava essas pastas à config do dono (link simbólico) e
//! copiava chaves do `settings.json` e do `config.yml` do `gh` a cada spawn.
//! Este módulo só desfaz isso, a cada spawn de sessão com perfil, até não
//! sobrar nada:
//! - link de [`CLAUDE_LINKED`] ou [`CODEX_LINKED`] que aponta para a base do
//!   dono (ou está quebrado) sai, e o que o perfil tinha no lugar
//!   (`<nome>.perfil-<timestamp>`, o mais recente) volta;
//! - no `settings.json` do perfil saem as chaves de topo iguais à última
//!   cópia do dono ([`OWNER_SNAPSHOT`]); o que o perfil mudou fica. O arquivo
//!   de antes fica em `settings.json.perfil-<timestamp>`, e a cópia some;
//! - o mesmo no `config.yml` do `gh`, contra [`GH_OWNER_SNAPSHOT`].
//!
//! Nunca é tocado: o login (`.claude.json`, `.credentials.json`; no Codex
//! `config.toml`, `hooks.json` e `auth.json`; no `gh`, o `hosts.yml`) e as
//! conversas (`projects/`).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::AccountProfile;

/// O que uma versão anterior ligava do `CLAUDE_CONFIG_DIR` do dono (ou
/// `~/.claude`) para o do perfil.
const CLAUDE_LINKED: &[&str] = &[
    "CLAUDE.md",
    "rules",
    "skills",
    "agents",
    "commands",
    "output-styles",
    "hooks",
    "keybindings.json",
    "statusline-command.sh",
    "plugins",
    "projects",
];

/// O mesmo do `CODEX_HOME` do dono (ou `~/.codex`).
const CODEX_LINKED: &[&str] = &["AGENTS.md", "prompts", "skills", "rules"];

const SETTINGS: &str = "settings.json";

/// A última cópia do `settings.json` do dono que uma versão anterior deixou
/// no perfil: diz quais chaves vieram dele.
const OWNER_SNAPSHOT: &str = ".tyba-owner-settings.json";

const GH_CONFIG: &str = "config.yml";

/// A última cópia do `config.yml` do `gh` do dono, idem.
const GH_OWNER_SNAPSHOT: &str = ".tyba-owner-config.yml";

/// Prepara as pastas do perfil para o spawn. Nunca falha o spawn: o que não
/// deu fica no log (sem valor de `env`).
pub fn prepare(profile: &AccountProfile, base: &dyn Fn(&str) -> Option<String>) {
    let Some(home) = base("HOME")
        .map(PathBuf::from)
        .or_else(crate::session::cwd::home)
    else {
        return;
    };
    let dir = match super::gitconfig::ensure_files(profile, &home) {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("tyba: perfil {}: pasta indisponível ({e})", profile.id);
            return;
        }
    };
    let inherited = |name: &str, fallback: &str| {
        base(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(fallback))
    };
    let mut notes = Vec::new();
    let (claude, codex, gh) = (dir.join("claude"), dir.join("codex"), dir.join("gh"));
    for sub in [&claude, &codex, &gh] {
        if let Err(e) = crate::session::create_private_dir(sub) {
            notes.push(format!("{}: {e}", sub.display()));
        }
    }
    unshare_links(
        &inherited("CLAUDE_CONFIG_DIR", ".claude"),
        &claude,
        CLAUDE_LINKED,
        &mut notes,
    );
    unshare_links(
        &inherited("CODEX_HOME", ".codex"),
        &codex,
        CODEX_LINKED,
        &mut notes,
    );
    let results = [
        unshare_settings(&claude, &mut notes),
        unshare_gh_config(&gh, &mut notes),
    ];
    for err in results.into_iter().filter_map(Result::err) {
        notes.push(err);
    }
    for note in notes {
        eprintln!("tyba: perfil {}: {note}", profile.id);
    }
}

/// A pasta do perfil tem de ser pasta de verdade, não link para outro lugar.
fn is_real_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
}

/// Desfaz os links de `names` que apontam de `profile` para a base do dono.
fn unshare_links(base: &Path, profile: &Path, names: &[&str], notes: &mut Vec<String>) {
    if !is_real_dir(profile) {
        return;
    }
    // Os links nasceram com o caminho canônico da base como alvo.
    let base = std::fs::canonicalize(base).ok();
    for name in names {
        if let Err(e) = unlink_one(base.as_deref(), profile, name, notes) {
            notes.push(format!("{name}: link antigo não desfeito ({e})"));
        }
    }
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Desfaz um link de uma versão anterior (para a base, ou quebrado) e devolve
/// o que ela tinha movido para `<nome>.perfil-<ts>` (o mais recente). Link
/// vivo para outro lugar é do usuário e fica.
fn unlink_one(
    base: Option<&Path>,
    profile: &Path,
    name: &str,
    notes: &mut Vec<String>,
) -> std::io::Result<()> {
    let entry = profile.join(name);
    if !is_symlink(&entry) {
        return Ok(());
    }
    let target = std::fs::read_link(&entry)?;
    let ours = base.is_some_and(|base| target == base.join(name));
    if !ours && entry.exists() {
        return Ok(());
    }
    match remove_link(&entry) {
        Ok(()) => {}
        // Outro spawn desfez primeiro.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    let prefix = format!("{name}.perfil-");
    let mut asides: Vec<PathBuf> = std::fs::read_dir(profile)?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .filter(|p| !is_symlink(p))
        .collect();
    asides.sort_by_key(|p| aside_stamp(p, &prefix));
    match asides.pop() {
        Some(aside) => {
            std::fs::rename(&aside, &entry)?;
            notes.push(format!(
                "{name}: link desfeito, {} devolvido",
                aside.display()
            ));
        }
        None => notes.push(format!("{name}: link desfeito")),
    }
    Ok(())
}

/// `(timestamp, sufixo)` de `<nome>.perfil-<ts>[-<n>]`, para achar o último.
fn aside_stamp(path: &Path, prefix: &str) -> (u64, u64) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let rest = name.strip_prefix(prefix).unwrap_or("");
    let mut parts = rest.splitn(2, '-');
    let ts = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let n = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (ts, n)
}

/// `<nome>.perfil-<timestamp>`, com sufixo se já existir.
pub(super) fn aside_path(profile: &Path, name: &str) -> PathBuf {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut path = profile.join(format!("{name}.perfil-{ts}"));
    let mut n = 1;
    while std::fs::symlink_metadata(&path).is_ok() {
        path = profile.join(format!("{name}.perfil-{ts}-{n}"));
        n += 1;
    }
    path
}

fn remove_link(path: &Path) -> std::io::Result<()> {
    // No Windows, link de pasta sai com `remove_dir`.
    std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
}

/// Um arquivo do perfil lido sem seguir link.
enum Own {
    Missing,
    Link,
    Text(String),
}

/// Lê sem seguir link (`O_NOFOLLOW` no unix): um link no lugar do arquivo do
/// perfil nunca é lido, nem numa corrida entre checar e abrir.
fn read_own(path: &Path) -> std::io::Result<Own> {
    use std::io::Read;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(not(unix))]
    if is_symlink(path) {
        return Ok(Own::Link);
    }
    let mut file = match opts.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Own::Missing),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(Own::Link),
        Err(e) => return Err(e),
    };
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(Own::Text(text))
}

fn parse_object(text: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

fn pretty(map: &Map<String, Value>) -> String {
    let mut body = serde_json::to_string_pretty(map).unwrap_or_else(|_| "{}".into());
    body.push('\n');
    body
}

/// O texto da cópia do dono em `dir/name`, se uma versão anterior a deixou.
/// `None`: nunca houve compartilhamento (ou já foi desfeito), nada a fazer.
fn owner_snapshot(dir: &Path, name: &str) -> Result<Option<String>, String> {
    match read_own(&dir.join(name)) {
        Ok(Own::Missing) => Ok(None),
        Ok(Own::Text(text)) => Ok(Some(text)),
        // Link no lugar da cópia não é lido; sai como a cópia sairia.
        Ok(Own::Link) => Ok(Some(String::new())),
        Err(e) => Err(format!("{name} ilegível ({})", e.kind())),
    }
}

/// Grava `body` em `dir/name`, deixando o de antes em `<name>.perfil-<ts>`.
fn rewrite_keeping_the_old(dir: &Path, name: &str, body: &str) -> Result<PathBuf, String> {
    let aside = aside_path(dir, name);
    std::fs::copy(dir.join(name), &aside)
        .map_err(|e| format!("{name}: cópia de antes não gravada ({})", e.kind()))?;
    crate::session::write_private(dir, name, body)
        .map_err(|e| format!("{name} do perfil não gravado ({})", e.kind()))?;
    Ok(aside)
}

fn drop_snapshot(dir: &Path, name: &str) -> Result<(), String> {
    match remove_link(&dir.join(name)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{name} não removido ({})", e.kind())),
    }
}

/// Tira do `settings.json` do perfil as chaves de topo que vieram do dono:
/// as que ainda são iguais à cópia ([`OWNER_SNAPSHOT`]). O que o perfil
/// mudou fica. JSON inválido ou link no lugar: o do perfil fica como está.
/// A cópia sai no fim, e sem ela isto não faz mais nada.
fn unshare_settings(profile: &Path, notes: &mut Vec<String>) -> Result<(), String> {
    if !is_real_dir(profile) {
        return Ok(());
    }
    let Some(snapshot) = owner_snapshot(profile, OWNER_SNAPSHOT)? else {
        return Ok(());
    };
    let own = read_own(&profile.join(SETTINGS))
        .map_err(|e| format!("{SETTINGS} do perfil ilegível ({})", e.kind()))?;
    if let (Some(snapshot), Own::Text(text)) = (parse_object(&snapshot), own) {
        if let Some(mut map) = parse_object(&text) {
            let before = map.len();
            map.retain(|key, value| snapshot.get(key) != Some(value));
            if map.len() != before {
                let aside = rewrite_keeping_the_old(profile, SETTINGS, &pretty(&map))?;
                notes.push(format!(
                    "{SETTINGS}: {} chave(s) que vieram do dono saíram; o de antes está em {}",
                    before - map.len(),
                    aside.display()
                ));
            }
        }
    }
    drop_snapshot(profile, OWNER_SNAPSHOT)
}

/// Um YAML partido nas chaves de topo: `(chave, bloco)`, com o bloco
/// guardado como texto (comentários de cima, a linha da chave e as linhas
/// indentadas que seguem). Sem crate de YAML no projeto, a comparação é só
/// neste nível.
type Blocks = Vec<(String, String)>;

/// A chave de uma linha `chave: ...` (ou `"chave": ...`), ou `None`.
fn yaml_key(line: &str) -> Option<String> {
    let line = line.trim_end_matches(['\n', '\r']);
    let (key, rest) = match line.chars().next()? {
        q @ ('"' | '\'') => {
            let end = line[1..].find(q)? + 1;
            (&line[1..end], &line[end + 1..])
        }
        '{' | '[' | '#' | ' ' | '\t' | '-' | '?' | '&' | '*' | '!' | '|' | '>' => return None,
        _ => {
            let at = line
                .match_indices(':')
                .map(|(i, _)| i)
                .find(|&i| matches!(line[i + 1..].chars().next(), None | Some(' ' | '\t')))?;
            (line[..at].trim_end(), &line[at..])
        }
    };
    let rest = rest.strip_prefix(':')?;
    if key.is_empty() || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    Some(key.to_string())
}

/// Parte o YAML; `None` se não for um mapa simples no topo (documento
/// múltiplo, fluxo `{...}`, chave repetida). O que sobra depois do último
/// bloco (comentários soltos) volta em separado.
fn split_yaml(text: &str) -> Option<(Blocks, String)> {
    let mut blocks: Blocks = Vec::new();
    let mut pending = String::new();
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        if bare.trim().is_empty() || bare.starts_with('#') {
            pending.push_str(line);
        } else if bare.starts_with([' ', '\t']) || bare == "-" || bare.starts_with("- ") {
            let (_, block) = blocks.last_mut()?;
            block.push_str(&pending);
            pending.clear();
            block.push_str(line);
        } else {
            let key = yaml_key(bare)?;
            if blocks.iter().any(|(k, _)| *k == key) {
                return None;
            }
            pending.push_str(line);
            blocks.push((key, std::mem::take(&mut pending)));
        }
    }
    for (_, block) in &mut blocks {
        if !block.ends_with('\n') {
            block.push('\n');
        }
    }
    Some((blocks, pending))
}

/// O `config.yml` do `gh` do perfil, como o [`unshare_settings`]: saem os
/// blocos de topo iguais à cópia do dono ([`GH_OWNER_SNAPSHOT`]). O
/// `hosts.yml` (login) nunca é lido nem escrito. YAML que não é um mapa
/// simples no topo: o do perfil fica como está.
fn unshare_gh_config(profile: &Path, notes: &mut Vec<String>) -> Result<(), String> {
    if !is_real_dir(profile) {
        return Ok(());
    }
    let Some(snapshot) = owner_snapshot(profile, GH_OWNER_SNAPSHOT)? else {
        return Ok(());
    };
    let own = read_own(&profile.join(GH_CONFIG))
        .map_err(|e| format!("{GH_CONFIG} do perfil ilegível ({})", e.kind()))?;
    if let (Some((snapshot, _)), Own::Text(text)) = (split_yaml(&snapshot), own) {
        if let Some((mut blocks, tail)) = split_yaml(&text) {
            let before = blocks.len();
            blocks.retain(|(key, block)| !snapshot.iter().any(|(k, b)| k == key && b == block));
            if blocks.len() != before {
                let mut body: String = blocks.iter().map(|(_, b)| b.as_str()).collect();
                body.push_str(&tail);
                let aside = rewrite_keeping_the_old(profile, GH_CONFIG, &body)?;
                notes.push(format!(
                    "{GH_CONFIG}: {} chave(s) que vieram do dono saíram; o de antes está em {}",
                    before - blocks.len(),
                    aside.display()
                ));
            }
        }
    }
    drop_snapshot(profile, GH_OWNER_SNAPSHOT)
}

/// Uma variável do env herdado (o mapa do shell de login). No Windows o nome
/// de variável não diferencia maiúscula (`APPDATA`, `AppData`), e o mapa sim;
/// o `std::env::var` do pane já acha as duas.
pub fn env_lookup(
    map: &std::collections::HashMap<String, String>,
    name: &str,
    windows: bool,
) -> Option<String> {
    map.get(name).cloned().or_else(|| {
        windows
            .then(|| {
                map.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.clone())
            })
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Fixture {
        _tmp: tempfile::TempDir,
        base: PathBuf,
        profile: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let base = root.join("home/.claude");
        let profile = root.join("home/.tyba/profiles/acme/claude");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&profile).unwrap();
        Fixture {
            _tmp: tmp,
            base,
            profile,
        }
    }

    fn run(f: &Fixture) -> Vec<String> {
        let mut notes = Vec::new();
        unshare_links(&f.base, &f.profile, CLAUDE_LINKED, &mut notes);
        unshare_settings(&f.profile, &mut notes).unwrap();
        notes
    }

    fn link_of(path: &Path) -> Option<PathBuf> {
        fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.file_type().is_symlink())
            .and_then(|_| fs::read_link(path).ok())
    }

    fn acme() -> AccountProfile {
        AccountProfile {
            id: "acme".into(),
            name: "Acme".into(),
            color: super::super::ProfileColor::Green,
            folders: vec![],
            git_access: super::super::GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: vec![],
        }
    }

    /// Uma home sintética com a config do dono cheia.
    fn owner_home() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let claude = home.join(".claude");
        for sub in ["skills/a", "agents", "commands", "hooks", "plugins"] {
            fs::create_dir_all(claude.join(sub)).unwrap();
        }
        fs::write(claude.join("CLAUDE.md"), "frase sintética\n").unwrap();
        fs::write(
            claude.join(SETTINGS),
            r#"{"model":"opus","hooks":{"Stop":[]},"enabledPlugins":{"a":true}}"#,
        )
        .unwrap();
        fs::create_dir_all(home.join(".codex/skills")).unwrap();
        fs::write(home.join(".codex/AGENTS.md"), "frase\n").unwrap();
        fs::create_dir_all(home.join(".config/gh")).unwrap();
        fs::write(
            home.join(".config/gh/config.yml"),
            "aliases:\n    co: pr checkout\n",
        )
        .unwrap();
        (tmp, home)
    }

    /// Perfil novo nasce vazio: nada do dono entra, em nenhuma das três pastas.
    #[test]
    fn a_new_profile_gets_nothing_from_the_owner() {
        let (_tmp, home) = owner_home();
        let profile = acme();
        let home_s = home.to_string_lossy().into_owned();
        let base = |k: &str| (k == "HOME").then(|| home_s.clone());
        prepare(&profile, &base);
        prepare(&profile, &base);
        let dir = profile.dir(&home);
        for sub in ["claude", "codex", "gh"] {
            assert!(dir.join(sub).is_dir(), "{sub}");
            assert_eq!(fs::read_dir(dir.join(sub)).unwrap().count(), 0, "{sub}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn undoes_each_old_link_and_gives_back_what_the_profile_had() {
        let f = fixture();
        for dir in ["skills/dono", "plugins", "hooks", "projects/-dono"] {
            fs::create_dir_all(f.base.join(dir)).unwrap();
        }
        fs::write(f.base.join("CLAUDE.md"), "do dono\n").unwrap();
        for name in ["skills", "plugins", "hooks", "projects", "CLAUDE.md"] {
            std::os::unix::fs::symlink(f.base.join(name), f.profile.join(name)).unwrap();
        }
        // O que o perfil tinha e a versão anterior moveu de lado: pasta (duas
        // vezes; volta a mais recente) e arquivo.
        fs::create_dir_all(f.profile.join("skills.perfil-100/velha")).unwrap();
        fs::create_dir_all(f.profile.join("skills.perfil-200/do-perfil")).unwrap();
        fs::write(f.profile.join("CLAUDE.md.perfil-100"), "do perfil\n").unwrap();
        // Login e conversa do perfil.
        fs::write(f.profile.join(".claude.json"), "{\"login\":1}").unwrap();
        fs::write(f.profile.join(".credentials.json"), "{\"fake\":1}").unwrap();

        let notes = run(&f);
        for name in ["skills", "plugins", "hooks", "projects", "CLAUDE.md"] {
            assert!(link_of(&f.profile.join(name)).is_none(), "{name}");
        }
        assert!(f.profile.join("skills/do-perfil").is_dir());
        assert!(f.profile.join("skills.perfil-100/velha").is_dir());
        assert_eq!(
            fs::read_to_string(f.profile.join("CLAUDE.md")).unwrap(),
            "do perfil\n"
        );
        // Sem nada movido de lado, o nome só deixa de existir.
        assert!(fs::symlink_metadata(f.profile.join("plugins")).is_err());
        // A config do dono fica inteira.
        assert!(f.base.join("skills/dono").is_dir());
        assert!(f.base.join("projects/-dono").is_dir());
        assert_eq!(
            fs::read_to_string(f.base.join("CLAUDE.md")).unwrap(),
            "do dono\n"
        );
        assert_eq!(
            fs::read_to_string(f.profile.join(".claude.json")).unwrap(),
            "{\"login\":1}"
        );
        assert_eq!(
            fs::read_to_string(f.profile.join(".credentials.json")).unwrap(),
            "{\"fake\":1}"
        );
        assert!(
            notes.iter().any(|n| n.starts_with("skills: link desfeito")),
            "{notes:?}"
        );
        // Idempotente.
        assert!(run(&f).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn keeps_what_is_not_an_old_link() {
        let f = fixture();
        let other = f.base.parent().unwrap().join("dotfiles/skills");
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(f.base.join("agents")).unwrap();
        // Pasta de verdade do perfil, link vivo do usuário para outro lugar e
        // link quebrado de uma versão anterior.
        fs::create_dir_all(f.profile.join("agents/meu")).unwrap();
        std::os::unix::fs::symlink(&other, f.profile.join("skills")).unwrap();
        std::os::unix::fs::symlink(f.base.join("sumiu"), f.profile.join("rules")).unwrap();
        let notes = run(&f);
        assert!(f.profile.join("agents/meu").is_dir());
        assert_eq!(link_of(&f.profile.join("skills")), Some(other));
        assert!(fs::symlink_metadata(f.profile.join("rules")).is_err());
        assert_eq!(notes, vec!["rules: link desfeito".to_string()]);
    }

    /// A pasta do perfil trocada por link para outro lugar: nada é mexido lá.
    #[cfg(unix)]
    #[test]
    fn a_linked_profile_dir_is_left_alone() {
        let f = fixture();
        let elsewhere = f.base.parent().unwrap().join("fora");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join(OWNER_SNAPSHOT), "{\"model\":\"x\"}").unwrap();
        fs::write(elsewhere.join(SETTINGS), "{\"model\":\"x\"}").unwrap();
        fs::remove_dir(&f.profile).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &f.profile).unwrap();
        assert!(run(&f).is_empty());
        assert!(elsewhere.join(OWNER_SNAPSHOT).exists());
        assert_eq!(
            fs::read_to_string(elsewhere.join(SETTINGS)).unwrap(),
            "{\"model\":\"x\"}"
        );
    }

    fn settings_of(f: &Fixture) -> Value {
        serde_json::from_str(&fs::read_to_string(f.profile.join(SETTINGS)).unwrap()).unwrap()
    }

    #[test]
    fn settings_lose_what_came_from_the_owner_and_keep_the_profile_changes() {
        let f = fixture();
        // Estado da versão anterior: a cópia do dono e o `settings.json` já
        // com as chaves dele; o perfil trocou o `model` e pôs o `theme`.
        fs::write(
            f.profile.join(OWNER_SNAPSHOT),
            r#"{"model":"opus","hooks":{"Stop":[{"command":"~/.claude/hooks/x.sh"}]},"permissions":{"allow":["Bash"]},"enabledPlugins":{"a":true}}"#,
        )
        .unwrap();
        let before = r#"{"model":"sonnet","theme":"dark","hooks":{"Stop":[{"command":"~/.claude/hooks/x.sh"}]},"permissions":{"allow":["Bash"]},"enabledPlugins":{"a":true}}"#;
        fs::write(f.profile.join(SETTINGS), before).unwrap();

        let notes = run(&f);
        assert_eq!(
            settings_of(&f),
            serde_json::json!({"model": "sonnet", "theme": "dark"})
        );
        assert!(!f.profile.join(OWNER_SNAPSHOT).exists());
        // O de antes fica guardado, inteiro.
        let aside: Vec<PathBuf> = fs::read_dir(&f.profile)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("settings.json.perfil-")
            })
            .collect();
        assert_eq!(aside.len(), 1, "{aside:?}");
        assert_eq!(fs::read_to_string(&aside[0]).unwrap(), before);
        assert!(notes.iter().any(|n| n.contains("3 chave(s)")), "{notes:?}");
        // Sem a cópia, a segunda vez não mexe em nada.
        assert!(run(&f).is_empty());
        assert_eq!(
            settings_of(&f),
            serde_json::json!({"model": "sonnet", "theme": "dark"})
        );
    }

    #[test]
    fn settings_without_a_snapshot_are_never_touched() {
        let f = fixture();
        let body = r#"{"model":"opus","hooks":{}}"#;
        fs::write(f.profile.join(SETTINGS), body).unwrap();
        assert!(run(&f).is_empty());
        assert_eq!(fs::read_to_string(f.profile.join(SETTINGS)).unwrap(), body);
    }

    #[test]
    fn invalid_settings_stay_as_they_are_and_the_snapshot_leaves() {
        let f = fixture();
        fs::write(f.profile.join(OWNER_SNAPSHOT), r#"{"model":"opus"}"#).unwrap();
        fs::write(f.profile.join(SETTINGS), "{ quebrado").unwrap();
        assert!(run(&f).is_empty());
        assert_eq!(
            fs::read_to_string(f.profile.join(SETTINGS)).unwrap(),
            "{ quebrado"
        );
        assert!(!f.profile.join(OWNER_SNAPSHOT).exists());
    }

    /// Link no lugar do `settings.json` nunca é lido nem trocado.
    #[cfg(unix)]
    #[test]
    fn a_settings_link_is_never_read() {
        let f = fixture();
        fs::write(f.base.join(SETTINGS), r#"{"model":"opus"}"#).unwrap();
        fs::write(f.profile.join(OWNER_SNAPSHOT), r#"{"model":"opus"}"#).unwrap();
        std::os::unix::fs::symlink(f.base.join(SETTINGS), f.profile.join(SETTINGS)).unwrap();
        assert!(run(&f).is_empty());
        assert_eq!(
            fs::read_to_string(f.base.join(SETTINGS)).unwrap(),
            r#"{"model":"opus"}"#
        );
        assert_eq!(
            link_of(&f.profile.join(SETTINGS)),
            Some(f.base.join(SETTINGS))
        );
        assert!(!f.profile.join(OWNER_SNAPSHOT).exists());
    }

    #[test]
    fn gh_config_loses_what_came_from_the_owner() {
        let f = fixture();
        // Estado da versão anterior: aliases e editor do dono; o perfil
        // trocou o `git_protocol`. O `hosts.yml` é o login.
        fs::write(
            f.profile.join(GH_OWNER_SNAPSHOT),
            "git_protocol: https\neditor: nvim\naliases:\n    co: pr checkout\n",
        )
        .unwrap();
        fs::write(
            f.profile.join(GH_CONFIG),
            "git_protocol: ssh\neditor: nvim\naliases:\n    co: pr checkout\n# fim\n",
        )
        .unwrap();
        fs::write(f.profile.join("hosts.yml"), "github.com:\n    user: fake\n").unwrap();
        let mut notes = Vec::new();
        unshare_gh_config(&f.profile, &mut notes).unwrap();
        assert_eq!(
            fs::read_to_string(f.profile.join(GH_CONFIG)).unwrap(),
            "git_protocol: ssh\n# fim\n"
        );
        assert_eq!(
            fs::read_to_string(f.profile.join("hosts.yml")).unwrap(),
            "github.com:\n    user: fake\n"
        );
        assert!(!f.profile.join(GH_OWNER_SNAPSHOT).exists());
        assert!(notes.iter().any(|n| n.contains("2 chave(s)")), "{notes:?}");
        // Sem a cópia, nada mais muda.
        let mut again = Vec::new();
        unshare_gh_config(&f.profile, &mut again).unwrap();
        assert!(again.is_empty());
    }

    #[test]
    fn gh_odd_yaml_stays_as_it_is() {
        let f = fixture();
        fs::write(f.profile.join(GH_OWNER_SNAPSHOT), "editor: nvim\n").unwrap();
        fs::write(f.profile.join(GH_CONFIG), "{editor: nvim}\n").unwrap();
        let mut notes = Vec::new();
        unshare_gh_config(&f.profile, &mut notes).unwrap();
        assert!(notes.is_empty());
        assert_eq!(
            fs::read_to_string(f.profile.join(GH_CONFIG)).unwrap(),
            "{editor: nvim}\n"
        );
        assert!(!f.profile.join(GH_OWNER_SNAPSHOT).exists());
    }

    /// O `prepare` real num perfil que a versão anterior deixou ligado: os
    /// links das três pastas saem e o dono não perde nada.
    #[cfg(unix)]
    #[test]
    fn prepare_unshares_a_profile_from_an_older_version() {
        let (_tmp, home) = owner_home();
        let profile = acme();
        let dir = profile.dir(&home);
        fs::create_dir_all(dir.join("claude")).unwrap();
        fs::create_dir_all(dir.join("codex")).unwrap();
        std::os::unix::fs::symlink(home.join(".claude/skills"), dir.join("claude/skills")).unwrap();
        std::os::unix::fs::symlink(home.join(".codex/skills"), dir.join("codex/skills")).unwrap();
        fs::write(
            dir.join("claude").join(OWNER_SNAPSHOT),
            r#"{"model":"opus"}"#,
        )
        .unwrap();
        fs::write(dir.join("claude").join(SETTINGS), r#"{"model":"opus"}"#).unwrap();
        let home_s = home.to_string_lossy().into_owned();
        prepare(&profile, &|k| (k == "HOME").then(|| home_s.clone()));
        assert!(fs::symlink_metadata(dir.join("claude/skills")).is_err());
        assert!(fs::symlink_metadata(dir.join("codex/skills")).is_err());
        assert_eq!(
            fs::read_to_string(dir.join("claude").join(SETTINGS)).unwrap(),
            "{}\n"
        );
        assert!(home.join(".claude/skills/a").is_dir());
        assert!(home.join(".codex/skills").is_dir());
    }

    /// O `prepare` real, numa home sintética. A primeira vez num processo
    /// resolve o PATH do shell de login (medido: ~600 ms), por isso o gancho
    /// aquece fora do pedido ([`super::follow::ProfileFollow::warm`]);
    /// aquecido, cabe com folga nos 50 ms do cliente. Imprime o medido.
    #[test]
    fn prepare_fits_the_hook_budget() {
        let (_tmp, home) = owner_home();
        let profile = acme();
        let home_s = home.to_string_lossy().into_owned();
        let base = |k: &str| (k == "HOME").then(|| home_s.clone());
        let at = std::time::Instant::now();
        prepare(&profile, &base);
        let cold = at.elapsed();
        // Outro perfil, com o processo já aquecido: a primeira resposta dele.
        let other = AccountProfile {
            id: "beta".into(),
            ..profile.clone()
        };
        let at = std::time::Instant::now();
        prepare(&other, &base);
        let first = at.elapsed();
        let mut again = Vec::new();
        for _ in 0..20 {
            let at = std::time::Instant::now();
            prepare(&profile, &base);
            again.push(at.elapsed());
        }
        again.sort();
        let warm = again[again.len() / 2];
        eprintln!(
            "shared::prepare processo frio {cold:?}, primeira de um perfil {first:?}, seguintes p50 {warm:?}"
        );
        // Folga larga para a suíte paralela; o número real vai no relatório.
        // A primeira de cada perfil (medido: ~20 ms, a pasta nasce) e a do
        // processo frio ficam fora do pedido, no `warm`; o pedido aquecido
        // é o que conta.
        assert!(warm < std::time::Duration::from_millis(25), "{warm:?}");
    }

    #[test]
    fn env_lookup_ignores_case_only_on_windows() {
        let mut map = std::collections::HashMap::new();
        map.insert("APPDATA".to_string(), "/fake/Roaming".to_string());
        assert_eq!(
            env_lookup(&map, "AppData", true).as_deref(),
            Some("/fake/Roaming")
        );
        // Fora do Windows, nome é exato.
        assert_eq!(env_lookup(&map, "AppData", false), None);
    }
}
