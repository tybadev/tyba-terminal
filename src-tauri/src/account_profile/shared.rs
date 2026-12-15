//! O que o perfil compartilha com a config do dono.
//!
//! O perfil aponta `CLAUDE_CONFIG_DIR` e `CODEX_HOME` para pastas próprias, e
//! elas começam vazias: sem isto o Claude do perfil perde o `CLAUDE.md`, as
//! rules, skills, agents, hooks e plugins do dono. O perfil separa a
//! **conta**, não as instruções e ferramentas da pessoa.
//!
//! A cada spawn de sessão com perfil:
//! - os itens de [`CLAUDE_LINKS`] e [`CODEX_LINKS`] que existem na base do
//!   dono viram link simbólico na pasta do perfil, com alvo no caminho
//!   canônico da base. Item de mesmo nome que não é link é movido para
//!   `<nome>.perfil-<timestamp>`, nunca apagado;
//! - o `settings.json` do Claude (nunca link) recebe as chaves de topo do
//!   dono, menos as de conta ([`ACCOUNT_KEYS`], `env` incluso), por merge de
//!   três vias contra a última cópia do dono ([`OWNER_SNAPSHOT`]): o que o
//!   perfil mudou fica, o que o dono mudou chega.
//!
//! Fica só no perfil: o login (`.claude.json`, `.credentials.json`; no Codex
//! `config.toml`, `hooks.json` e `auth.json`) e as conversas (`projects/`).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::AccountProfile;

/// Do `CLAUDE_CONFIG_DIR` do dono (ou `~/.claude`) para o do perfil.
/// `projects/` não entra: conversa é da conta, e o `--resume` do TYBA lê a do
/// perfil ([`super::claude_dir`]).
pub const CLAUDE_LINKS: &[&str] = &[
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
];

/// Ligados por uma versão anterior e que voltam a ser do perfil.
const UNLINKED: &[&str] = &["projects"];

/// Do `CODEX_HOME` do dono (ou `~/.codex`) para o do perfil.
pub const CODEX_LINKS: &[&str] = &["AGENTS.md", "prompts", "skills", "rules"];

const SETTINGS: &str = "settings.json";

/// A última cópia do `settings.json` do dono, já sem [`ACCOUNT_KEYS`]: a base
/// do merge de três vias.
pub const OWNER_SNAPSHOT: &str = ".tyba-owner-settings.json";

/// Chaves do `settings.json` do dono que nunca vão para o perfil: o `env`
/// (pode ter `ANTHROPIC_API_KEY`) e as que escolhem ou fornecem a conta.
pub const ACCOUNT_KEYS: &[&str] = &[
    "env",
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
    "otelHeadersHelper",
    "proxyAuthHelper",
    "forceLoginMethod",
    "forceLoginOrgUUID",
    "forceLoginGatewayUrl",
    "gatewayInternalNetworks",
    "inferenceIdpOidc",
    "allowNestedModelAccessUnderForceLogin",
];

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
    let guard = super::profiles_root(&home);
    let claude = inherited("CLAUDE_CONFIG_DIR", ".claude");
    let codex = inherited("CODEX_HOME", ".codex");
    let mut notes = Vec::new();
    let claude_dir = dir.join("claude");
    for sub in [&claude_dir, &dir.join("codex")] {
        if let Err(e) = crate::session::create_private_dir(sub) {
            notes.push(format!("{}: {e}", sub.display()));
        }
    }
    let results = [
        sync(&claude, &claude_dir, &guard, CLAUDE_LINKS, &mut notes),
        sync_settings(&claude, &claude_dir, &guard, &mut notes),
        sync(&codex, &dir.join("codex"), &guard, CODEX_LINKS, &mut notes),
    ];
    for err in results.into_iter().filter_map(Result::err) {
        notes.push(err);
    }
    for note in notes {
        eprintln!("tyba: perfil {}: {note}", profile.id);
    }
}

