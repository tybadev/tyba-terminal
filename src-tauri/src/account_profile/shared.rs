//! O perfil não recebe nada da config do dono.
//!
//! O perfil aponta `CLAUDE_CONFIG_DIR`, `CODEX_HOME` e `GH_CONFIG_DIR` para
//! pastas próprias, e elas nascem vazias: conta nova, ambiente novo. Skill,
//! agent, hook, plugin, `CLAUDE.md` e `settings.json` do dono não entram no
//! perfil, e o que se instala no perfil não volta para o dono.
//!
//! Até a 2.1 o TYBA ligava essas pastas à config do dono (link simbólico) e
//! copiava chaves do `settings.json` e do `config.yml` do `gh` a cada spawn.
//! Este módulo só desfaz isso, a cada spawn de sessão com perfil (um
//! [`prepare`] por vez no processo), até não sobrar nada. Na dúvida, o que
//! veio do dono sai e o de antes fica guardado:
//! - link de [`CLAUDE_LINKED`] ou [`CODEX_LINKED`] sai só se aponta para
//!   `<base do dono>/<nome>` (a base herdada ou `~/.claude`/`~/.codex`,
//!   caminho cru ou canônico, sem o prefixo verbatim do Windows), e o que o
//!   perfil tinha no lugar (`<nome>.perfil-<ts>[-<n>]`, o mais recente)
//!   volta. Qualquer outro link, vivo ou quebrado, é do usuário e fica. O
//!   link nunca é removido pelo nome final: vai para um nome temporário, é
//!   conferido e só então sai ([`take_link`]);
//! - `settings.json` do perfil que é link segue a mesma regra: sai só se
//!   aponta para `<base do dono>/settings.json`; outro link fica e não é
//!   lido;
//! - sobras na pasta do perfil, só para os nomes das listas:
//!   `.<nome>.<pid>.<seq>.tyba-link` (spawn interrompido da versão antiga)
//!   sai se for link; `.<nome>.<pid>.<seq>.tyba-unlink` (o temporário do
//!   [`take_link`], de processo morto ou erro no meio) sai se for link e, se
//!   for item de verdade, volta para `<nome>` ou, com o nome ocupado, vai
//!   para `<nome>.perfil-<ts>`;
//! - do `settings.json` do perfil sai toda chave de topo que existe na
//!   última cópia do dono ([`OWNER_SNAPSHOT`]), qualquer que seja o valor
//!   que o perfil tenha hoje; chave só do perfil fica. O arquivo de antes
//!   fica inteiro em `settings.json.perfil-<ts>` (0600);
//! - o mesmo no `config.yml` do `gh`, contra [`GH_OWNER_SNAPSHOT`]: sai todo
//!   bloco de topo cuja chave existe na cópia.
//!
//! A cópia do dono:
//! - sai quando não há mais o que tirar: o arquivo do perfil não existe, foi
//!   limpo, ou não tinha nenhuma chave dela;
//! - sai quando ela mesma não serve: é link (removida sem seguir), não é
//!   arquivo comum (pasta vazia, FIFO), não é UTF-8, ou não é um objeto JSON
//!   / mapa YAML simples. Se não der para remover (pasta com conteúdo), fica
//!   uma nota por spawn;
//! - fica quando o arquivo do perfil não pôde ser interpretado (JSON ou YAML
//!   inválido), sem nota, para o spawn seguinte tentar de novo; e fica, sem
//!   nada ser mexido, quando o arquivo do perfil é link para outro lugar.
//!
//! Nunca é tocado: o login (`.claude.json`, `.credentials.json`; no Codex
//! `config.toml`, `hooks.json` e `auth.json`; no `gh`, o `hosts.yml`) e as
//! conversas (`projects/`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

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
/// no perfil: diz o que veio dele.
const OWNER_SNAPSHOT: &str = ".tyba-owner-settings.json";

const GH_CONFIG: &str = "config.yml";

/// A última cópia do `config.yml` do `gh` do dono, idem.
const GH_OWNER_SNAPSHOT: &str = ".tyba-owner-config.yml";

/// Um `prepare` por vez: ele roda de várias threads (aquecimento, spawn de
/// shell, spawn de agente) e mexe nas mesmas pastas.
static PREPARE: Mutex<()> = Mutex::new(());