/// A base canônica, ou `None` se ela não existe (tranquilo: nada a
/// compartilhar). Recusa base dentro de qualquer pasta de perfil (`guard`):
/// o perfil apontaria para si mesmo ou para outro perfil.
fn canonical_base(base: &Path, guard: &Path) -> Result<Option<PathBuf>, String> {
    let Ok(base) = std::fs::canonicalize(base) else {
        return Ok(None);
    };
    if !base.is_dir() {
        return Ok(None);
    }
    let guard = std::fs::canonicalize(guard).unwrap_or_else(|_| guard.to_path_buf());
    if base.starts_with(&guard) {
        return Err(format!(
            "base {} está dentro das pastas de perfil; nada compartilhado",
            base.display()
        ));
    }
    Ok(Some(base))
}

/// A pasta do perfil tem de ser pasta de verdade, não link para outro lugar.
fn check_profile_dir(dir: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => Ok(()),
        Ok(_) => Err(format!(
            "{} não é uma pasta; nada compartilhado",
            dir.display()
        )),
        Err(e) => Err(format!("{}: {e}", dir.display())),
    }
}

/// Os links de `names`, de `profile` para a base canônica.
pub fn sync(
    base: &Path,
    profile: &Path,
    guard: &Path,
    names: &[&str],
    notes: &mut Vec<String>,
) -> Result<(), String> {
    let Some(base) = canonical_base(base, guard)? else {
        return Ok(());
    };
    check_profile_dir(profile)?;
    for name in UNLINKED {
        if let Err(e) = unlink_one(&base, profile, name, notes) {
            notes.push(format!("{name}: link antigo não desfeito ({e})"));
        }
    }
    for name in names {
        if let Err(e) = link_one(&base, profile, name, notes) {
            notes.push(format!("{name}: link não criado ({e})"));
        }
    }
    Ok(())
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Desfaz o link de uma versão anterior (para a base, ou quebrado) e devolve
/// o que ela tinha movido para `<nome>.perfil-<ts>` (o mais recente).
fn unlink_one(
    base: &Path,
    profile: &Path,
    name: &str,
    notes: &mut Vec<String>,
) -> std::io::Result<()> {
    let entry = profile.join(name);
    if !is_symlink(&entry) {
        return Ok(());
    }
    let target = std::fs::read_link(&entry)?;
    if target != base.join(name) && entry.exists() {
        return Ok(());
    }
    remove_link(&entry)?;
    let prefix = format!("{name}.perfil-");
    let mut asides: Vec<PathBuf> = std::fs::read_dir(profile)?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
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

fn link_one(
    base: &Path,
    profile: &Path,
    name: &str,
    notes: &mut Vec<String>,
) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

    let target = base.join(name);
    let entry = profile.join(name);
    let current = std::fs::symlink_metadata(&entry).ok();
    let is_link = current.as_ref().is_some_and(|m| m.file_type().is_symlink());
    // `exists` segue o link: item quebrado na base conta como ausente.
    if !target.exists() {
        // Link nosso que ficou quebrado sai; o que não é link fica.
        if is_link && !entry.exists() {
            remove_link(&entry)?;
            notes.push(format!("{name}: link quebrado removido"));
        }
        return Ok(());
    }
    if is_link && std::fs::read_link(&entry)? == target {
        return Ok(());
    }
    // O link nasce num nome temporário, um por spawn (pid + contador, como o
    // `write_private`): se o SO recusar (Windows sem modo de desenvolvedor),
    // nada do perfil foi mexido, e dois spawns não pisam um no outro.
    let tmp = loop {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let tmp = profile.join(format!(".{name}.{}.{seq}.tyba-link", std::process::id()));
        match symlink(&target, &tmp) {
            Ok(()) => break tmp,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let mut aside = None;
    if current.is_some() && !is_link {
        // `rename` move a entrada em si, sem seguir nada.
        let path = aside_path(profile, name);
        match std::fs::rename(&entry, &path) {
            // Outro spawn pode ter trocado a pasta por link entre a leitura e
            // aqui: o que foi movido é esse link, que sai.
            Ok(()) if is_symlink(&path) => remove_link(&path)?,
            Ok(()) => aside = Some(path),
            // Outro spawn já moveu: segue para o link.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                let _ = remove_link(&tmp);
                return Err(e);
            }
        }
    } else if is_link && cfg!(windows) {
        // No unix o `rename` troca o link antigo de uma vez; no Windows não.
        remove_link(&entry)?;
    }
    if let Err(e) = std::fs::rename(&tmp, &entry) {
        let _ = remove_link(&tmp);
        // O perfil não fica sem o item: o que foi movido volta.
        if let Some(path) = &aside {
            if std::fs::symlink_metadata(&entry).is_err() {
                let _ = std::fs::rename(path, &entry);
            }
        }
        return Err(e);
    }
    if let Some(path) = aside {
        notes.push(format!(
            "{name}: o que havia no perfil foi movido para {}",
            path.display()
        ));
    }
    Ok(())
}

/// `<nome>.perfil-<timestamp>`, com sufixo se já existir.
fn aside_path(profile: &Path, name: &str) -> PathBuf {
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

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    if target.is_dir() {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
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

/// O `settings.json` do perfil por merge de três vias, chave de topo a
/// chave, com a cópia do dono ([`OWNER_SNAPSHOT`]) como base:
/// - mudou no dono desde a cópia: o valor do dono vai para o perfil;
/// - não mudou: fica o do perfil (`/model`, tema, plugins ligados nele);
/// - o dono tirou uma chave que estava na cópia: sai do perfil;
/// - só do perfil: fica.
///
/// Sem cópia (primeira vez), a chave do dono só preenche o que o perfil não
/// tem. [`ACCOUNT_KEYS`] nunca entram, e a que já estiver no perfil vinda do
/// dono (igual à cópia ou ao dono) sai. JSON inválido de qualquer lado: o do
/// perfil fica como está. Sem `settings.json` do dono, ele conta como vazio.
pub fn sync_settings(
    base: &Path,
    profile: &Path,
    guard: &Path,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    let Some(base) = canonical_base(base, guard)? else {
        return Ok(());
    };
    check_profile_dir(profile)?;
    let owner = match std::fs::read_to_string(base.join(SETTINGS)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}".into(),
        Err(e) => return Err(format!("{SETTINGS} do dono ilegível ({})", e.kind())),
    };
    // Sem o texto do erro: o serde pode citar trecho do arquivo.
    let Some(owner) = parse_object(&owner) else {
        return Err(format!(
            "{SETTINGS} do dono não é um objeto JSON válido; o do perfil ficou como estava"
        ));
    };
    let (mut merged, previous) = match read_own(&profile.join(SETTINGS))
        .map_err(|e| format!("{SETTINGS} do perfil ilegível ({})", e.kind()))?
    {
        Own::Missing => (Map::new(), None),
        // Link (de uma versão antiga ou feito à mão) nunca é lido: levaria o
        // `env` do dono para o perfil. A escrita troca o link por arquivo.
        Own::Link => {
            notes.push(format!("{SETTINGS}: link trocado por arquivo do perfil"));
            (Map::new(), Some(String::new()))
        }
        Own::Text(text) => match parse_object(&text) {
            Some(map) => (map, Some(text)),
            None => {
                return Err(format!(
                    "{SETTINGS} do perfil não é um objeto JSON válido; ficou como estava"
                ))
            }
        },
    };
    let snapshot = match read_own(&profile.join(OWNER_SNAPSHOT)) {
        Ok(Own::Text(text)) => parse_object(&text),
        _ => None,
    };

    for key in ACCOUNT_KEYS {
        let Some(value) = merged.get(*key) else {
            continue;
        };
        let from_owner = owner.get(*key) == Some(value)
            || snapshot.as_ref().and_then(|s| s.get(*key)) == Some(value);
        if from_owner {
            merged.remove(*key);
            notes.push(format!("{SETTINGS}: {key} que veio do dono saiu do perfil"));
        }
    }
    let owner: Map<String, Value> = owner
        .into_iter()
        .filter(|(k, _)| !ACCOUNT_KEYS.contains(&k.as_str()))
        .collect();
    match &snapshot {
        Some(snap) => {
            for (key, value) in &owner {
                if snap.get(key) != Some(value) {
                    merged.insert(key.clone(), value.clone());
                }
            }
            for key in snap.keys() {
                if !owner.contains_key(key) && !ACCOUNT_KEYS.contains(&key.as_str()) {
                    merged.remove(key);
                }
            }
        }
        None => {
            for (key, value) in &owner {
                if !merged.contains_key(key) {
                    merged.insert(key.clone(), value.clone());
                }
            }
        }
    }

    let body = pretty(&merged);
    let unchanged = match &previous {
        Some(text) => text == &body,
        None => merged.is_empty(),
    };
    if !unchanged {
        crate::session::write_private(profile, SETTINGS, &body)
            .map_err(|e| format!("{SETTINGS} do perfil não gravado ({})", e.kind()))?;
    }
    // A cópia vai depois: se a escrita acima falhar, o próximo spawn ainda
    // vê a mudança do dono.
    let copy = pretty(&owner);
    if snapshot.as_ref().map(pretty).as_deref() != Some(copy.as_str()) {
        crate::session::write_private(profile, OWNER_SNAPSHOT, &copy)
            .map_err(|e| format!("{OWNER_SNAPSHOT} não gravado ({})", e.kind()))?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    struct Fixture {
        _tmp: tempfile::TempDir,
        base: PathBuf,
        guard: PathBuf,
        profile: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let base = root.join("home/.claude");
        let guard = root.join("home/.tyba/profiles");
        let profile = guard.join("acme/claude");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&profile).unwrap();
        Fixture {
            _tmp: tmp,
            base,
            guard,
            profile,
        }
    }

    fn populate(base: &Path) {
        fs::write(base.join("CLAUDE.md"), "frase sintética\n").unwrap();
        fs::write(base.join("keybindings.json"), "{}").unwrap();
        fs::write(base.join("statusline-command.sh"), "#!/bin/sh\n").unwrap();
        for dir in [
            "rules",
            "skills/x",
            "agents",
            "commands",
            "output-styles",
            "hooks",
            "plugins",
            "projects",
        ] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        fs::write(base.join("skills/x/SKILL.md"), "skill\n").unwrap();
    }

    fn run(f: &Fixture) -> Vec<String> {
        let mut notes = Vec::new();
        sync(&f.base, &f.profile, &f.guard, CLAUDE_LINKS, &mut notes).unwrap();
        sync_settings(&f.base, &f.profile, &f.guard, &mut notes).unwrap();
        notes
    }

    fn link_of(path: &Path) -> Option<PathBuf> {
        fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.file_type().is_symlink())
            .and_then(|_| fs::read_link(path).ok())
    }

    #[test]
    fn creates_each_link() {
        let f = fixture();
        populate(&f.base);
        run(&f);
        assert!(link_of(&f.profile.join("projects")).is_none());
        for name in CLAUDE_LINKS {
            assert_eq!(
                link_of(&f.profile.join(name)),
                Some(f.base.join(name)),
                "{name}"
            );
        }
        assert_eq!(
            fs::read_to_string(f.profile.join("skills/x/SKILL.md")).unwrap(),
            "skill\n"
        );
    }

    #[test]
    fn only_what_exists_in_the_base() {
        let f = fixture();
        fs::write(f.base.join("CLAUDE.md"), "x").unwrap();
        run(&f);
        assert!(link_of(&f.profile.join("CLAUDE.md")).is_some());
        assert!(fs::symlink_metadata(f.profile.join("rules")).is_err());
    }

    #[test]
    fn is_idempotent() {
        let f = fixture();
        populate(&f.base);
        fs::write(f.base.join(SETTINGS), r#"{"model":"opus"}"#).unwrap();
        run(&f);
        let listing = |p: &Path| {
            let mut v: Vec<_> = fs::read_dir(p)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            v.sort();
            v
        };
        let before = listing(&f.profile);
        let settings = fs::read_to_string(f.profile.join(SETTINGS)).unwrap();
        let notes = run(&f);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(listing(&f.profile), before);
        assert_eq!(
            fs::read_to_string(f.profile.join(SETTINGS)).unwrap(),
            settings
        );
    }

    #[test]
    fn moves_an_existing_dir_without_losing_it() {
        let f = fixture();
        populate(&f.base);
        fs::create_dir_all(f.profile.join("plugins/-tmp-x")).unwrap();
        fs::write(f.profile.join("plugins/-tmp-x/s.jsonl"), "linha\n").unwrap();
        let notes = run(&f);
        assert_eq!(
            link_of(&f.profile.join("plugins")),
            Some(f.base.join("plugins"))
        );
        let aside: Vec<_> = fs::read_dir(&f.profile)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("plugins.perfil-")
            })
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(
            fs::read_to_string(aside[0].join("-tmp-x/s.jsonl")).unwrap(),
            "linha\n"
        );
        assert!(
            notes.iter().any(|n| n.starts_with("plugins: ")),
            "{notes:?}"
        );
        // Nada vazou para a base.
        assert!(!f.base.join("plugins/-tmp-x").exists());
    }

    #[test]
    fn replaces_a_broken_or_foreign_link() {
        let f = fixture();
        populate(&f.base);
        std::os::unix::fs::symlink(f.base.join("sumiu"), f.profile.join("rules")).unwrap();
        let elsewhere = f.base.parent().unwrap().join("outro");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, f.profile.join("skills")).unwrap();
        run(&f);
        assert_eq!(
            link_of(&f.profile.join("rules")),
            Some(f.base.join("rules"))
        );
        assert_eq!(
            link_of(&f.profile.join("skills")),
            Some(f.base.join("skills"))
        );
        // Sem sobra de link temporário nem de cópia movida.
        let names: Vec<String> = fs::read_dir(&f.profile)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names
                .iter()
                .all(|n| !n.contains("tyba-link") && !n.contains(".perfil-")),
            "{names:?}"
        );
    }

    #[test]
    fn link_target_is_the_canonical_base() {
        let f = fixture();
        populate(&f.base);
        // A base chega por um link (`CLAUDE_CONFIG_DIR` apontando para um link).
        let alias = f.base.parent().unwrap().join("alias-claude");
        std::os::unix::fs::symlink(&f.base, &alias).unwrap();
        let mut notes = Vec::new();
        sync(&alias, &f.profile, &f.guard, CLAUDE_LINKS, &mut notes).unwrap();
        assert_eq!(
            link_of(&f.profile.join("CLAUDE.md")),
            Some(f.base.join("CLAUDE.md"))
        );
    }

    #[test]
    fn settings_never_carry_the_user_env() {
        let f = fixture();
        fs::write(
            f.base.join(SETTINGS),
            r#"{"env":{"ANTHROPIC_API_KEY":"sk-test-fake"},"apiKeyHelper":"/bin/fake",
                "model":"opus","hooks":{"Stop":[]}}"#,
        )
        .unwrap();
        fs::write(
            f.profile.join(SETTINGS),
            r#"{"env":{"PROFILE_ONLY":"1"},"model":"sonnet","theme":"dark"}"#,
        )
        .unwrap();
        run(&f);
        let text = fs::read_to_string(f.profile.join(SETTINGS)).unwrap();
        assert!(!text.contains("sk-test-fake"));
        assert!(!text.contains("/bin/fake"));
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["env"], serde_json::json!({"PROFILE_ONLY": "1"}));
        // Primeira vez, sem cópia: o dono só preenche o que falta.
        assert_eq!(v["model"], "sonnet");
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["hooks"], serde_json::json!({"Stop": []}));
        assert!(link_of(&f.profile.join(SETTINGS)).is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(f.profile.join(SETTINGS))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn settings_link_is_never_read() {
        let f = fixture();
        fs::write(
            f.base.join(SETTINGS),
            r#"{"env":{"ANTHROPIC_API_KEY":"sk-test-fake"},"model":"opus"}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(f.base.join(SETTINGS), f.profile.join(SETTINGS)).unwrap();
        run(&f);
        let text = fs::read_to_string(f.profile.join(SETTINGS)).unwrap();
        assert!(link_of(&f.profile.join(SETTINGS)).is_none());
        assert!(!text.contains("sk-test-fake"));
        // O do dono continua intacto.
        assert!(fs::read_to_string(f.base.join(SETTINGS))
            .unwrap()
            .contains("sk-test-fake"));
    }

    #[test]
    fn invalid_user_settings_leave_the_profile_alone() {
        let f = fixture();
        fs::write(f.base.join(SETTINGS), "{ não é json").unwrap();
        fs::write(f.profile.join(SETTINGS), r#"{"model":"sonnet"}"#).unwrap();
        let mut notes = Vec::new();
        let err = sync_settings(&f.base, &f.profile, &f.guard, &mut notes).unwrap_err();
        assert!(!err.contains("não é json"), "{err}");
        assert_eq!(
            fs::read_to_string(f.profile.join(SETTINGS)).unwrap(),
            r#"{"model":"sonnet"}"#
        );
    }

    #[test]
    fn refuses_a_base_inside_a_profile() {
        let f = fixture();
        populate(&f.profile);
        let mut notes = Vec::new();
        assert!(sync(&f.profile, &f.profile, &f.guard, CLAUDE_LINKS, &mut notes).is_err());
        assert!(sync_settings(&f.profile, &f.profile, &f.guard, &mut notes).is_err());
        let sibling = f.guard.join("outro/claude");
        fs::create_dir_all(&sibling).unwrap();
        assert!(sync(&sibling, &f.profile, &f.guard, CLAUDE_LINKS, &mut notes).is_err());
        // Nada virou link.
        assert!(link_of(&f.profile.join("CLAUDE.md")).is_none());
    }

    #[test]
    fn never_touches_login_files() {
        let f = fixture();
        populate(&f.base);
        let codex_base = f.base.parent().unwrap().join(".codex");
        let codex_profile = f.guard.join("acme/codex");
        fs::create_dir_all(codex_base.join("prompts")).unwrap();
        fs::create_dir_all(&codex_profile).unwrap();
        for (dir, names) in [
            (&f.base, &[".claude.json", ".credentials.json"][..]),
            (
                &codex_base,
                &["auth.json", "config.toml", "hooks.json", "AGENTS.md"][..],
            ),
        ] {
            for name in names {
                fs::write(dir.join(name), "dono").unwrap();
            }
        }
        for name in [".claude.json", ".credentials.json"] {
            fs::write(f.profile.join(name), "perfil").unwrap();
        }
        fs::write(codex_profile.join("auth.json"), "perfil").unwrap();
        run(&f);
        let mut notes = Vec::new();
        sync(
            &codex_base,
            &codex_profile,
            &f.guard,
            CODEX_LINKS,
            &mut notes,
        )
        .unwrap();
        for name in [".claude.json", ".credentials.json"] {
            assert_eq!(fs::read_to_string(f.profile.join(name)).unwrap(), "perfil");
        }
        assert_eq!(
            fs::read_to_string(codex_profile.join("auth.json")).unwrap(),
            "perfil"
        );
        for name in ["config.toml", "hooks.json"] {
            assert!(
                fs::symlink_metadata(codex_profile.join(name)).is_err(),
                "{name}"
            );
        }
        assert_eq!(
            link_of(&codex_profile.join("AGENTS.md")),
            Some(codex_base.join("AGENTS.md"))
        );
        assert_eq!(
            link_of(&codex_profile.join("prompts")),
            Some(codex_base.join("prompts"))
        );
    }

    #[test]
    fn missing_base_is_fine() {
        let f = fixture();
        let missing = f.base.parent().unwrap().join("nao-existe");
        let mut notes = Vec::new();
        sync(&missing, &f.profile, &f.guard, CLAUDE_LINKS, &mut notes).unwrap();
        sync_settings(&missing, &f.profile, &f.guard, &mut notes).unwrap();
        assert!(notes.is_empty());
        assert_eq!(fs::read_dir(&f.profile).unwrap().count(), 0);
    }

    #[test]
    fn prepare_builds_a_ready_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        let user = home.join(".claude");
        fs::create_dir_all(user.join("skills/x")).unwrap();
        fs::write(user.join("CLAUDE.md"), "frase\n").unwrap();
        let profile = AccountProfile {
            id: "acme".into(),
            name: "Acme".into(),
            color: super::super::ProfileColor::Green,
            folders: vec![],
            git_access: super::super::GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: vec![],
        };
        let home_s = home.to_string_lossy().into_owned();
        prepare(&profile, &|k| (k == "HOME").then(|| home_s.clone()));
        let dir = profile.dir(&home).join("claude");
        assert_eq!(
            link_of(&dir.join("CLAUDE.md")),
            Some(user.join("CLAUDE.md"))
        );
        assert_eq!(link_of(&dir.join("skills")), Some(user.join("skills")));
    }

    fn settings_of(f: &Fixture) -> Value {
        serde_json::from_str(&fs::read_to_string(f.profile.join(SETTINGS)).unwrap()).unwrap()
    }

    fn write_owner(f: &Fixture, json: &str) {
        fs::write(f.base.join(SETTINGS), json).unwrap();
    }

    #[test]
    fn three_way_merge_keeps_profile_changes_and_brings_owner_changes() {
        let f = fixture();
        write_owner(
            &f,
            r#"{"model":"opus","theme":"dark","enabledPlugins":{"a":true},"old":1}"#,
        );
        run(&f);
        let snap = fs::read_to_string(f.profile.join(OWNER_SNAPSHOT)).unwrap();
        assert!(snap.contains("opus"));
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(f.profile.join(OWNER_SNAPSHOT))
                .unwrap()
                .permissions()
                .mode()
        };
        assert_eq!(mode & 0o777, 0o600);
        // O perfil muda o modelo e os plugins, e ganha uma chave só dele.
        let mut p = settings_of(&f);
        p["model"] = "sonnet".into();
        p["enabledPlugins"] = serde_json::json!({"b": true});
        p["onlyProfile"] = true.into();
        fs::write(f.profile.join(SETTINGS), p.to_string()).unwrap();
        // O dono muda o tema e tira `old`; modelo e plugins não mudam nele.
        write_owner(
            &f,
            r#"{"model":"opus","theme":"light","enabledPlugins":{"a":true}}"#,
        );
        run(&f);
        let v = settings_of(&f);
        assert_eq!(v["model"], "sonnet");
        assert_eq!(v["enabledPlugins"], serde_json::json!({"b": true}));
        assert_eq!(v["theme"], "light");
        assert_eq!(v["onlyProfile"], true);
        assert!(v.get("old").is_none());
        // Agora o dono muda o modelo: chega ao perfil.
        write_owner(
            &f,
            r#"{"model":"haiku","theme":"light","enabledPlugins":{"a":true}}"#,
        );
        run(&f);
        assert_eq!(settings_of(&f)["model"], "haiku");
    }

    #[test]
    fn first_time_fills_only_what_is_missing() {
        let f = fixture();
        fs::write(f.profile.join(SETTINGS), r#"{"model":"sonnet"}"#).unwrap();
        write_owner(&f, r#"{"model":"opus","theme":"dark"}"#);
        run(&f);
        let v = settings_of(&f);
        assert_eq!(v["model"], "sonnet");
        assert_eq!(v["theme"], "dark");
    }

    #[test]
    fn account_keys_from_the_owner_leave_the_profile() {
        let f = fixture();
        let owner = r#"{"apiKeyHelper":"/bin/fake-helper","gcpAuthRefresh":"fake-gcp",
            "otelHeadersHelper":"/bin/fake-otel","proxyAuthHelper":"/bin/fake-proxy",
            "forceLoginGatewayUrl":"https://fake.invalid","gatewayInternalNetworks":["10.0.0.0/8"],
            "inferenceIdpOidc":{"issuer":"https://fake.invalid"},
            "allowNestedModelAccessUnderForceLogin":true,"model":"opus"}"#;
        write_owner(&f, owner);
        // O que a versão anterior deixou passar: valores iguais aos do dono,
        // e um `apiKeyHelper` próprio do perfil.
        let mut leaked: Map<String, Value> = serde_json::from_str(owner).unwrap();
        leaked.insert("awsAuthRefresh".into(), "proprio-do-perfil".into());
        fs::write(f.profile.join(SETTINGS), Value::Object(leaked).to_string()).unwrap();
        run(&f);
        let text = fs::read_to_string(f.profile.join(SETTINGS)).unwrap();
        for fake in [
            "fake-helper",
            "fake-gcp",
            "fake-otel",
            "fake-proxy",
            "fake.invalid",
            "10.0.0.0",
        ] {
            assert!(!text.contains(fake), "{fake}: {text}");
        }
        let v = settings_of(&f);
        assert!(v.get("allowNestedModelAccessUnderForceLogin").is_none());
        assert_eq!(v["awsAuthRefresh"], "proprio-do-perfil");
        assert_eq!(v["model"], "opus");
        let snap = fs::read_to_string(f.profile.join(OWNER_SNAPSHOT)).unwrap();
        assert!(!snap.contains("fake"), "{snap}");
        // Cópia antiga com chave de conta (lista que cresceu): sai também.
        fs::write(
            f.profile.join(OWNER_SNAPSHOT),
            r#"{"inferenceIdpOidc":"velho"}"#,
        )
        .unwrap();
        let mut p = settings_of(&f);
        p["inferenceIdpOidc"] = "velho".into();
        fs::write(f.profile.join(SETTINGS), p.to_string()).unwrap();
        run(&f);
        assert!(settings_of(&f).get("inferenceIdpOidc").is_none());
    }

    #[test]
    fn undoes_an_old_projects_link_and_restores_the_moved_dir() {
        let f = fixture();
        fs::create_dir_all(f.base.join("projects/-dono")).unwrap();
        // Estado da versão anterior: `projects` ligado à base, o do perfil
        // movido (duas vezes; volta o mais recente).
        fs::create_dir_all(f.profile.join("projects.perfil-100/-velho")).unwrap();
        fs::create_dir_all(f.profile.join("projects.perfil-200/-perfil")).unwrap();
        fs::write(
            f.profile.join("projects.perfil-200/-perfil/s.jsonl"),
            "linha\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(f.base.join("projects"), f.profile.join("projects")).unwrap();
        let notes = run(&f);
        assert!(link_of(&f.profile.join("projects")).is_none());
        assert_eq!(
            fs::read_to_string(f.profile.join("projects/-perfil/s.jsonl")).unwrap(),
            "linha\n"
        );
        assert!(f.profile.join("projects.perfil-100").is_dir());
        assert!(f.base.join("projects/-dono").is_dir());
        assert!(
            notes
                .iter()
                .any(|n| n.starts_with("projects: link desfeito")),
            "{notes:?}"
        );
        // Idempotente.
        assert!(run(&f).is_empty());
    }

    #[test]
    fn concurrent_spawns_keep_the_profile_whole() {
        for _ in 0..20 {
            let f = fixture();
            populate(&f.base);
            fs::create_dir_all(f.profile.join("plugins/cache")).unwrap();
            fs::write(f.profile.join("plugins/cache/x"), "dado\n").unwrap();
            std::thread::scope(|s| {
                for _ in 0..8 {
                    s.spawn(|| {
                        let mut notes = Vec::new();
                        let _ = sync(&f.base, &f.profile, &f.guard, CLAUDE_LINKS, &mut notes);
                    });
                }
            });
            for name in CLAUDE_LINKS {
                assert_eq!(
                    link_of(&f.profile.join(name)),
                    Some(f.base.join(name)),
                    "{name}"
                );
            }
            let names: Vec<PathBuf> = fs::read_dir(&f.profile)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            assert!(
                names
                    .iter()
                    .all(|p| !p.to_string_lossy().contains("tyba-link")),
                "{names:?}"
            );
            // O conteúdo movido existe uma vez, em pasta de verdade, e não
            // sobra cópia que seja link.
            let asides: Vec<&PathBuf> = names
                .iter()
                .filter(|p| {
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("plugins.perfil-")
                })
                .collect();
            assert_eq!(asides.len(), 1, "{names:?}");
            assert_eq!(
                fs::read_to_string(asides[0].join("cache/x")).unwrap(),
                "dado\n"
            );
        }
    }
}