/// Prepara as pastas do perfil para o spawn. Nunca falha o spawn: o que não
/// deu fica no log (sem valor de `env`).
pub fn prepare(profile: &AccountProfile, base: &dyn Fn(&str) -> Option<String>) {
    let _one_at_a_time = PREPARE.lock().unwrap_or_else(|e| e.into_inner());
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
    let inherited = |name: &str| base(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut notes = Vec::new();
    let (claude, codex, gh) = (dir.join("claude"), dir.join("codex"), dir.join("gh"));
    for sub in [&claude, &codex, &gh] {
        if let Err(e) = crate::session::create_private_dir(sub) {
            notes.push(format!("{}: {e}", sub.display()));
        }
    }
    let claude_bases = owner_bases(inherited("CLAUDE_CONFIG_DIR"), home.join(".claude"));
    unshare_links(&claude_bases, &claude, CLAUDE_LINKED, &mut notes);
    unshare_links(
        &owner_bases(inherited("CODEX_HOME"), home.join(".codex")),
        &codex,
        CODEX_LINKED,
        &mut notes,
    );
    let results = [
        unshare_settings(&claude_bases, &claude, &mut notes),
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

/// Onde a config do dono pode estar: a base herdada (`CLAUDE_CONFIG_DIR` /
/// `CODEX_HOME`) e a da home, cada uma crua e canônica. A da home entra
/// sempre: um TYBA aberto de dentro de um pane com perfil herda a base
/// apontando para aquele perfil, e os links antigos apontam para `~/.claude`.
fn owner_bases(inherited: Option<PathBuf>, in_home: PathBuf) -> Vec<PathBuf> {
    let mut bases = Vec::new();
    for base in inherited.into_iter().chain([in_home]) {
        if let Ok(real) = std::fs::canonicalize(&base) {
            bases.push(real);
        }
        bases.push(base);
    }
    bases
}

/// O caminho sem o prefixo verbatim do Windows: `\\?\C:\x` vira `C:\x` e
/// `\\?\UNC\srv\share` vira `\\srv\share`. O `fs::canonicalize` de lá devolve
/// com o prefixo e o `read_link` não.
fn without_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

/// Se dois caminhos são o mesmo texto; no Windows, sem o prefixo verbatim.
fn same_path(a: &str, b: &str, windows: bool) -> bool {
    if windows {
        without_verbatim(a) == without_verbatim(b)
    } else {
        a == b
    }
}

/// Desfaz os links de `names` que apontam de `profile` para uma das `bases`
/// do dono, e resolve as sobras de temporário desses nomes.
fn unshare_links(bases: &[PathBuf], profile: &Path, names: &[&str], notes: &mut Vec<String>) {
    if !is_real_dir(profile) {
        return;
    }
    for name in names {
        if let Err(e) = unlink_one(bases, profile, name, notes) {
            notes.push(format!("{name}: link antigo não desfeito ({e})"));
        }
    }
    let Ok(dir) = std::fs::read_dir(profile) else {
        return;
    };
    for file in dir.flatten().map(|e| e.file_name()) {
        let file = file.to_string_lossy();
        let swept = if temp_of(&file, names, ".tyba-link").is_some() {
            // O que não é link não é nosso: nem é movido.
            if !is_symlink(&profile.join(&*file)) {
                continue;
            }
            take_link(profile, &file, None).map(|gone| {
                if gone {
                    notes.push(format!("{file}: sobra de link antigo removida"));
                }
            })
        } else if let Some(name) = temp_of(&file, names, ".tyba-unlink") {
            recover_unlink_temp(profile, &file, name, notes)
        } else {
            continue;
        };
        if let Err(e) = swept {
            notes.push(format!("{file}: sobra não resolvida ({e})"));
        }
    }
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// O nome de `names` a que pertence o temporário `.<nome>.<pid>.<seq><suffix>`
/// (pid e seq só dígitos). `.tyba-link`: o temporário com que a versão antiga
/// trocava o link. `.tyba-unlink`: o do [`take_link`].
fn temp_of<'a>(file: &str, names: &[&'a str], suffix: &str) -> Option<&'a str> {
    names.iter().copied().find(|name| {
        file.strip_prefix('.')
            .and_then(|rest| rest.strip_prefix(name))
            .and_then(|rest| rest.strip_prefix('.'))
            .and_then(|rest| rest.strip_suffix(suffix))
            .and_then(|rest| rest.split_once('.'))
            .is_some_and(|(pid, seq)| is_digits(pid) && is_digits(seq))
    })
}

/// Resolve um temporário do [`take_link`] que ficou para trás (processo morto
/// ou erro entre mover e devolver), para nenhum item de verdade ficar preso
/// num nome oculto: link sai; item de verdade volta para `name` ou, com o
/// nome ocupado, vai para `<name>.perfil-<ts>`.
fn recover_unlink_temp(
    profile: &Path,
    file: &str,
    name: &str,
    notes: &mut Vec<String>,
) -> std::io::Result<()> {
    let tmp = profile.join(file);
    if is_symlink(&tmp) {
        if take_link(profile, file, None)? {
            notes.push(format!("{file}: sobra de link removida"));
        }
        return Ok(());
    }
    match move_without_replacing(&tmp, &profile.join(name)) {
        Ok(()) => notes.push(format!("{file}: devolvido para {name}")),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let aside = aside_path(profile, name);
            std::fs::rename(&tmp, &aside)?;
            notes.push(format!(
                "{file}: {name} já existe; o item foi para {}",
                aside.display()
            ));
        }
        // Outro spawn já resolveu.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(())
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Tira o link `dir/name`, e diz se tirou. Nunca remove pelo nome final:
/// entre conferir e remover outro spawn pode ter posto um arquivo de verdade
/// ali. A entrada vai para um nome temporário único, e só sai se o que foi
/// movido for link (com o alvo `target`, se dado); senão volta para o lugar.
/// Entrada que não existe mais: outro já desfez.
fn take_link(dir: &Path, name: &str, target: Option<&Path>) -> std::io::Result<bool> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let entry = dir.join(name);
    let pid = std::process::id();
    let tmp = loop {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{name}.{pid}.{seq}.tyba-unlink"));
        // Sobra de um processo morto com o mesmo pid: próximo nome.
        if std::fs::symlink_metadata(&tmp).is_err() {
            break tmp;
        }
    };
    match std::fs::rename(&entry, &tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    }
    let expected = match target {
        Some(target) => std::fs::read_link(&tmp).is_ok_and(|now| now == target),
        None => true,
    };
    if is_symlink(&tmp) && expected {
        remove_link(&tmp)?;
        return Ok(true);
    }
    // Sem conseguir devolver, o erro diz onde o item ficou.
    let stuck = |e: std::io::Error| {
        std::io::Error::new(e.kind(), format!("{e}; o item ficou em {}", tmp.display()))
    };
    match move_without_replacing(&tmp, &entry) {
        Ok(()) => Ok(false),
        // Algo apareceu no lugar: o que foi movido fica guardado de lado.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let aside = aside_path(dir, name);
            std::fs::rename(&tmp, &aside).map_err(stuck)?;
            Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("o que estava no lugar foi para {}", aside.display()),
            ))
        }
        Err(e) => Err(stuck(e)),
    }
}

/// Move sem sobrescrever o que já existe em `to` (`AlreadyExists`). Arquivo
/// vai por hard link, que é atômico; pasta e link, por `rename` depois de
/// conferir (no pior caso o `rename` de pasta só troca uma pasta vazia).
fn move_without_replacing(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(from)?.is_file() {
        match std::fs::hard_link(from, to) {
            Ok(()) => return std::fs::remove_file(from),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e),
            // Sistema de arquivos sem hard link: segue pelo `rename`.
            Err(_) => {}
        }
    }
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(from, to)
}

/// O alvo do link `dir/name`, se ele aponta para `<base>/<name>` de uma das
/// `bases` do dono: só esse link é nosso. `None` para o que não é link e
/// para link com outro alvo, vivo ou quebrado (alvo quebrado pode ser volume
/// desmontado ou pasta sem permissão): é do usuário.
fn owner_link(bases: &[PathBuf], dir: &Path, name: &str) -> std::io::Result<Option<PathBuf>> {
    let entry = dir.join(name);
    if !is_symlink(&entry) {
        return Ok(None);
    }
    let target = match std::fs::read_link(&entry) {
        Ok(target) => target,
        // Outro spawn desfez entre as duas chamadas.
        Err(_) if !is_symlink(&entry) => return Ok(None),
        Err(e) => return Err(e),
    };
    let ours = bases.iter().any(|base| {
        same_path(
            &target.to_string_lossy(),
            &base.join(name).to_string_lossy(),
            cfg!(windows),
        )
    });
    Ok(ours.then_some(target))
}

/// Desfaz um link de uma versão anterior para a config do dono
/// ([`owner_link`]) e devolve o que ela tinha movido para `<nome>.perfil-<ts>`
/// (o mais recente).
fn unlink_one(
    bases: &[PathBuf],
    profile: &Path,
    name: &str,
    notes: &mut Vec<String>,
) -> std::io::Result<()> {
    let entry = profile.join(name);
    let Some(target) = owner_link(bases, profile, name)? else {
        return Ok(());
    };
    if !take_link(profile, name, Some(&target))? {
        return Ok(());
    }
    let mut asides: Vec<((u64, u64), PathBuf)> = std::fs::read_dir(profile)?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            Some((
                aside_stamp(&e.file_name().to_string_lossy(), name)?,
                e.path(),
            ))
        })
        .filter(|(_, path)| !is_symlink(path))
        .collect();
    asides.sort();
    let given_back = match asides.pop() {
        Some((_, aside)) => match move_without_replacing(&aside, &entry) {
            Ok(()) => Some(aside),
            // Outro spawn já devolveu: o que está no lugar fica.
            Err(_) if std::fs::symlink_metadata(&entry).is_ok() => None,
            Err(e) => return Err(e),
        },
        None => None,
    };
    notes.push(match given_back {
        Some(aside) => format!("{name}: link desfeito, {} devolvido", aside.display()),
        None => format!("{name}: link desfeito"),
    });
    Ok(())
}

/// `(timestamp, sufixo)` de `<nome>.perfil-<ts>` ou `<nome>.perfil-<ts>-<n>`,
/// só dígitos: o que o TYBA moveu de lado. Outro nome (um
/// `skills.perfil-backup-manual` do usuário) não conta.
fn aside_stamp(file: &str, name: &str) -> Option<(u64, u64)> {
    let rest = file.strip_prefix(name)?.strip_prefix(".perfil-")?;
    let (ts, n) = rest.split_once('-').unwrap_or((rest, "0"));
    if !is_digits(ts) || !is_digits(n) {
        return None;
    }
    Some((ts.parse().ok()?, n.parse().ok()?))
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

/// Lê sem seguir link nem travar. No unix, `O_NOFOLLOW` (um link no lugar do
/// arquivo nunca é lido, nem numa corrida entre checar e abrir) e
/// `O_NONBLOCK` (abrir um FIFO sem escritor não espera); fora dele é
/// checar-depois-abrir. Só arquivo comum é lido, conferido no descritor já
/// aberto: FIFO, pasta ou device dá `InvalidInput`.
fn read_own(path: &Path) -> std::io::Result<Own> {
    use std::io::Read;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => return Ok(Own::Link),
        Ok(meta) if !meta.is_file() => return Err(std::io::ErrorKind::InvalidInput.into()),
        _ => {}
    }
    let mut file = match opts.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Own::Missing),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(Own::Link),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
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

fn pretty(value: &Value) -> String {
    let mut body = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".into());
    body.push('\n');
    body
}

/// O texto da cópia do dono em `dir/name`, se uma versão anterior a deixou.
/// `None`: nunca houve compartilhamento (ou já foi desfeito), nada a fazer.
/// Cópia que nunca vai poder ser lida (link, que não é seguido; pasta, FIFO;
/// texto que não é UTF-8) é removida aqui, em vez de dar erro a cada spawn.
fn owner_snapshot(dir: &Path, name: &str) -> Result<Option<String>, String> {
    use std::io::ErrorKind::{InvalidData, InvalidInput};
    match read_own(&dir.join(name)) {
        Ok(Own::Missing) => Ok(None),
        Ok(Own::Text(text)) => Ok(Some(text)),
        Ok(Own::Link) => drop_snapshot(dir, name).map(|()| None),
        Err(e) if matches!(e.kind(), InvalidInput | InvalidData) => {
            drop_snapshot(dir, name).map(|()| None)
        }
        Err(e) => Err(format!("{name} ilegível ({})", e.kind())),
    }
}

/// Grava `body` em `dir/name`, deixando o texto de antes (`old`, já lido) em
/// `<name>.perfil-<ts>`. Os dois pelo `write_private`: 0600, arquivo novo
/// renomeado por cima, sem abrir nem seguir o que estiver no destino.
fn rewrite_keeping_the_old(
    dir: &Path,
    name: &str,
    old: &str,
    body: &str,
) -> Result<PathBuf, String> {
    let aside = aside_path(dir, name);
    let aside_name = aside.file_name().unwrap_or_default().to_string_lossy();
    crate::session::write_private(dir, &aside_name, old)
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

/// O resultado de tirar de um arquivo do perfil o que veio do dono.
#[derive(Debug, PartialEq)]
enum Cleaned {
    /// A cópia do dono não é um objeto/mapa: não diz o que veio dele.
    NoSnapshot,
    /// O arquivo do perfil não pôde ser interpretado: fica como está.
    Unreadable,
    /// Nada do dono no arquivo.
    Same,
    /// O texto novo.
    Changed(String),
}

/// Tira de `dir/name` o que veio do dono, segundo a cópia `snapshot`. A
/// cópia sai quando não há mais o que tirar (ou ela não serve); com o
/// arquivo do perfil inválido, ou link no lugar dele, ela fica e nada é
/// mexido.
fn unshare_file(
    dir: &Path,
    name: &str,
    snapshot: &str,
    clean: fn(&str, &str) -> Cleaned,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    let Some(owner) = owner_snapshot(dir, snapshot)? else {
        return Ok(());
    };
    match read_own(&dir.join(name))
        .map_err(|e| format!("{name} do perfil ilegível ({})", e.kind()))?
    {
        Own::Missing => {}
        Own::Link => return Ok(()),
        Own::Text(text) => match clean(&text, &owner) {
            Cleaned::Unreadable => return Ok(()),
            Cleaned::NoSnapshot | Cleaned::Same => {}
            Cleaned::Changed(body) => {
                let aside = rewrite_keeping_the_old(dir, name, &text, &body)?;
                notes.push(format!(
                    "{name}: o que veio do dono saiu; o de antes está em {}",
                    aside.display()
                ));
            }
        },
    }
    drop_snapshot(dir, snapshot)
}

/// Sai toda chave de topo que existe na cópia do dono, qualquer que seja o
/// valor que o perfil tem hoje; chave só do perfil fica. Comparar por valor
/// mantinha hook e permissão do dono quando o perfil mexia na mesma chave, e
/// subtrair por dentro deixava objeto pela metade (`statusLine` sem `type`),
/// que faz o Claude Code ignorar o arquivo inteiro. O que o perfil mudou
/// numa dessas chaves está no arquivo de antes, guardado.
fn settings_without_owner(own: &str, owner: &str) -> Cleaned {
    let Some(owner) = parse_object(owner) else {
        return Cleaned::NoSnapshot;
    };
    let Some(mut own) = parse_object(own) else {
        return Cleaned::Unreadable;
    };
    let before = own.len();
    own.retain(|key, _| !owner.contains_key(key));
    if own.len() == before {
        Cleaned::Same
    } else {
        Cleaned::Changed(pretty(&Value::Object(own)))
    }
}

/// O `settings.json` do perfil. Link ali para o `settings.json` do dono
/// ([`owner_link`]) sai, sem ler nem tocar o alvo: traria `env` e
/// `apiKeyHelper` dele, e a conta cruzaria. Link para outro lugar é do
/// usuário: fica e não é lido. Do arquivo sai o que veio do dono
/// ([`settings_without_owner`] contra [`OWNER_SNAPSHOT`]).
fn unshare_settings(
    bases: &[PathBuf],
    profile: &Path,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    if !is_real_dir(profile) {
        return Ok(());
    }
    let taken = owner_link(bases, profile, SETTINGS).and_then(|target| match target {
        Some(target) => take_link(profile, SETTINGS, Some(&target)),
        None => Ok(false),
    });
    match taken {
        Ok(true) => notes.push(format!(
            "{SETTINGS}: era link para o do dono e saiu; o alvo não foi tocado"
        )),
        Ok(false) => {}
        Err(e) => notes.push(format!("{SETTINGS}: link não removido ({e})")),
    }
    unshare_file(
        profile,
        SETTINGS,
        OWNER_SNAPSHOT,
        settings_without_owner,
        notes,
    )
}

/// Um YAML partido nas chaves de topo: `(chave, bloco)`, com o bloco
/// guardado como texto (comentários de cima, a linha da chave e as linhas
/// indentadas que seguem). Sem crate de YAML no projeto, o arquivo é partido
/// por texto e só neste nível.
type Blocks = Vec<(String, String)>;

/// `(chave, o que vem depois do ':')` de uma linha `chave: ...` (ou
/// `"chave": ...`), ou `None`.
fn key_split(line: &str) -> Option<(&str, &str)> {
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
    Some((key, rest))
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
            let key = key_split(bare)?.0.to_string();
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

/// Sai todo bloco de topo cuja chave existe na cópia do dono, qualquer que
/// seja o conteúdo (o `gh` regrava o arquivo com outro recuo, e um alias que
/// o perfil pôs dentro de `aliases` sai junto: está no arquivo de antes). O
/// que fica é texto do arquivo, sem reescrever.
fn gh_without_owner(own: &str, owner: &str) -> Cleaned {
    let Some((owner, _)) = split_yaml(owner) else {
        return Cleaned::NoSnapshot;
    };
    let Some((blocks, tail)) = split_yaml(own) else {
        return Cleaned::Unreadable;
    };
    let mut body = String::new();
    let mut changed = false;
    for (key, block) in &blocks {
        if owner.iter().any(|(k, _)| k == key) {
            changed = true;
        } else {
            body.push_str(block);
        }
    }
    if !changed {
        return Cleaned::Same;
    }
    body.push_str(&tail);
    Cleaned::Changed(body)
}

/// O `config.yml` do `gh` do perfil, como o [`unshare_settings`]: sai o que
/// veio do dono ([`gh_without_owner`] contra [`GH_OWNER_SNAPSHOT`]). O
/// `hosts.yml` (login) nunca é lido nem escrito. YAML do perfil que não é um
/// mapa simples no topo fica como está, e a cópia também.
fn unshare_gh_config(profile: &Path, notes: &mut Vec<String>) -> Result<(), String> {
    if !is_real_dir(profile) {
        return Ok(());
    }
    unshare_file(
        profile,
        GH_CONFIG,
        GH_OWNER_SNAPSHOT,
        gh_without_owner,
        notes,
    )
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
        let bases = owner_bases(None, f.base.clone());
        unshare_links(&bases, &f.profile, CLAUDE_LINKED, &mut notes);
        unshare_settings(&bases, &f.profile, &mut notes).unwrap();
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

    /// Só link para a base do dono sai. Link para outro lugar é do usuário,
    /// vivo ou quebrado (alvo quebrado pode ser um volume desmontado).
    #[cfg(unix)]
    #[test]
    fn only_a_link_to_the_owner_base_leaves() {
        let f = fixture();
        let root = f.base.parent().unwrap();
        let other = root.join("dotfiles/skills");
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(f.base.join("agents")).unwrap();
        // Pasta de verdade do perfil e link vivo do usuário: ficam.
        fs::create_dir_all(f.profile.join("agents/meu")).unwrap();
        std::os::unix::fs::symlink(&other, f.profile.join("skills")).unwrap();
        // Quebrados: para outro lugar (inclusive outro nome dentro da base)
        // ficam; para `<base>/<nome>` sai.
        let unmounted = root.join("volume-desmontado/hooks");
        std::os::unix::fs::symlink(&unmounted, f.profile.join("hooks")).unwrap();
        std::os::unix::fs::symlink(f.base.join("sumiu"), f.profile.join("rules")).unwrap();
        std::os::unix::fs::symlink(f.base.join("commands"), f.profile.join("commands")).unwrap();
        let notes = run(&f);
        assert!(f.profile.join("agents/meu").is_dir());
        assert_eq!(link_of(&f.profile.join("skills")), Some(other));
        assert_eq!(link_of(&f.profile.join("hooks")), Some(unmounted));
        assert_eq!(
            link_of(&f.profile.join("rules")),
            Some(f.base.join("sumiu"))
        );
        assert!(fs::symlink_metadata(f.profile.join("commands")).is_err());
        assert_eq!(notes, vec!["commands: link desfeito".to_string()]);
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

    /// Os caminhos de `dir` cujo nome começa com `prefix`.
    fn named(dir: &Path, prefix: &str) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix))
            .collect()
    }

    fn settings_of(f: &Fixture) -> Value {
        serde_json::from_str(&fs::read_to_string(f.profile.join(SETTINGS)).unwrap()).unwrap()
    }

    /// Sai a chave de topo que existe na cópia do dono, mesmo que o perfil
    /// tenha mexido nela; só a chave que é só do perfil fica.
    #[test]
    fn settings_lose_every_top_level_key_of_the_owner_snapshot() {
        let f = fixture();
        // Estado da versão anterior: a cópia do dono e o `settings.json` já
        // com as chaves dele. O perfil trocou o `model`, acrescentou um item
        // em `permissions` e pôs o `theme`.
        fs::write(
            f.profile.join(OWNER_SNAPSHOT),
            r#"{"model":"opus","hooks":{"Stop":[{"command":"~/.claude/hooks/x.sh"}]},"permissions":{"allow":["Bash"]},"statusLine":{"type":"command","command":"fake"}}"#,
        )
        .unwrap();
        let before = r#"{"model":"sonnet","theme":"dark","hooks":{"Stop":[{"command":"~/.claude/hooks/x.sh"}]},"permissions":{"allow":["Bash","WebFetch"]},"statusLine":{"type":"command","command":"fake","padding":1}}"#;
        fs::write(f.profile.join(SETTINGS), before).unwrap();

        let notes = run(&f);
        assert_eq!(settings_of(&f), serde_json::json!({"theme": "dark"}));
        assert!(!f.profile.join(OWNER_SNAPSHOT).exists());
        // O de antes fica guardado, inteiro.
        let aside = named(&f.profile, "settings.json.perfil-");
        assert_eq!(aside.len(), 1, "{aside:?}");
        assert_eq!(fs::read_to_string(&aside[0]).unwrap(), before);
        assert!(
            notes.iter().any(|n| n.contains("o que veio do dono saiu")),
            "{notes:?}"
        );
        // Nenhum valor do arquivo vai para a nota.
        assert!(notes.iter().all(|n| !n.contains("hooks/x.sh")), "{notes:?}");
        // Sem a cópia, a segunda vez não mexe em nada.
        assert!(run(&f).is_empty());
        assert_eq!(settings_of(&f), serde_json::json!({"theme": "dark"}));
    }

    #[test]
    fn settings_without_a_snapshot_are_never_touched() {
        let f = fixture();
        let body = r#"{"model":"opus","hooks":{}}"#;
        fs::write(f.profile.join(SETTINGS), body).unwrap();
        assert!(run(&f).is_empty());
        assert_eq!(fs::read_to_string(f.profile.join(SETTINGS)).unwrap(), body);
    }

    /// Segunda chance: com o arquivo do perfil inválido a cópia do dono fica,
    /// e o spawn seguinte (arquivo consertado) ainda tira o que era dele.
    #[test]
    fn invalid_settings_stay_as_they_are_and_keep_the_snapshot() {
        let f = fixture();
        fs::write(f.profile.join(OWNER_SNAPSHOT), r#"{"model":"opus"}"#).unwrap();
        fs::write(f.profile.join(SETTINGS), "{ quebrado").unwrap();
        // Sem nota, nem na primeira vez nem nas seguintes.
        assert!(run(&f).is_empty());
        assert!(run(&f).is_empty());
        assert_eq!(
            fs::read_to_string(f.profile.join(SETTINGS)).unwrap(),
            "{ quebrado"
        );
        assert!(f.profile.join(OWNER_SNAPSHOT).exists());

        fs::write(
            f.profile.join(SETTINGS),
            r#"{"model":"opus","theme":"dark"}"#,
        )
        .unwrap();
        assert_eq!(run(&f).len(), 1);
        assert_eq!(settings_of(&f), serde_json::json!({"theme": "dark"}));
        assert!(!f.profile.join(OWNER_SNAPSHOT).exists());
    }

    /// A cópia sai quando não há mais o que tirar: sem arquivo do perfil,
    /// com a cópia que não é objeto, ou sem nenhuma chave dela no arquivo.
    #[test]
    fn the_snapshot_leaves_when_there_is_nothing_left_to_take() {
        let f = fixture();
        fs::write(f.profile.join(OWNER_SNAPSHOT), r#"{"model":"opus"}"#).unwrap();
        assert!(run(&f).is_empty());
        assert!(!f.profile.join(OWNER_SNAPSHOT).exists());

        fs::write(f.profile.join(OWNER_SNAPSHOT), "[ não é objeto").unwrap();
        fs::write(f.profile.join(SETTINGS), r#"{"model":"opus"}"#).unwrap();
        assert!(run(&f).is_empty());
        assert!(!f.profile.join(OWNER_SNAPSHOT).exists());

        fs::write(f.profile.join(OWNER_SNAPSHOT), r#"{"model":"opus"}"#).unwrap();
        fs::write(f.profile.join(SETTINGS), r#"{"theme":"dark"}"#).unwrap();
        assert!(run(&f).is_empty());
        assert!(!f.profile.join(OWNER_SNAPSHOT).exists());
        assert_eq!(
            fs::read_to_string(f.profile.join(SETTINGS)).unwrap(),
            r#"{"theme":"dark"}"#
        );
    }

    /// Cópia que nunca vai poder ser lida sai, em vez de dar erro a cada
    /// spawn: link (não seguido), pasta vazia, FIFO, texto que não é UTF-8.
    /// O `settings.json` do perfil não é mexido.
    #[cfg(unix)]
    #[test]
    fn a_snapshot_that_can_never_be_read_is_removed() {
        let own = r#"{"model":"opus"}"#;
        let plant: [&dyn Fn(&Fixture); 4] = [
            &|f| {
                fs::write(f.base.join(SETTINGS), own).unwrap();
                std::os::unix::fs::symlink(f.base.join(SETTINGS), f.profile.join(OWNER_SNAPSHOT))
                    .unwrap();
            },
            &|f| fs::create_dir(f.profile.join(OWNER_SNAPSHOT)).unwrap(),
            &|f| mkfifo(&f.profile.join(OWNER_SNAPSHOT)),
            &|f| fs::write(f.profile.join(OWNER_SNAPSHOT), [0xff, 0xfe]).unwrap(),
        ];
        for (case, plant) in plant.into_iter().enumerate() {
            let f = fixture();
            fs::write(f.profile.join(SETTINGS), own).unwrap();
            plant(&f);
            assert!(run(&f).is_empty(), "caso {case}");
            assert!(
                fs::symlink_metadata(f.profile.join(OWNER_SNAPSHOT)).is_err(),
                "caso {case}"
            );
            assert_eq!(
                fs::read_to_string(f.profile.join(SETTINGS)).unwrap(),
                own,
                "caso {case}"
            );
            assert_eq!(fs::read_dir(&f.profile).unwrap().count(), 1, "caso {case}");
            // O alvo do link (caso 0) não foi tocado.
            if case == 0 {
                assert_eq!(fs::read_to_string(f.base.join(SETTINGS)).unwrap(), own);
            }
        }
        // Pasta com conteúdo não sai: uma nota.
        let f = fixture();
        fs::create_dir(f.profile.join(OWNER_SNAPSHOT)).unwrap();
        fs::write(f.profile.join(OWNER_SNAPSHOT).join("x"), "x").unwrap();
        let mut notes = Vec::new();
        let err = unshare_settings(&[], &f.profile, &mut notes).unwrap_err();
        assert!(err.contains("não removido"), "{err}");
        assert!(f.profile.join(OWNER_SNAPSHOT).join("x").exists());
    }

    #[cfg(unix)]
    fn mkfifo(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    /// Um FIFO (ou pasta) plantado no lugar de um arquivo do perfil não
    /// trava o `prepare`, que roda com a trava global presa: abrir não
    /// espera escritor, e o que não é arquivo comum não é lido.
    #[cfg(unix)]
    #[test]
    fn a_fifo_in_the_profile_never_blocks() {
        let f = fixture();
        mkfifo(&f.profile.join("fifo"));
        let err = read_own(&f.profile.join("fifo")).err().unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        let err = read_own(&f.profile).err().unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        // No lugar do `settings.json`, com a cópia do dono presente: erro
        // (uma nota), nada mexido, e a cópia fica.
        fs::write(f.profile.join(OWNER_SNAPSHOT), r#"{"model":"opus"}"#).unwrap();
        mkfifo(&f.profile.join(SETTINGS));
        let mut notes = Vec::new();
        let err = unshare_settings(&[], &f.profile, &mut notes).unwrap_err();
        assert!(err.contains("ilegível"), "{err}");
        assert!(f.profile.join(OWNER_SNAPSHOT).exists());
    }

    /// Link no lugar do `settings.json` para o do dono sai, com ou sem cópia;
    /// o alvo nunca é lido nem tocado.
    #[cfg(unix)]
    #[test]
    fn a_settings_link_to_the_owner_leaves_and_is_never_read() {
        for with_snapshot in [true, false] {
            let f = fixture();
            // Se fosse lido, o `model` da cópia sairia do alvo.
            fs::write(f.base.join(SETTINGS), r#"{"model":"opus"}"#).unwrap();
            if with_snapshot {
                fs::write(f.profile.join(OWNER_SNAPSHOT), r#"{"model":"opus"}"#).unwrap();
            }
            std::os::unix::fs::symlink(f.base.join(SETTINGS), f.profile.join(SETTINGS)).unwrap();
            let notes = run(&f);
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(notes[0].starts_with("settings.json: era link"), "{notes:?}");
            assert_eq!(
                fs::read_to_string(f.base.join(SETTINGS)).unwrap(),
                r#"{"model":"opus"}"#
            );
            assert!(fs::symlink_metadata(f.profile.join(SETTINGS)).is_err());
            // Sem arquivo do perfil não há o que tirar: a cópia sai.
            assert!(!f.profile.join(OWNER_SNAPSHOT).exists());
            assert_eq!(fs::read_dir(&f.profile).unwrap().count(), 0);
            assert!(run(&f).is_empty());
        }
    }

    /// Link do usuário para outro lugar (dotfiles) fica: não é lido, o alvo
    /// não é mexido e a cópia do dono fica onde está.
    #[cfg(unix)]
    #[test]
    fn a_settings_link_to_somewhere_else_stays() {
        let f = fixture();
        let dotfiles = f.base.parent().unwrap().join("dotfiles");
        fs::create_dir_all(&dotfiles).unwrap();
        let body = r#"{"model":"opus","theme":"dark"}"#;
        fs::write(dotfiles.join(SETTINGS), body).unwrap();
        fs::write(f.profile.join(OWNER_SNAPSHOT), r#"{"model":"opus"}"#).unwrap();
        std::os::unix::fs::symlink(dotfiles.join(SETTINGS), f.profile.join(SETTINGS)).unwrap();
        assert!(run(&f).is_empty());
        assert_eq!(
            link_of(&f.profile.join(SETTINGS)),
            Some(dotfiles.join(SETTINGS))
        );
        assert_eq!(fs::read_to_string(dotfiles.join(SETTINGS)).unwrap(), body);
        assert!(f.profile.join(OWNER_SNAPSHOT).exists());
        assert_eq!(fs::read_dir(&f.profile).unwrap().count(), 2);
    }

    /// O arquivo de antes fica 0600, qualquer que seja o modo do original.
    #[cfg(unix)]
    #[test]
    fn the_backup_is_private_whatever_the_mode_of_the_original() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture();
        fs::write(f.profile.join(OWNER_SNAPSHOT), r#"{"model":"opus"}"#).unwrap();
        let before = r#"{"model":"opus","theme":"dark"}"#;
        fs::write(f.profile.join(SETTINGS), before).unwrap();
        fs::set_permissions(f.profile.join(SETTINGS), fs::Permissions::from_mode(0o644)).unwrap();
        run(&f);
        let asides = named(&f.profile, "settings.json.perfil-");
        assert_eq!(asides.len(), 1, "{asides:?}");
        assert_eq!(fs::read_to_string(&asides[0]).unwrap(), before);
        for path in [&asides[0], &f.profile.join(SETTINGS)] {
            let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{}", path.display());
        }
    }

    #[test]
    fn gh_config_loses_what_came_from_the_owner() {
        let f = fixture();
        // Estado da versão anterior: `git_protocol`, editor e aliases do
        // dono; o perfil trocou o `git_protocol` (sai mesmo assim) e pôs o
        // `prompt`. O `hosts.yml` é o login.
        fs::write(
            f.profile.join(GH_OWNER_SNAPSHOT),
            "git_protocol: https\neditor: nvim\naliases:\n    co: pr checkout\n",
        )
        .unwrap();
        fs::write(
            f.profile.join(GH_CONFIG),
            "git_protocol: ssh\neditor: nvim\nprompt: enabled\naliases:\n    co: pr checkout\n# fim\n",
        )
        .unwrap();
        fs::write(f.profile.join("hosts.yml"), "github.com:\n    user: fake\n").unwrap();
        let mut notes = Vec::new();
        unshare_gh_config(&f.profile, &mut notes).unwrap();
        assert_eq!(
            fs::read_to_string(f.profile.join(GH_CONFIG)).unwrap(),
            "prompt: enabled\n# fim\n"
        );
        let aside = named(&f.profile, "config.yml.perfil-");
        assert_eq!(aside.len(), 1, "{aside:?}");
        assert_eq!(
            fs::read_to_string(&aside[0]).unwrap(),
            "git_protocol: ssh\neditor: nvim\nprompt: enabled\naliases:\n    co: pr checkout\n# fim\n"
        );
        assert_eq!(
            fs::read_to_string(f.profile.join("hosts.yml")).unwrap(),
            "github.com:\n    user: fake\n"
        );
        assert!(!f.profile.join(GH_OWNER_SNAPSHOT).exists());
        assert!(
            notes.iter().any(|n| n.contains("o que veio do dono saiu")),
            "{notes:?}"
        );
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
        // Segunda chance: a cópia fica para o próximo spawn.
        assert!(f.profile.join(GH_OWNER_SNAPSHOT).exists());
    }

    /// Roda a limpeza do `config.yml` com a cópia `owner` e devolve o arquivo.
    /// Confere que o login não foi tocado, que a cópia saiu e que o arquivo
    /// de antes, se houve mudança, está guardado inteiro.
    fn gh_after(owner: &str, own: &str) -> String {
        let f = fixture();
        fs::write(f.profile.join(GH_OWNER_SNAPSHOT), owner).unwrap();
        fs::write(f.profile.join(GH_CONFIG), own).unwrap();
        let hosts = "github.com:\n    user: fake\n    oauth_token: fake-token\n";
        fs::write(f.profile.join("hosts.yml"), hosts).unwrap();
        let mut notes = Vec::new();
        unshare_gh_config(&f.profile, &mut notes).unwrap();
        // O login nunca é tocado.
        assert_eq!(
            fs::read_to_string(f.profile.join("hosts.yml")).unwrap(),
            hosts
        );
        assert!(named(&f.profile, "hosts.yml.").is_empty());
        assert!(!f.profile.join(GH_OWNER_SNAPSHOT).exists());
        let after = fs::read_to_string(f.profile.join(GH_CONFIG)).unwrap();
        let asides = named(&f.profile, "config.yml.perfil-");
        if after == own {
            assert!(asides.is_empty(), "{asides:?}");
        } else {
            assert_eq!(asides.len(), 1, "{asides:?}");
            assert_eq!(fs::read_to_string(&asides[0]).unwrap(), own);
        }
        after
    }

    const GH_OWNER: &str = "\
# Protocolo do git
git_protocol: https
editor: nvim
aliases:
  co: pr checkout
  limpa: |
    !git branch --merged
    | xargs git branch -d
  ver: '!gh pr view --web'
";

    /// O `gh` regrava o arquivo com outro recuo (2 espaços viram 4): o bloco
    /// que veio do dono sai do mesmo jeito.
    #[test]
    fn gh_config_rewritten_with_another_indent_still_loses_the_owner_part() {
        let own = "\
git_protocol:   https
editor: nvim
aliases:
    co: pr checkout
    limpa: |
        !git branch --merged
        | xargs git branch -d
    ver: '!gh pr view --web'
";
        assert_eq!(gh_after(GH_OWNER, own), "");
    }

    /// O perfil acrescentou um alias: ele sai junto com o bloco `aliases`
    /// (está no arquivo de antes); a chave que é só do perfil fica.
    #[test]
    fn gh_config_loses_the_whole_block_and_keeps_the_profile_only_key() {
        let own = "\
git_protocol: ssh
editor: nvim
aliases:
    co: pr checkout
    # do perfil
    meu:   pr list --author @me
# só do perfil
prompt: enabled
";
        assert_eq!(gh_after(GH_OWNER, own), "# só do perfil\nprompt: enabled\n");
    }

    /// Cópia que o `split_yaml` não entende não diz o que veio do dono: sai,
    /// e o arquivo do perfil fica como está.
    #[test]
    fn gh_odd_snapshot_leaves_and_the_profile_file_stays() {
        let own = "editor: nvim\n";
        assert_eq!(gh_after("{editor: nvim}\n", own), own);
    }

    /// O `prepare` real num perfil que a versão anterior deixou ligado: os
    /// links e as cópias das três pastas saem e o dono não perde nada.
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
        // No `gh`: os aliases do dono copiados, um do perfil e o login.
        fs::create_dir_all(dir.join("gh")).unwrap();
        let owner_gh = fs::read_to_string(home.join(".config/gh/config.yml")).unwrap();
        fs::write(dir.join("gh").join(GH_OWNER_SNAPSHOT), &owner_gh).unwrap();
        fs::write(
            dir.join("gh").join(GH_CONFIG),
            "aliases:\n    co: pr checkout\n    meu: pr list\nprompt: enabled\n",
        )
        .unwrap();
        fs::write(dir.join("gh/hosts.yml"), "github.com:\n    user: fake\n").unwrap();
        let home_s = home.to_string_lossy().into_owned();
        prepare(&profile, &|k| (k == "HOME").then(|| home_s.clone()));
        assert!(fs::symlink_metadata(dir.join("claude/skills")).is_err());
        assert!(fs::symlink_metadata(dir.join("codex/skills")).is_err());
        assert_eq!(
            fs::read_to_string(dir.join("claude").join(SETTINGS)).unwrap(),
            "{}\n"
        );
        assert!(!dir.join("claude").join(OWNER_SNAPSHOT).exists());
        assert_eq!(
            fs::read_to_string(dir.join("gh").join(GH_CONFIG)).unwrap(),
            "prompt: enabled\n"
        );
        assert!(!dir.join("gh").join(GH_OWNER_SNAPSHOT).exists());
        assert_eq!(
            fs::read_to_string(dir.join("gh/hosts.yml")).unwrap(),
            "github.com:\n    user: fake\n"
        );
        assert!(home.join(".claude/skills/a").is_dir());
        assert!(home.join(".codex/skills").is_dir());
        assert_eq!(
            fs::read_to_string(home.join(".config/gh/config.yml")).unwrap(),
            owner_gh
        );
    }

    /// Um TYBA aberto de dentro de um pane com perfil herda o
    /// `CLAUDE_CONFIG_DIR` daquele perfil: os links antigos, que apontam para
    /// `~/.claude`, saem do mesmo jeito.
    #[cfg(unix)]
    #[test]
    fn prepare_undoes_links_to_the_home_config_under_an_inherited_profile_base() {
        let (_tmp, home) = owner_home();
        let profile = acme();
        let dir = profile.dir(&home);
        let other = home.join(".tyba/profiles/outro");
        for sub in ["claude/skills", "codex"] {
            fs::create_dir_all(other.join(sub)).unwrap();
        }
        fs::create_dir_all(dir.join("claude")).unwrap();
        fs::create_dir_all(dir.join("codex")).unwrap();
        std::os::unix::fs::symlink(home.join(".claude/skills"), dir.join("claude/skills")).unwrap();
        std::os::unix::fs::symlink(home.join(".codex/skills"), dir.join("codex/skills")).unwrap();
        // Link do usuário para outro lugar, vivo: fica.
        std::os::unix::fs::symlink(home.join(".config"), dir.join("claude/rules")).unwrap();
        let home_s = home.to_string_lossy().into_owned();
        let other_s = other.to_string_lossy().into_owned();
        prepare(&profile, &|k| match k {
            "HOME" => Some(home_s.clone()),
            "CLAUDE_CONFIG_DIR" => Some(format!("{other_s}/claude")),
            "CODEX_HOME" => Some(format!("{other_s}/codex")),
            _ => None,
        });
        assert!(fs::symlink_metadata(dir.join("claude/skills")).is_err());
        assert!(fs::symlink_metadata(dir.join("codex/skills")).is_err());
        assert_eq!(
            link_of(&dir.join("claude/rules")),
            Some(home.join(".config"))
        );
        assert!(home.join(".claude/skills/a").is_dir());
        assert!(other.join("claude/skills").is_dir());
    }

    /// O alvo do link vale cru ou canônico, da base herdada ou da home.
    #[cfg(unix)]
    #[test]
    fn a_link_is_ours_by_the_raw_or_the_canonical_base() {
        let f = fixture();
        let root = f.base.parent().unwrap();
        // `alias` é um link para a base: o caminho cru por ele não é o canônico.
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&f.base, &alias).unwrap();
        for dir in ["skills", "agents", "hooks"] {
            fs::create_dir_all(f.base.join(dir)).unwrap();
        }
        let other = root.join("outra-base");
        fs::create_dir_all(other.join("hooks")).unwrap();
        std::os::unix::fs::symlink(alias.join("skills"), f.profile.join("skills")).unwrap();
        std::os::unix::fs::symlink(f.base.join("agents"), f.profile.join("agents")).unwrap();
        std::os::unix::fs::symlink(other.join("hooks"), f.profile.join("hooks")).unwrap();
        let mut notes = Vec::new();
        let bases = owner_bases(Some(other.clone()), alias.clone());
        unshare_links(&bases, &f.profile, CLAUDE_LINKED, &mut notes);
        for name in ["skills", "agents", "hooks"] {
            assert!(
                fs::symlink_metadata(f.profile.join(name)).is_err(),
                "{name}"
            );
        }
        assert_eq!(notes.len(), 3, "{notes:?}");
    }

    /// Sem base nenhuma no disco a regra é a mesma, pelo texto do alvo: sai o
    /// link para `<base>/<nome>`; o quebrado para outro lugar fica.
    #[cfg(unix)]
    #[test]
    fn with_no_base_on_disk_the_target_text_still_decides() {
        let f = fixture();
        let root = f.base.parent().unwrap();
        let alive = root.join("dotfiles/skills");
        fs::create_dir_all(&alive).unwrap();
        std::os::unix::fs::symlink(&alive, f.profile.join("skills")).unwrap();
        std::os::unix::fs::symlink(root.join("sumiu/rules"), f.profile.join("rules")).unwrap();
        std::os::unix::fs::symlink(root.join("outro/hooks"), f.profile.join("hooks")).unwrap();
        let bases = owner_bases(Some(root.join("sumiu")), root.join("nunca-existiu"));
        let mut notes = Vec::new();
        unshare_links(&bases, &f.profile, CLAUDE_LINKED, &mut notes);
        assert_eq!(link_of(&f.profile.join("skills")), Some(alive));
        assert_eq!(
            link_of(&f.profile.join("hooks")),
            Some(root.join("outro/hooks"))
        );
        assert!(fs::symlink_metadata(f.profile.join("rules")).is_err());
        assert_eq!(notes, vec!["rules: link desfeito".to_string()]);
    }

    /// Caminhos do Windows como texto: não há Windows para rodar isto, então
    /// a comparação é uma função pura testada em todo SO.
    #[test]
    fn windows_paths_compare_without_the_verbatim_prefix() {
        assert_eq!(
            without_verbatim(r"\\?\C:\Users\fake\.claude\skills"),
            r"C:\Users\fake\.claude\skills"
        );
        assert_eq!(
            without_verbatim(r"\\?\UNC\srv\share\.claude"),
            r"\\srv\share\.claude"
        );
        for plain in [
            r"C:\Users\fake\.claude",
            r"\\srv\share\.claude",
            "/home/fake/.claude",
        ] {
            assert_eq!(without_verbatim(plain), plain);
        }
        // O `canonicalize` devolve verbatim e o `read_link` não, e vice-versa.
        let canonical = r"\\?\C:\Users\fake\.claude\skills";
        let read = r"C:\Users\fake\.claude\skills";
        assert!(same_path(read, canonical, true));
        assert!(same_path(canonical, read, true));
        assert!(same_path(canonical, canonical, true));
        assert!(same_path(
            r"\\srv\share\.claude\skills",
            r"\\?\UNC\srv\share\.claude\skills",
            true
        ));
        assert!(!same_path(read, r"\\?\C:\Users\outro\.claude\skills", true));
        assert!(!same_path(
            read,
            r"\\?\UNC\C:\Users\fake\.claude\skills",
            true
        ));
        // Fora do Windows o texto é exato.
        assert!(!same_path(read, canonical, false));
        assert!(same_path(
            "/home/fake/.claude/skills",
            "/home/fake/.claude/skills",
            false
        ));
    }

    #[test]
    fn only_a_tyba_aside_name_counts() {
        assert_eq!(aside_stamp("skills.perfil-200", "skills"), Some((200, 0)));
        assert_eq!(aside_stamp("skills.perfil-200-3", "skills"), Some((200, 3)));
        for other in [
            "skills.perfil-backup-manual",
            "skills.perfil-",
            "skills.perfil-200-",
            "skills.perfil-200-x",
            "skills.perfil-200-1-2",
            "skills.perfil-+200",
            "skills.perfil-200.bak",
            "skills-old.perfil-200",
            "skills",
        ] {
            assert_eq!(aside_stamp(other, "skills"), None, "{other}");
        }
    }

    /// Uma pasta do usuário com nome parecido nunca é posta no lugar do link.
    #[cfg(unix)]
    #[test]
    fn a_user_backup_is_never_promoted() {
        let f = fixture();
        fs::create_dir_all(f.base.join("skills")).unwrap();
        std::os::unix::fs::symlink(f.base.join("skills"), f.profile.join("skills")).unwrap();
        fs::create_dir_all(f.profile.join("skills.perfil-backup-manual/minha")).unwrap();
        assert_eq!(run(&f), vec!["skills: link desfeito".to_string()]);
        assert!(fs::symlink_metadata(f.profile.join("skills")).is_err());
        assert!(f.profile.join("skills.perfil-backup-manual/minha").is_dir());
    }

    /// Sobra de spawn interrompido da versão antiga: sai se for link e tiver
    /// exatamente aquele nome. O que não é link não é nem movido.
    #[cfg(unix)]
    #[test]
    fn leftover_link_temps_of_the_old_version_are_removed() {
        use std::os::unix::fs::MetadataExt;
        let f = fixture();
        fs::create_dir_all(f.base.join("skills")).unwrap();
        let link = |name: &str| {
            std::os::unix::fs::symlink(f.base.join("skills"), f.profile.join(name)).unwrap()
        };
        link(".skills.4242.7.tyba-link");
        link(".CLAUDE.md.1.0.tyba-link");
        // Ficam: não é link, não é o padrão, ou não é um nome que se ligava.
        fs::write(f.profile.join(".rules.1.2.tyba-link"), "arquivo\n").unwrap();
        link(".skills.x.7.tyba-link");
        link(".skills.4242.tyba-link");
        link(".outro.1.2.tyba-link");
        link("skills.1.2.tyba-link");
        // Renomear o arquivo (ir e voltar) mudaria o ctime dele.
        let ctime = |f: &Fixture| {
            let meta = fs::metadata(f.profile.join(".rules.1.2.tyba-link")).unwrap();
            (meta.ctime(), meta.ctime_nsec())
        };
        let before = ctime(&f);
        let notes = run(&f);
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert_eq!(ctime(&f), before);
        let mut left: Vec<String> = fs::read_dir(&f.profile)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                ".outro.1.2.tyba-link",
                ".rules.1.2.tyba-link",
                ".skills.4242.tyba-link",
                ".skills.x.7.tyba-link",
                "skills.1.2.tyba-link",
            ]
        );
        assert!(f.base.join("skills").is_dir());
        assert!(run(&f).is_empty());
    }

    /// Temporário do `take_link` deixado por processo morto: link sai; item
    /// de verdade volta para o nome ou, com o nome ocupado, vai para
    /// `<nome>.perfil-<ts>`. Nada fica preso num nome oculto.
    #[cfg(unix)]
    #[test]
    fn leftover_unlink_temps_are_resolved() {
        let f = fixture();
        fs::create_dir_all(f.base.join("agents")).unwrap();
        std::os::unix::fs::symlink(
            f.base.join("agents"),
            f.profile.join(".agents.77.0.tyba-unlink"),
        )
        .unwrap();
        // Item de verdade com o nome livre: volta.
        fs::create_dir_all(f.profile.join(".skills.77.1.tyba-unlink/minha")).unwrap();
        // Com o nome ocupado: vai para o lado, visível.
        fs::write(f.profile.join(".CLAUDE.md.77.2.tyba-unlink"), "preso\n").unwrap();
        fs::write(f.profile.join("CLAUDE.md"), "atual\n").unwrap();
        // Ficam: fora do padrão ou de um nome que não se ligava.
        fs::write(f.profile.join(".skills.x.1.tyba-unlink"), "a\n").unwrap();
        fs::write(f.profile.join(".outro.1.2.tyba-unlink"), "b\n").unwrap();

        let notes = run(&f);
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert!(f.profile.join("skills/minha").is_dir());
        assert_eq!(
            fs::read_to_string(f.profile.join("CLAUDE.md")).unwrap(),
            "atual\n"
        );
        let aside = named(&f.profile, "CLAUDE.md.perfil-");
        assert_eq!(aside.len(), 1, "{aside:?}");
        assert_eq!(fs::read_to_string(&aside[0]).unwrap(), "preso\n");
        assert!(
            notes
                .iter()
                .any(|n| n.contains(&*aside[0].to_string_lossy())),
            "{notes:?}"
        );
        assert!(named(&f.profile, ".agents.").is_empty());
        assert!(named(&f.profile, ".skills.77.").is_empty());
        assert!(named(&f.profile, ".CLAUDE.md.").is_empty());
        assert!(f.profile.join(".skills.x.1.tyba-unlink").exists());
        assert!(f.profile.join(".outro.1.2.tyba-unlink").exists());
        assert!(f.base.join("agents").is_dir());
        assert!(run(&f).is_empty());
    }

    /// O `take_link` só tira link: o que não é volta para o lugar, intacto.
    #[cfg(unix)]
    #[test]
    fn take_link_puts_back_what_is_not_a_link() {
        let f = fixture();
        fs::write(f.profile.join("CLAUDE.md"), "do perfil\n").unwrap();
        fs::create_dir_all(f.profile.join("skills/minha")).unwrap();
        assert!(!take_link(&f.profile, "CLAUDE.md", None).unwrap());
        assert!(!take_link(&f.profile, "skills", None).unwrap());
        assert!(!take_link(&f.profile, "nao-existe", None).unwrap());
        // Link com outro alvo que não o conferido antes: volta também.
        std::os::unix::fs::symlink(f.base.join("a"), f.profile.join("rules")).unwrap();
        assert!(!take_link(&f.profile, "rules", Some(&f.base.join("b"))).unwrap());
        assert_eq!(link_of(&f.profile.join("rules")), Some(f.base.join("a")));
        assert!(take_link(&f.profile, "rules", Some(&f.base.join("a"))).unwrap());
        assert_eq!(
            fs::read_to_string(f.profile.join("CLAUDE.md")).unwrap(),
            "do perfil\n"
        );
        assert!(f.profile.join("skills/minha").is_dir());
        assert_eq!(fs::read_dir(&f.profile).unwrap().count(), 2);
    }

    /// Vários spawns desfazendo o mesmo perfil ao mesmo tempo, sem a trava do
    /// `prepare`: um deles tira o link e devolve o que o perfil tinha, e os
    /// outros, que já tinham visto o link, não podem apagar o que voltou.
    #[cfg(unix)]
    #[test]
    fn concurrent_undo_never_loses_what_the_profile_had() {
        const THREADS: usize = 16;
        const ROUNDS: usize = 400;
        let f = fixture();
        fs::create_dir_all(f.base.join("skills")).unwrap();
        fs::write(f.base.join("CLAUDE.md"), "do dono\n").unwrap();
        let bases = owner_bases(None, f.base.clone());
        for round in 0..ROUNDS {
            for name in ["CLAUDE.md", "skills"] {
                std::os::unix::fs::symlink(f.base.join(name), f.profile.join(name)).unwrap();
            }
            fs::write(f.profile.join("CLAUDE.md.perfil-100"), "do perfil\n").unwrap();
            fs::create_dir_all(f.profile.join("skills.perfil-100/do-perfil")).unwrap();
            let start = std::sync::Barrier::new(THREADS);
            let errors: Vec<String> = std::thread::scope(|scope| {
                let spawned: Vec<_> = (0..THREADS)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            let mut notes = Vec::new();
                            ["CLAUDE.md", "skills"]
                                .into_iter()
                                .filter_map(|name| {
                                    unlink_one(&bases, &f.profile, name, &mut notes)
                                        .err()
                                        .map(|e| format!("{name}: {e}"))
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                spawned
                    .into_iter()
                    .flat_map(|t| t.join().unwrap())
                    .collect()
            });
            assert_eq!(
                fs::read_to_string(f.profile.join("CLAUDE.md"))
                    .ok()
                    .as_deref(),
                Some("do perfil\n"),
                "rodada {round}: o arquivo do perfil se perdeu"
            );
            assert!(
                f.profile.join("skills/do-perfil").is_dir(),
                "rodada {round}: a pasta do perfil se perdeu"
            );
            assert!(errors.is_empty(), "rodada {round}: {errors:?}");
            assert_eq!(
                fs::read_dir(&f.profile).unwrap().count(),
                2,
                "rodada {round}: sobrou temporário ou cópia de lado"
            );
            fs::remove_file(f.profile.join("CLAUDE.md")).unwrap();
            fs::remove_dir_all(f.profile.join("skills")).unwrap();
        }
        // O dono não é tocado.
        assert!(f.base.join("skills").is_dir());
        assert_eq!(
            fs::read_to_string(f.base.join("CLAUDE.md")).unwrap(),
            "do dono\n"
        );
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
