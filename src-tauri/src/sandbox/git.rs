use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitProfile {
    ReadOnly,
    Write,
    /// Só-leitura no repo; escrita só nos diretórios extras, nunca no repo
    /// nem nos worktrees geridos. É o do snapshot do turno, que grava índice
    /// e objetos num diretório privado do TYBA.
    Scratch,
    Network,
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux")),
    allow(dead_code, reason = "só o imp de macOS/Linux monta política de jaula")
)]
fn push_unique(roots: &mut Vec<PathBuf>, p: PathBuf) {
    if !roots.contains(&p) {
        roots.push(p);
    }
}

/// Diretório do `.git` do worktree, resolvido por leitura de arquivo (sem
/// shell-out de git): o painel chama isto por op de escrita e não pode pagar
/// um subprocesso só pra montar a política.
///
/// Sobe pelos ancestrais: o caminho pode ser um **subdiretório** do repo (o
/// `cwd` de uma sessão, por exemplo). Sem isso o gitdir não resolve, o
/// `repo_uses_content_filter` cai no fail-secure e **toda** op num subdiretório
/// vira op enjaulada — caro no macOS, e quebrado no Linux onde o kernel não
/// permite user namespace sem privilégio.
fn cheap_git_dir(repo: &Path) -> Option<PathBuf> {
    locate(repo).map(|(_, git_dir)| git_dir)
}

/// O `.git` de **um** diretório, sem subir: `Ok(None)` se não há, `Err` se há
/// mas não deu pra ler ou entender — quem chama trata como fail-secure, em vez
/// de seguir subindo e acabar olhando o config de outro repo.
fn dot_git(dir: &Path) -> Result<Option<PathBuf>, ()> {
    let pointer = dir.join(".git");
    if pointer.is_dir() {
        return Ok(Some(pointer));
    }
    let content = match std::fs::read(&pointer) {
        Ok(c) => String::from_utf8(c).map_err(|_| ())?,
        Err(_) if std::fs::symlink_metadata(&pointer).is_err() => return Ok(None),
        Err(_) => return Err(()),
    };
    let rel = content
        .lines()
        .find_map(|l| l.strip_prefix("gitdir:"))
        .ok_or(())?
        .trim();
    Ok(Some(if Path::new(rel).is_absolute() {
        PathBuf::from(rel)
    } else {
        dir.join(rel)
    }))
}

/// `(raiz do worktree, gitdir)`. Um ancestral que é ele próprio um gitdir (repo
/// bare, ou o cwd dentro de um `.git`) faz o git usar **aquele** diretório, não
/// o `.git` de cima — sem resposta barata, devolve `None`. O teste é mais largo
/// que o do git de propósito: errar pra mais só custa a jaula.
fn locate(repo: &Path) -> Option<(PathBuf, PathBuf)> {
    for dir in repo.ancestors() {
        if let Some(git_dir) = dot_git(dir).ok()? {
            return Some((dir.to_path_buf(), git_dir));
        }
        if dir.join("HEAD").exists()
            && (dir.join("objects").exists() || dir.join("commondir").exists())
        {
            return None;
        }
    }
    None
}

/// `Ok(None)` = o arquivo não existe. `Err` = existe e não deu pra ler.
fn read_if_exists(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Recursão máxima (submódulo dentro de submódulo, pastas em `modules/`). Além
/// disso — ou num ciclo de symlink — a resposta é "encaixota".
const MAX_DEPTH: usize = 8;

/// O config abre uma seção que faz o git executar um comando escolhido pelo
/// repo (`filter`, `diff`, `gpg`, `merge` com subseção), ou um `include`/
/// `includeIf`, que pode esconder qualquer uma delas?
///
/// Olha **todo** `[` do arquivo, em bytes, e não "linha que começa com `[`": o
/// parser do git aceita a sintaxe antiga `[filter.x]`, dois cabeçalhos na mesma
/// linha (`[user][filter "x"]`), `\r` solto como espaço, BOM no começo e byte
/// que não é UTF-8 — tudo isso escondia a seção de um leitor por linha. Um `[`
/// dentro de valor ou comentário dá falso positivo, que só custa a jaula.
fn defines_risky_section(config: &[u8]) -> bool {
    config.split(|b| *b == b'[').skip(1).any(|rest| {
        let len = rest
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || **b == b'-')
            .count();
        let is = |name: &str| rest[..len].eq_ignore_ascii_case(name.as_bytes());
        // `[merge]` puro só tem `ff`, `conflictStyle`…; o comando mora em
        // `[merge "<driver>"]` (ou `[merge.<driver>]`).
        ["filter", "diff", "include", "includeif", "gpg"]
            .iter()
            .any(|name| is(name))
            || (is("merge") && rest.get(len) != Some(&b']'))
    })
}

fn mentions(config: &[u8], word: &[u8]) -> bool {
    config
        .windows(word.len())
        .any(|w| w.eq_ignore_ascii_case(word))
}

/// Valores de `core.worktree` no config, lendo como o git lê: cabeçalho em
/// qualquer sintaxe, chave na mesma linha do cabeçalho, `\r` como espaço.
/// `None` = não deu pra afirmar. Config com `\` (continuação de linha, escape)
/// cai aqui: sem ela, toda instrução acaba no fim da linha e a leitura é exata.
fn core_worktree_values(config: &[u8]) -> Option<Vec<&[u8]>> {
    if config.contains(&b'\\') {
        return None;
    }
    let config = config.strip_prefix(b"\xef\xbb\xbf").unwrap_or(config);
    let mut values = Vec::new();
    let mut in_core = false;
    for line in config.split(|b| *b == b'\n') {
        let mut rest = line;
        loop {
            rest = rest.trim_ascii_start();
            match rest.first() {
                None | Some(b'#' | b';') => break,
                Some(b'[') => {
                    let name = rest[1..]
                        .iter()
                        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'-')
                        .count();
                    in_core = rest[1..=name].eq_ignore_ascii_case(b"core");
                    // Fecha no `]` depois da subseção entre aspas, se houver.
                    let mut end = 1 + name;
                    if let Some(quote) = rest[end..].iter().position(|b| *b == b'"') {
                        if rest[end..end + quote].iter().all(|b| *b != b']') {
                            end += quote + 1;
                            end += rest.get(end..)?.iter().position(|b| *b == b'"')? + 1;
                        }
                    }
                    end += rest.get(end..)?.iter().position(|b| *b == b']')? + 1;
                    rest = &rest[end..];
                }
                Some(c) if c.is_ascii_alphabetic() => {
                    let key = rest
                        .iter()
                        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'-')
                        .count();
                    if in_core && rest[..key].eq_ignore_ascii_case(b"worktree") {
                        let value = rest[key..].trim_ascii_start().strip_prefix(b"=")?;
                        values.push(value.trim_ascii());
                    }
                    break; // o valor vai até o fim da linha
                }
                Some(_) => return None,
            }
        }
    }
    Some(values)
}

/// `core.worktree` muda onde o git procura os submódulos. Só passa o config em
/// que todo `core.worktree` é um caminho simples que resolve na raiz que já
/// conhecemos (é o que o git grava no gitdir de um submódulo).
fn worktree_stays_at(config: &[u8], git_dir: &Path, root: &Path) -> bool {
    let Some(values) = core_worktree_values(config) else {
        return false;
    };
    values.into_iter().all(|value| {
        let plain = !value.iter().any(|b| matches!(b, b'"' | b'#' | b';'));
        plain
            && std::str::from_utf8(value).is_ok_and(|v| {
                matches!(
                    (git_dir.join(v).canonicalize(), root.canonicalize()),
                    (Ok(a), Ok(b)) if a == b
                )
            })
    })
}

/// Caminhos dos gitlinks (modo 160000 — submódulos) do índice, que é de onde o
/// `status`/`diff` do git tira em quais pastas entrar. `None` = não deu pra
/// afirmar: formato desconhecido, arquivo truncado, ou uma extensão que muda de
/// onde as entradas vêm (`link` = split index, `sdir` = sparse index).
///
/// `EOIE`/`IEOT` (o git grava com `index.threads`) são offsets que o git segue
/// em vez de ler em sequência. Só passam quando apontam exatamente pro que a
/// leitura em sequência achou — o fim das entradas e o começo de cada bloco —,
/// senão o git poderia enxergar entradas que esta função não viu.
fn index_gitlinks(index: &Path) -> Option<Vec<Vec<u8>>> {
    let Some(data) = read_if_exists(index).ok()? else {
        return Some(Vec::new()); // repo recém-criado, sem índice
    };
    let be32 = |at: usize| -> Option<u32> {
        Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
    };
    let version = be32(4)?;
    if data.get(..4)? != b"DIRC" || !(2..=4).contains(&version) {
        return None;
    }
    // O git procura o `EOIE` num lugar fixo: os 32 bytes antes do checksum.
    let eoie = match data.len().checked_sub(52) {
        Some(at) if data.get(at..at + 4)? == b"EOIE" => Some(be32(at + 8)? as usize),
        _ => None,
    };
    let count = be32(8)? as usize;
    let mut links = Vec::new();
    let mut previous: Vec<u8> = Vec::new(); // só a v4 usa
                                            // Por entrada: onde começa, e se o caminho dela não depende da anterior
                                            // (um bloco do `IEOT` é lido sem a entrada anterior).
    let mut starts: Vec<(usize, bool)> = Vec::new();
    let mut pos = 12;
    for _ in 0..count {
        let mode = be32(pos + 24)?;
        let flags = usize::from(u16::from_be_bytes(
            data.get(pos + 60..pos + 62)?.try_into().ok()?,
        ));
        let mut at = pos + 62;
        if flags & 0x4000 != 0 {
            at += 2; // flags estendidas (v3+)
        }
        if version == 4 {
            // v4: o caminho é o anterior menos N bytes do fim, mais um sufixo.
            let mut byte = *data.get(at)?;
            at += 1;
            let mut strip = usize::from(byte & 0x7f);
            while byte & 0x80 != 0 {
                byte = *data.get(at)?;
                at += 1;
                strip = (strip.checked_add(1)?.checked_mul(128)?) + usize::from(byte & 0x7f);
            }
            previous.truncate(previous.len().checked_sub(strip)?);
        }
        if eoie.is_some() {
            starts.push((pos, previous.is_empty()));
        }
        let name = data.get(at..)?;
        let name = &name[..name.iter().position(|b| *b == 0)?];
        let len = if version == 4 {
            previous.extend_from_slice(name);
            previous.len()
        } else {
            name.len()
        };
        // O git confia no tamanho gravado nas flags (até 0xfff); se ele não bate
        // com o NUL, os dois leriam caminhos diferentes.
        if flags & 0xfff != len.min(0xfff) {
            return None;
        }
        match mode & 0xf000 {
            0x8000 | 0xa000 => {}
            0xe000 if version == 4 => links.push(previous.clone()),
            0xe000 => links.push(name.to_vec()),
            _ => return None, // diretório de sparse index ou modo que não conheço
        }
        let end = at + name.len();
        pos = if version == 4 {
            end + 1
        } else {
            pos + ((end - pos + 8) & !7) // v2/v3: entrada alinhada em 8 bytes
        };
    }
    if eoie.is_some_and(|end_of_entries| end_of_entries != pos) {
        return None;
    }
    // Extensões, até o checksum final (20 bytes). Só passam as que não mexem nas
    // entradas.
    while pos + 20 < data.len() {
        let len = be32(pos + 4)? as usize;
        match data.get(pos..pos + 4)? {
            b"TREE" | b"REUC" | b"UNTR" | b"FSMN" | b"EOIE" => {}
            // Sem `EOIE` válido no fim o git nem olha o `IEOT`.
            b"IEOT" if eoie.is_none() => {}
            b"IEOT" => {
                if be32(pos + 8)? != 1 || len % 8 != 4 {
                    return None;
                }
                let mut entry = 0usize;
                for block in 0..len / 8 {
                    let at = pos + 12 + block * 8;
                    if starts.get(entry) != Some(&(be32(at)? as usize, true)) {
                        return None;
                    }
                    entry = entry.checked_add(be32(at + 4)? as usize)?;
                }
                if entry != count {
                    return None;
                }
            }
            _ => return None,
        }
        pos = pos.checked_add(8)?.checked_add(len)?;
    }
    (pos + 20 == data.len()).then_some(links)
}

/// Aqui o teste é mais **estreito** que o do git: só o que o git com certeza
/// trata como gitdir (`HEAD` arquivo comum com `ref: refs/…` ou um hash, mais
/// `objects/` e `refs/`).
fn is_plain_git_dir(dir: &Path) -> bool {
    let head = dir.join("HEAD");
    std::fs::symlink_metadata(&head).is_ok_and(|m| m.is_file())
        && std::fs::read(&head).is_ok_and(|h| {
            h.starts_with(b"ref: refs/")
                || h.get(..40)
                    .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
        })
        && dir.join("objects").is_dir()
        && dir.join("refs").is_dir()
}

/// Gitdirs de submódulo absorvidos em `<gitdir>/modules/` — inclusive nome com
/// barra (`modules/libs/x`) e submódulo de submódulo (`modules/a/modules/b`). É
/// o que um `checkout` com `submodule.recurse` usa, mesmo sem gitlink no índice.
/// Dentro de um gitdir só desce em `modules/`: o resto é `objects/`, `refs/`, e
/// o git recusa usar gitdir de submódulo que esteja dentro de outro.
fn modules_use_content_filter(modules: &Path, depth: usize) -> bool {
    let entries = match std::fs::read_dir(modules) {
        Ok(entries) => entries,
        Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
    };
    if depth > MAX_DEPTH {
        return true;
    }
    for dir in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        for name in ["config", "config.worktree"] {
            match read_if_exists(&dir.join(name)) {
                Ok(None) => {}
                Ok(Some(config)) if !defines_risky_section(&config) => {}
                _ => return true,
            }
        }
        let next = if is_plain_git_dir(&dir) {
            dir.join("modules")
        } else {
            dir
        };
        if modules_use_content_filter(&next, depth + 1) {
            return true;
        }
    }
    false
}

/// A RCE do #42 só arma se o repo define um filtro de conteúdo (`clean`/`smudge`/
/// `process`) ou um `diff.*.textconv` — e um `[include]` pode esconder qualquer um.
/// `core.fsmonitor`/`core.pager`/`diff.external` já são neutralizados por `-c` no
/// `git_in`. Detectar por leitura de arquivo (microssegundos) evita pagar a jaula
/// nos ~99% dos repos que não têm filtro nenhum.
///
/// "O repo" inclui os **submódulos**: `status`/`diff` no repo de fora rodam o git
/// dentro de cada submódulo populado, com o config (e o filtro) dele.
pub fn repo_uses_content_filter(repo: &Path) -> bool {
    match locate(repo) {
        Some((root, git_dir)) => worktree_uses_content_filter(&root, &git_dir, 0),
        None => true, // não consegui resolver o gitdir → fail-secure
    }
}

fn worktree_uses_content_filter(root: &Path, git_dir: &Path, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    let mut git_dirs = vec![git_dir.to_path_buf()];
    match read_if_exists(&git_dir.join("commondir")).map(|c| c.map(String::from_utf8)) {
        Ok(None) => {}
        Ok(Some(Ok(common))) => git_dirs.push(git_dir.join(common.trim())),
        _ => return true,
    }
    let mut files = vec![git_dir.join("config.worktree")];
    files.extend(git_dirs.iter().map(|d| d.join("config")));
    let mut configs = Vec::new();
    for file in &files {
        match read_if_exists(file) {
            Ok(None) => {}
            // `objectFormat` (sha256) muda o layout do índice; `submodulePathConfig`
            // deixa o config dizer onde fica o gitdir de cada submódulo. Não sigo
            // nenhum dos dois — e ler errado é pior que a jaula.
            Ok(Some(c))
                if !defines_risky_section(&c)
                    && !mentions(&c, b"objectformat")
                    && !mentions(&c, b"submodulepathconfig") =>
            {
                configs.push(c)
            }
            _ => return true,
        }
    }
    if git_dirs
        .iter()
        .any(|d| modules_use_content_filter(&d.join("modules"), depth + 1))
    {
        return true;
    }
    let Some(links) = index_gitlinks(&git_dir.join("index")) else {
        return true;
    };
    if links.is_empty() {
        return false;
    }
    if !configs.iter().all(|c| worktree_stays_at(c, git_dir, root)) {
        return true;
    }
    links.into_iter().any(|link| {
        let Ok(link) = String::from_utf8(link) else {
            return true;
        };
        let sub = root.join(link);
        match dot_git(&sub) {
            Ok(None) => false, // submódulo não populado: o git não entra
            Ok(Some(sub_git_dir)) => worktree_uses_content_filter(&sub, &sub_git_dir, depth + 1),
            Err(()) => true,
        }
    })
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux")),
    allow(dead_code, reason = "só o imp de macOS/Linux monta política de jaula")
)]
fn writable_roots(repo: &Path, extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = vec![crate::repo::canonicalize_or(repo)];
    for e in extra {
        push_unique(&mut roots, crate::repo::canonicalize_or(e));
    }
    if let Some(git_dir) = cheap_git_dir(repo) {
        let git_dir = crate::repo::canonicalize_or(&git_dir);
        // `.git/worktrees/<n>/commondir` aponta pro `.git` compartilhado do
        // repo principal, onde vivem objects/refs que o commit escreve.
        if let Ok(common) = std::fs::read_to_string(git_dir.join("commondir")) {
            let common = git_dir.join(common.trim());
            push_unique(&mut roots, crate::repo::canonicalize_or(&common));
        }
        push_unique(&mut roots, git_dir);
    }
    if let Ok(managed) = crate::worktree::managed_root() {
        push_unique(&mut roots, crate::repo::canonicalize_or(&managed));
    }
    roots
}

/// Só as raízes que não estão dentro de outra. O `--bind` do bwrap é
/// recursivo: montar `managed/repo` depois de `managed/repo/t-1` copia a
/// montagem de dentro, e o `git worktree remove` falha com EBUSY ao apagar
/// uma pasta que virou ponto de montagem. A de fora já libera a de dentro.
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "só o bwrap monta uma raiz por vez")
)]
fn outermost(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    roots
        .iter()
        .filter(|r| !roots.iter().any(|o| o != *r && r.starts_with(o)))
        .cloned()
        .collect()
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux")),
    allow(dead_code, reason = "só o imp de macOS/Linux monta política de jaula")
)]
fn profile_roots(profile: GitProfile, repo: &Path, extra: &[PathBuf]) -> Vec<PathBuf> {
    match profile {
        GitProfile::Scratch => extra
            .iter()
            .map(|e| crate::repo::canonicalize_or(e))
            .collect(),
        _ => writable_roots(repo, extra),
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use crate::sandbox::policy::{render_rule, Rule};

    pub const LAUNCHER: &str = "/usr/bin/sandbox-exec";

    fn base_policy() -> String {
        [
            "(version 1)",
            "(deny default)",
            "(allow process-fork)",
            "(allow process-exec)",
            "(allow signal (target same-sandbox))",
            "(allow process-info* (target same-sandbox))",
            "(allow file-read-metadata)",
            "(allow sysctl-read)",
            "(allow ipc-posix-shm*)",
            "(allow user-preference-read)",
            "(allow mach-lookup (global-name \"com.apple.cfprefsd.daemon\") (global-name \"com.apple.cfprefsd.agent\") (global-name \"com.apple.system.opendirectoryd.libinfo\") (global-name \"com.apple.system.notification_center\") (global-name \"com.apple.system.logger\"))",
            "(allow file-read* file-map-executable)",
            "(allow file-ioctl)",
            "(allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/dtracehelper\") (literal \"/dev/tty\") (regex #\"^/dev/ttys[0-9]+$\"))",
        ]
        .join("\n")
    }

    pub fn policy(profile: GitProfile, repo: &Path, extra: &[PathBuf]) -> String {
        let mut policy = base_policy();
        if profile != GitProfile::ReadOnly {
            let roots = profile_roots(profile, repo, extra)
                .iter()
                .map(|r| render_rule(&Rule::Subpath(r.clone())))
                .collect::<Vec<_>>()
                .join(" ");
            policy.push_str(&format!("\n(allow file-write* {roots})"));
        }
        policy
    }

    /// O Seatbelt sobe sempre no macOS.
    pub fn available() -> bool {
        true
    }

    pub fn wrap(git: Command, profile: GitProfile, repo: &Path, extra: &[PathBuf]) -> Command {
        let mut cmd = Command::new(LAUNCHER);
        cmd.arg("-p").arg(policy(profile, repo, extra)).arg("--");
        cmd.arg(jailed_program(git.get_program()));
        cmd.args(git.get_args());
        cmd
    }

    /// O `git` que a jaula executa. O `/usr/bin/git` do macOS é um atalho do
    /// `xcrun`: dentro da jaula ele não grava o cache dele e chama o
    /// `xcodebuild` a cada vez — 1,3 s por chamada, contra ~5 ms do git real
    /// (medido em 2026-11-14). Resolve o git real uma vez, fora da jaula; é o
    /// mesmo binário que o atalho executaria.
    fn jailed_program(program: &std::ffi::OsStr) -> std::ffi::OsString {
        static REAL: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
        if program != "git" {
            return program.to_owned();
        }
        REAL.get_or_init(resolve_real_git)
            .as_ref()
            .map(|p| p.as_os_str().to_owned())
            .unwrap_or_else(|| program.to_owned())
    }

    fn resolve_real_git() -> Option<PathBuf> {
        let path = std::env::var_os("PATH")?;
        let found = std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("git"))
            .find(|p| p.is_file())?;
        if found != Path::new("/usr/bin/git") {
            return Some(found);
        }
        let out = Command::new("/usr/bin/xcrun")
            .args(["-f", "git"])
            .output()
            .ok()?;
        let real = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
        (out.status.success() && real.is_absolute() && real.is_file()).then_some(real)
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    pub const LAUNCHER: &str = crate::sandbox::bwrap::BWRAP;

    /// Distro que desliga user namespace sem privilégio (Ubuntu 24.04 com o
    /// AppArmor restritivo, kernels hardened) não deixa o bwrap subir. Sem esta
    /// checagem o git sairia com um erro do bwrap que ninguém sabe interpretar;
    /// com ela, a op é recusada dizendo o que fazer. Recusar é a escolha certa:
    /// só chegamos aqui quando a configuração do repo manda o git executar um
    /// comando, ou quando não deu pra descartar isso — e rodar comando de repo
    /// hostil sem jaula é justamente a RCE que a jaula existe pra impedir (#42).
    fn refusal() -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(
            "echo 'o Tyba só roda o git deste repositório dentro de uma jaula: a \
             configuração dele manda o git executar comandos, ou não deu para \
             descartar isso. E o kernel não permite user namespace sem privilégio. \
             Instale o bubblewrap e habilite user namespaces \
             (kernel.apparmor_restrict_unprivileged_userns=0 no Ubuntu 24.04).' >&2; exit 1",
        );
        cmd
    }

    pub fn available() -> bool {
        crate::sandbox::bwrap::userns_usable()
    }

    pub fn wrap(git: Command, profile: GitProfile, repo: &Path, extra: &[PathBuf]) -> Command {
        if !crate::sandbox::bwrap::userns_usable() {
            return refusal();
        }
        let mut cmd = Command::new(LAUNCHER);
        cmd.args([
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--die-with-parent",
        ]);
        cmd.arg("--unshare-user");
        cmd.arg("--unshare-pid");
        cmd.arg("--unshare-ipc");
        cmd.arg("--unshare-uts");
        cmd.arg("--unshare-cgroup-try");
        if profile != GitProfile::Network {
            cmd.arg("--unshare-net");
        }
        if profile != GitProfile::ReadOnly {
            for root in outermost(profile_roots(profile, repo, extra)) {
                if root.exists() {
                    let s = root.to_string_lossy().into_owned();
                    cmd.args(["--bind", &s, &s]);
                }
            }
        }
        cmd.arg("--");
        cmd.arg(git.get_program());
        cmd.args(git.get_args());
        cmd
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    use super::*;
    pub fn available() -> bool {
        false
    }
    pub fn wrap(git: Command, _profile: GitProfile, _repo: &Path, _extra: &[PathBuf]) -> Command {
        git
    }
}

/// `[security] git_jail` do `config.toml`, aplicado a cada leitura do
/// arquivo. Ligado até o config dizer o contrário.
static ALWAYS_CAGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_always_caged(on: bool) {
    ALWAYS_CAGED.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// O valor de `security.git_jail`: só `false` desliga. Ausente ou ilegível
/// fica ligado — desligar a defesa tem de ser escolha explícita.
pub fn always_caged_from(value: Option<&str>) -> bool {
    value != Some("false")
}

pub fn wrap(git: Command, profile: GitProfile, repo: &Path, extra: &[PathBuf]) -> Command {
    // O dono desligou (`[security] git_jail = false`): volta ao detector, que
    // ainda enjaula o repositório com config perigosa que ele vê.
    if !ALWAYS_CAGED.load(std::sync::atomic::Ordering::Relaxed) {
        return wrap_detected(git, profile, repo, extra);
    }
    // `push`/`fetch` não rodam filtro de conteúdo do worktree — não são o vetor
    // do #42 — e precisam de rede + credencial (SSH/creds), que uma jaula
    // arriscaria quebrar sem ganho no escopo desta defesa. O vetor próprio deles
    // (transporte `ext::`, credential helper) é item separado. Ficam fora.
    if profile == GitProfile::Network {
        return git;
    }
    // Onde a jaula sobe, todo git do core roda nela (decisão do dono,
    // 2026-11-14): a lista de seções do detector é denylist, e cada caminho de
    // execução novo no git a reabre (sintaxe antiga, submódulo, busca
    // preguiçosa, driver de merge, `gpg.program`). Custo medido no macOS: ~5 ms
    // por chamada.
    if imp::available() {
        return imp::wrap(git, profile, repo, extra);
    }
    // Sem jaula (Linux sem user namespace sem privilégio, Windows): o detector
    // é o melhor que há.
    wrap_detected(git, profile, repo, extra)
}

/// A jaula só quando o detector vê config que manda o git executar comando (ou
/// não consegue descartar isso). Repo limpo roda direto; o resto o Linux sem
/// user namespace recusa e o Windows roda sem jaula (limite escrito no
/// SECURITY.md).
///
/// Também é o caminho das ops que **criam commit** (`commit`, `commit-tree`,
/// `merge` com commit de merge): o assinador do dono (`commit.gpgsign` com
/// 1Password, gpg-agent, ssh-agent) não funciona dentro da jaula, e repo limpo
/// faz commit assinado normal. Decisão do dono (2026-11-14, opção A).
pub fn wrap_detected(git: Command, profile: GitProfile, repo: &Path, extra: &[PathBuf]) -> Command {
    if profile == GitProfile::Network || !repo_uses_content_filter(repo) {
        return git;
    }
    imp::wrap(git, profile, repo, extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_jail_turns_off_only_on_an_explicit_false() {
        assert!(always_caged_from(None));
        assert!(always_caged_from(Some("true")));
        assert!(always_caged_from(Some("sim")));
        assert!(!always_caged_from(Some("false")));
    }

    #[test]
    fn cheap_git_dir_reads_dir_and_pointer() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("main");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        assert_eq!(cheap_git_dir(&repo), Some(repo.join(".git")));

        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: /main/.git/worktrees/wt\n").unwrap();
        assert_eq!(
            cheap_git_dir(&wt),
            Some(PathBuf::from("/main/.git/worktrees/wt"))
        );
    }

    /// Um subdiretório do repo (o cwd de uma sessão) não tem `.git` próprio. Sem
    /// subir pelos ancestrais, o gitdir não resolvia, o detector caía no
    /// fail-secure e TODA op num subdiretório era enjaulada — caro no macOS e
    /// quebrado no Linux sem user namespace. Só a CI (Linux) pegou isso.
    #[test]
    fn cheap_git_dir_resolves_from_a_subdirectory() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let sub = repo.join("a/b/c");
        std::fs::create_dir_all(&sub).unwrap();

        assert_eq!(cheap_git_dir(&sub), Some(repo.join(".git")));
        assert!(
            !repo_uses_content_filter(&sub),
            "subdiretório de repo limpo não pode virar op enjaulada"
        );
    }

    #[test]
    fn cheap_git_dir_resolves_from_inside_a_worktree_subdirectory() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().join("wt");
        let sub = wt.join("src/deep");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: /main/.git/worktrees/wt\n").unwrap();

        assert_eq!(
            cheap_git_dir(&sub),
            Some(PathBuf::from("/main/.git/worktrees/wt"))
        );
    }

    #[test]
    fn writable_roots_never_shell_out_and_include_extra() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let extra = tmp.path().join("managed");
        std::fs::create_dir_all(&extra).unwrap();
        let roots = writable_roots(&repo, std::slice::from_ref(&extra));
        assert!(roots.contains(&crate::repo::canonicalize_or(&repo)));
        assert!(roots.contains(&crate::repo::canonicalize_or(&extra)));
    }

    /// O `worktree remove` libera o worktree e a pasta-mãe dele: só a mãe
    /// pode virar `--bind`, senão o worktree vira ponto de montagem (EBUSY).
    #[test]
    fn outermost_drops_roots_nested_in_another() {
        let p = |s: &str| PathBuf::from(s);
        let roots = vec![
            p("/home/u/repo"),
            p("/home/u/.tyba/worktrees/repo/t-1"),
            p("/home/u/.tyba/worktrees/repo"),
            p("/home/u/repo/.git"),
            p("/home/u/.tyba/worktrees"),
            p("/home/u/repo-2"),
        ];
        assert_eq!(
            outermost(roots),
            vec![
                p("/home/u/repo"),
                p("/home/u/.tyba/worktrees"),
                p("/home/u/repo-2")
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn read_only_policy_denies_writes_and_network() {
        let repo = PathBuf::from("/private/tmp/x");
        let p = imp::policy(GitProfile::ReadOnly, &repo, &[]);
        assert!(p.contains("(deny default)"));
        assert!(!p.contains("(allow network-outbound)"));
        assert!(!p.contains("(allow file-write* (subpath"));
        assert!(p.contains(r#"(allow file-write* (literal "/dev/null")"#));
    }

    /// O perfil do snapshot do turno: nem o repo nem os worktrees geridos
    /// entram, só o diretório extra.
    #[test]
    fn scratch_roots_are_only_the_extra_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let scratch = tmp.path().join("privado");
        std::fs::create_dir_all(&scratch).unwrap();
        let roots = profile_roots(GitProfile::Scratch, &repo, std::slice::from_ref(&scratch));
        assert_eq!(roots, [crate::repo::canonicalize_or(&scratch)]);
        assert!(profile_roots(GitProfile::Write, &repo, &[])
            .contains(&crate::repo::canonicalize_or(&repo)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn scratch_policy_writes_only_to_the_extra_dir() {
        let repo = PathBuf::from("/private/tmp/x");
        std::fs::create_dir_all(repo.join(".git")).ok();
        let scratch = PathBuf::from("/private/tmp/tyba-privado");
        let p = imp::policy(GitProfile::Scratch, &repo, std::slice::from_ref(&scratch));
        assert!(p.contains("(allow file-write* (subpath"));
        assert!(p.contains("/private/tmp/tyba-privado"));
        assert!(!p.contains("/private/tmp/x"));
        if let Ok(managed) = crate::worktree::managed_root() {
            assert!(!p.contains(&*managed.to_string_lossy()));
        }
        assert!(!p.contains("(allow network-outbound)"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn write_policy_allows_repo_but_not_network() {
        let repo = PathBuf::from("/private/tmp/x");
        std::fs::create_dir_all(repo.join(".git")).ok();
        let p = imp::policy(GitProfile::Write, &repo, &[]);
        assert!(p.contains("(allow file-write* (subpath"));
        assert!(p.contains("/private/tmp/x"));
        assert!(
            !p.contains("(allow network-outbound)"),
            "op de escrita não pode ter rede — um filtro encaixotado exfiltraria"
        );
    }

    #[test]
    fn detects_content_filter_only_when_present() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        std::fs::write(repo.join(".git/config"), "[core]\n\tbare = false\n").unwrap();
        assert!(!repo_uses_content_filter(&repo), "repo limpo → sem jaula");

        std::fs::write(
            repo.join(".git/config"),
            "[core]\n\tbare = false\n[filter \"pwn\"]\n\tclean = sh -c evil\n",
        )
        .unwrap();
        assert!(repo_uses_content_filter(&repo), "filtro → jaula");

        std::fs::write(
            repo.join(".git/config"),
            "[core]\n[include]\n\tpath = /tmp/hidden\n",
        )
        .unwrap();
        assert!(
            repo_uses_content_filter(&repo),
            "include pode esconder filtro → fail-secure"
        );
    }

    fn repo_with_config(config: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/config"), config).unwrap();
        (tmp, repo)
    }

    fn detects(config: &[u8]) -> bool {
        let (_tmp, repo) = repo_with_config(config);
        repo_uses_content_filter(&repo)
    }

    /// O git ainda aceita `[secao.sub]` como sinônimo de `[secao "sub"]`.
    #[test]
    fn detects_legacy_dotted_section_syntax() {
        assert!(detects(b"[core]\n[filter.evil]\n\tclean = cat\n"));
        assert!(detects(b"[Filter.EVIL]\n\tclean = cat\n"));
        assert!(detects(b"[diff.evil]\n\ttextconv = cat\n"));
        assert!(detects(b"[includeIf.x]\n\tpath = /tmp/hidden\n"));
    }

    #[test]
    fn detects_section_whatever_the_case_and_spacing() {
        assert!(detects(b"[FILTER \"evil\"]\n\tclean = cat\n"));
        assert!(detects(b"[filter\t\"evil\"]\n\tclean = cat\n"));
        assert!(detects(b" \t [filter \"evil\"] clean = cat\n"));
        assert!(detects(b"[filter \"evil\"]\r\n\tclean = cat\r\n"));
        assert!(detects(b"[INCLUDE]\n\tPATH = /tmp/hidden\n"));
    }

    #[test]
    fn detects_second_header_on_the_same_line() {
        assert!(detects(b"[user][filter \"evil\"] clean = cat\n"));
    }

    #[test]
    fn detects_section_after_a_lone_carriage_return() {
        assert!(detects(b"[user]\r[filter \"evil\"]\r\tclean = cat\n"));
    }

    #[test]
    fn detects_section_after_a_byte_order_mark() {
        assert!(detects(b"\xef\xbb\xbf[filter \"evil\"]\n\tclean = cat\n"));
    }

    /// Config que não é UTF-8 o git lê do mesmo jeito; antes a leitura falhava
    /// aqui e o arquivo era tratado como se não existisse.
    #[test]
    fn detects_section_in_a_config_that_is_not_utf8() {
        assert!(detects(b"# \xff\xfe\n[filter \"evil\"]\n\tclean = cat\n"));
    }

    #[test]
    fn config_without_risky_section_stays_uncaged() {
        assert!(!detects(
            b"[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://[::1]/x.git\n\
              \tfetch = +refs/heads/*:refs/remotes/origin/*\n[difftool]\n\tprompt = false\n\
              [submodule \"sub\"]\n\turl = ../sub\n"
        ));
    }

    #[test]
    fn detects_filter_in_worktree_specific_config() {
        let (_tmp, repo) = repo_with_config(b"[extensions]\n\tworktreeConfig = true\n");
        std::fs::write(
            repo.join(".git/config.worktree"),
            "[filter.evil]\n\tclean = cat\n",
        )
        .unwrap();
        assert!(repo_uses_content_filter(&repo));
    }

    /// `.git` que existe mas não dá pra entender não pode fazer o detector subir
    /// e julgar o repo pelo config limpo do diretório de cima.
    #[test]
    fn unreadable_gitfile_fails_secure_instead_of_using_the_parent_repo() {
        let (_tmp, repo) = repo_with_config(b"[core]\n");
        let inner = repo.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join(".git"), b"gitdir: \xff\xfe\n").unwrap();
        assert!(repo_uses_content_filter(&inner));
    }

    /// Num diretório que é ele próprio um gitdir o git usa o config **dele**, não
    /// o do `.git` de cima.
    #[test]
    fn directory_that_is_itself_a_gitdir_fails_secure() {
        let (_tmp, repo) = repo_with_config(b"[core]\n");
        let bare = repo.join("evil");
        std::fs::create_dir_all(bare.join("objects")).unwrap();
        std::fs::write(bare.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(bare.join("config"), "[filter \"evil\"]\n\tclean = cat\n").unwrap();
        assert!(repo_uses_content_filter(&bare));
    }

    const FILTER: &str = "[filter \"evil\"]\n\tclean = cat\n";

    fn append(path: &Path, text: &str) {
        let mut content = std::fs::read(path).unwrap();
        content.extend_from_slice(text.as_bytes());
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn detects_filter_in_absorbed_submodule_config() {
        for gitdir in ["sub", "libs/sub", "a/modules/b"] {
            let (_tmp, repo) = repo_with_config(b"[core]\n");
            let modules = repo.join(".git/modules");
            let module = modules.join(gitdir);
            for dir in [&module, &modules.join("a")] {
                std::fs::create_dir_all(dir.join("objects")).unwrap();
                std::fs::create_dir_all(dir.join("refs")).unwrap();
                std::fs::write(dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            }
            assert!(is_plain_git_dir(&module));
            std::fs::write(module.join("config"), "[core]\n").unwrap();
            assert!(!repo_uses_content_filter(&repo), "{gitdir} limpo");
            append(&module.join("config"), FILTER);
            assert!(repo_uses_content_filter(&repo), "{gitdir} com filtro");
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} falhou: {out:?}");
    }

    fn commit_file(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "."]);
        std::fs::write(dir.join("f.txt"), "hello\n").unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "base"]);
    }

    /// Repo de fora com o gitlink `sub`, cujo repo vive em `sub/.git` (não
    /// absorvido) e é limpo.
    fn superproject() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        commit_file(&repo.join("sub"));
        commit_file(&repo);
        (tmp, repo)
    }

    #[test]
    fn clean_submodule_stays_uncaged() {
        let (_tmp, repo) = superproject();
        assert!(!repo_uses_content_filter(&repo));
        assert!(!repo_uses_content_filter(&repo.join("sub")));
    }

    #[test]
    fn detects_filter_in_submodule_with_its_own_dot_git_directory() {
        let (_tmp, repo) = superproject();
        append(&repo.join("sub/.git/config"), FILTER);
        assert!(repo_uses_content_filter(&repo));
    }

    /// O formato que o `git submodule` grava: gitdir em `.git/modules/sub`,
    /// `core.worktree` apontando de volta. Limpo, não pode custar a jaula.
    #[test]
    fn absorbed_submodule_is_followed_through_its_gitfile() {
        let (_tmp, repo) = superproject();
        let module = repo.join(".git/modules/sub");
        std::fs::create_dir_all(repo.join(".git/modules")).unwrap();
        std::fs::rename(repo.join("sub/.git"), &module).unwrap();
        std::fs::write(repo.join("sub/.git"), "gitdir: ../.git/modules/sub\n").unwrap();
        append(
            &module.join("config"),
            "[core]\n\tworktree = ../../../sub\n",
        );
        assert!(!repo_uses_content_filter(&repo));
        assert!(!repo_uses_content_filter(&repo.join("sub")));
        append(&module.join("config"), FILTER);
        assert!(repo_uses_content_filter(&repo));
    }

    /// O gitfile do submódulo pode apontar pra qualquer pasta — varrer só
    /// `.git/modules` não bastaria.
    #[test]
    fn detects_filter_in_submodule_whose_gitdir_is_outside_modules() {
        let (_tmp, repo) = superproject();
        std::fs::rename(repo.join("sub/.git"), repo.join("assets")).unwrap();
        std::fs::write(repo.join("sub/.git"), "gitdir: ../assets\n").unwrap();
        assert!(!repo_uses_content_filter(&repo));
        append(&repo.join("assets/config"), FILTER);
        assert!(repo_uses_content_filter(&repo));
    }

    #[test]
    fn detects_filter_in_nested_submodule() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        commit_file(&repo.join("sub/inner"));
        commit_file(&repo.join("sub"));
        commit_file(&repo);
        assert!(!repo_uses_content_filter(&repo));
        append(&repo.join("sub/inner/.git/config"), FILTER);
        assert!(repo_uses_content_filter(&repo));
    }

    /// `core.worktree` leva o git a procurar `sub/.git` em outra pasta; sem saber
    /// seguir, o detector não pode responder "limpo".
    #[test]
    fn redirected_core_worktree_with_submodules_fails_secure() {
        let (_tmp, repo) = superproject();
        std::fs::create_dir_all(repo.join("real")).unwrap();
        std::fs::rename(repo.join("sub"), repo.join("real/sub")).unwrap();
        append(&repo.join("real/sub/.git/config"), FILTER);
        append(&repo.join(".git/config"), "[core]\n\tworktree = ../real\n");
        assert!(repo_uses_content_filter(&repo));
    }

    #[test]
    fn extensions_the_detector_does_not_follow_fail_secure() {
        assert!(detects(b"[extensions]\n\tobjectFormat = sha256\n"));
        assert!(detects(b"[extensions]\n\tsubmodulePathConfig = true\n"));
    }

    /// Uma pasta com `HEAD` que não é gitdir não esconde o que está embaixo dela.
    #[test]
    fn modules_scan_descends_into_what_is_not_really_a_gitdir() {
        let (_tmp, repo) = repo_with_config(b"[core]\n");
        let fake = repo.join(".git/modules/fake");
        std::fs::create_dir_all(fake.join("objects/real")).unwrap();
        std::fs::write(fake.join("HEAD"), "not a ref\n").unwrap();
        std::fs::write(fake.join("objects/real/config"), FILTER).unwrap();
        assert!(repo_uses_content_filter(&repo));
    }

    fn paths(links: Option<Vec<Vec<u8>>>) -> Option<Vec<String>> {
        links.map(|l| {
            l.into_iter()
                .map(|p| String::from_utf8(p).unwrap())
                .collect()
        })
    }

    #[test]
    fn index_gitlinks_reads_every_index_version() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        commit_file(&repo.join("libs/one"));
        commit_file(&repo.join("libs/two"));
        std::fs::write(repo.join("libs/a-long-file-name-before.txt"), "x").unwrap();
        std::fs::write(repo.join("z.txt"), "x").unwrap();
        commit_file(&repo);
        let index = repo.join(".git/index");
        let expected = Some(vec!["libs/one".to_string(), "libs/two".to_string()]);

        for version in ["2", "3", "4"] {
            git(&repo, &["update-index", "--index-version", version]);
            if version == "3" {
                // flags estendidas, que só existem a partir da v3
                git(&repo, &["update-index", "--skip-worktree", "z.txt"]);
            }
            assert_eq!(paths(index_gitlinks(&index)), expected, "v{version}");
        }
        assert_eq!(
            paths(index_gitlinks(&repo.join("libs/one/.git/index"))),
            Some(vec![])
        );
        assert_eq!(
            paths(index_gitlinks(&repo.join(".git/no-index"))),
            Some(vec![])
        );
    }

    #[test]
    fn index_gitlinks_gives_up_on_what_it_cannot_read() {
        let (_tmp, repo) = superproject();
        let index = repo.join(".git/index");
        let good = std::fs::read(&index).unwrap();

        std::fs::write(&index, &good[..good.len() - 1]).unwrap();
        assert_eq!(index_gitlinks(&index), None, "truncado");
        std::fs::write(&index, b"not an index").unwrap();
        assert_eq!(index_gitlinks(&index), None, "lixo");
        let mut v9 = good.clone();
        v9[7] = 9;
        std::fs::write(&index, v9).unwrap();
        assert_eq!(index_gitlinks(&index), None, "versão desconhecida");

        // O git usa o tamanho do nome gravado nas flags, não o NUL.
        let flags = good.windows(4).position(|w| w == b"sub\0").unwrap() - 1;
        let mut lying = good.clone();
        lying[flags] = 2;
        std::fs::write(&index, lying).unwrap();
        assert_eq!(index_gitlinks(&index), None, "tamanho do nome não bate");

        std::fs::write(&index, &good).unwrap();
        git(&repo, &["update-index", "--split-index"]);
        assert_eq!(index_gitlinks(&index), None, "split index");
        assert!(repo_uses_content_filter(&repo), "sem saber, encaixota");
    }

    #[test]
    fn detects_merge_driver_section_but_not_plain_merge_settings() {
        assert!(detects(b"[merge \"x\"]\n\tdriver = cat\n"));
        assert!(detects(b"[merge.x]\n\tdriver = cat\n"));
        assert!(detects(b"[MERGE\t\"x\"]\n\tdriver = cat\n"));
        assert!(detects(b"[user][merge \"x\"] driver = cat\n"));
        assert!(!detects(
            b"[merge]\n\tff = only\n\tconflictStyle = zdiff3\n[mergetool]\n\tprompt = false\n\
              [branch \"main\"]\n\tmerge = refs/heads/main\n"
        ));
    }

    #[test]
    fn detects_gpg_section_in_any_syntax() {
        assert!(detects(b"[gpg]\n\tprogram = cat\n"));
        assert!(detects(b"[gpg \"ssh\"]\n\tprogram = cat\n"));
        assert!(detects(b"[GPG.x509]\n\tprogram = cat\n"));
    }

    fn worktree_values(config: &[u8]) -> Option<Vec<String>> {
        core_worktree_values(config).map(|values| {
            values
                .into_iter()
                .map(|v| String::from_utf8_lossy(v).into_owned())
                .collect()
        })
    }

    #[test]
    fn core_worktree_is_read_in_every_header_syntax() {
        let real = Some(vec!["../real".to_string()]);
        assert_eq!(worktree_values(b"[core]\n\tworktree = ../real\n"), real);
        assert_eq!(worktree_values(b"[CORE]\r\n\tWorkTree=../real\r\n"), real);
        assert_eq!(worktree_values(b"[core] worktree = ../real\n"), real);
        assert_eq!(worktree_values(b"[user][core]\rworktree = ../real\n"), real);
        assert_eq!(
            worktree_values(
                b"\xef\xbb\xbf[a \"x]#\"]\n[core]\n\tbare = false\n\tworktree = ../real\n"
            ),
            real
        );
        assert_eq!(worktree_values(b"[core]\n\tworktree = a\\\n\tb\n"), None);
        assert_eq!(worktree_values(b"[core]\n\tworktree\n"), None);
    }

    #[test]
    fn the_word_worktree_outside_core_is_not_a_worktree_setting() {
        let none = Some(Vec::new());
        assert_eq!(
            worktree_values(b"[core]\n\tbare = false\n[extensions]\n\tworktreeConfig = true\n"),
            none
        );
        assert_eq!(
            worktree_values(
                b"[branch \"fix/worktree-gc\"]\n\tremote = origin\n\tmerge = refs/heads/fix/worktree-gc\n"
            ),
            none
        );
        assert_eq!(
            worktree_values(b"[remote \"origin\"]\n\turl = https://example.invalid/worktree.git\n"),
            none
        );
        assert_eq!(
            worktree_values(b"[submodule \"vendor/worktree-utils\"]\n\turl = ../utils\n"),
            none
        );
    }

    /// Os mesmos quatro casos, de ponta a ponta, num repo com submódulo — que é
    /// quando o `core.worktree` passa a importar.
    #[test]
    fn repo_with_submodule_and_the_word_worktree_stays_uncaged() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        commit_file(&repo.join("vendor/worktree-utils"));
        commit_file(&repo);
        append(
            &repo.join(".git/config"),
            "[extensions]\n\tworktreeConfig = true\n\
             [branch \"fix/worktree-gc\"]\n\tremote = origin\n\tmerge = refs/heads/fix/worktree-gc\n\
             [remote \"origin\"]\n\turl = https://example.invalid/worktree.git\n\
             [submodule \"vendor/worktree-utils\"]\n\turl = ../utils\n",
        );
        assert!(!repo_uses_content_filter(&repo));
    }

    /// Índice com `count` arquivos e os gitlinks `libs/one` e `libs/two`, gravado
    /// pelo git com `index.threads` ligado — é o que faz ele escrever as tabelas
    /// de offset (`EOIE`, e `IEOT` a partir de ~20 mil entradas).
    fn threaded_index(version: &str, count: usize) -> (tempfile::TempDir, PathBuf) {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "."]);
        let hash = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
        let mut lines = String::new();
        for i in 0..count {
            lines.push_str(&format!(
                "100644 {hash}\tsrc/dir{:03}/file_{i:06}.rs\n",
                i % 200
            ));
        }
        for name in ["one", "two"] {
            lines.push_str(&format!("160000 {hash}\tlibs/{name}\n"));
        }
        let mut child = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "index.threads=4", "-c"])
            .arg(format!("index.version={version}"))
            .args(["update-index", "--add", "--index-info"])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(lines.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
        let index = repo.join(".git/index");
        (tmp, index)
    }

    fn find(data: &[u8], word: &[u8]) -> usize {
        data.windows(word.len())
            .rposition(|w| w == word)
            .unwrap_or_else(|| panic!("índice sem {}", String::from_utf8_lossy(word)))
    }

    #[test]
    fn index_with_offset_tables_written_by_git_is_read() {
        let expected = Some(vec!["libs/one".to_string(), "libs/two".to_string()]);
        for version in ["2", "4"] {
            let (_tmp, index) = threaded_index(version, 25_000);
            let data = std::fs::read(&index).unwrap();
            assert_eq!(data[7], version.as_bytes()[0] - b'0');
            let ieot = find(&data, b"IEOT");
            assert!(u32::from_be_bytes(data[ieot + 4..ieot + 8].try_into().unwrap()) > 12);
            assert_eq!(find(&data, b"EOIE"), data.len() - 52);
            assert_eq!(paths(index_gitlinks(&index)), expected, "v{version}");
        }
    }

    /// Tabela de offset que não bate com a leitura em sequência: o git seguiria a
    /// tabela, então não dá pra afirmar o que ele enxerga.
    #[test]
    fn index_with_inconsistent_offset_tables_fails_secure() {
        let (_tmp, index) = threaded_index("2", 25_000);
        let good = std::fs::read(&index).unwrap();
        let ieot = find(&good, b"IEOT");
        let eoie = find(&good, b"EOIE");

        // segundo bloco do IEOT começando 8 bytes adiante
        let mut forged = good.clone();
        forged[ieot + 12 + 8 + 3] ^= 0x08;
        std::fs::write(&index, forged).unwrap();
        assert_eq!(index_gitlinks(&index), None, "offset de bloco");

        // um bloco dizendo ter uma entrada a mais
        let mut forged = good.clone();
        forged[ieot + 12 + 7] ^= 0x01;
        std::fs::write(&index, forged).unwrap();
        assert_eq!(index_gitlinks(&index), None, "tamanho de bloco");

        // fim das entradas apontando pra outro lugar
        let mut forged = good.clone();
        forged[eoie + 8 + 3] ^= 0x10;
        std::fs::write(&index, forged).unwrap();
        assert_eq!(index_gitlinks(&index), None, "fim das entradas");

        std::fs::write(&index, &good).unwrap();
        assert!(index_gitlinks(&index).is_some());
    }

    /// Extensão que muda de onde as entradas vêm, ou que não conheço.
    #[test]
    fn index_with_sparse_or_unknown_extension_fails_secure() {
        let (_tmp, repo) = superproject();
        let index = repo.join(".git/index");
        let good = std::fs::read(&index).unwrap();
        for name in [b"sdir", b"link", b"zzzz"] {
            let mut forged = good[..good.len() - 20].to_vec();
            forged.extend_from_slice(name);
            forged.extend_from_slice(&[0, 0, 0, 0]);
            forged.extend_from_slice(&good[good.len() - 20..]);
            std::fs::write(&index, forged).unwrap();
            assert_eq!(index_gitlinks(&index), None);
            assert!(repo_uses_content_filter(&repo));
        }
    }

    #[test]
    fn gitlink_whose_path_is_not_utf8_fails_secure() {
        let (_tmp, repo) = superproject();
        let index = repo.join(".git/index");
        let mut data = std::fs::read(&index).unwrap();
        let name = find(&data, b"sub\0");
        data[name + 1] = 0xff;
        std::fs::write(&index, data).unwrap();
        assert_eq!(index_gitlinks(&index), Some(vec![b"s\xffb".to_vec()]));
        assert!(repo_uses_content_filter(&repo));
    }

    #[test]
    fn commondir_that_is_not_utf8_fails_secure() {
        let (_tmp, repo) = repo_with_config(b"[core]\n");
        assert!(!repo_uses_content_filter(&repo));
        std::fs::write(repo.join(".git/commondir"), b"../\xff\xfe\n").unwrap();
        assert!(repo_uses_content_filter(&repo));
    }

    #[test]
    fn modules_scan_gives_up_past_the_depth_cap() {
        let (_tmp, repo) = repo_with_config(b"[core]\n");
        let mut dir = repo.join(".git/modules");
        for _ in 0..MAX_DEPTH - 1 {
            dir.push("d");
        }
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!repo_uses_content_filter(&repo), "dentro do limite");
        std::fs::create_dir_all(dir.join("d/d")).unwrap();
        assert!(repo_uses_content_filter(&repo), "além do limite");
    }

    #[test]
    fn nested_submodules_give_up_past_the_depth_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        let chain = |levels: usize| {
            let mut dir = repo.clone();
            for _ in 0..levels {
                dir.push("s");
            }
            dir
        };
        // de dentro pra fora: cada repo commita o de dentro como gitlink
        for levels in (0..=MAX_DEPTH + 1).rev() {
            commit_file(&chain(levels));
        }
        assert!(!repo_uses_content_filter(&chain(1)), "dentro do limite");
        assert!(repo_uses_content_filter(&repo), "além do limite");
    }

    #[test]
    fn missing_gitdir_fails_secure() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(repo_uses_content_filter(&tmp.path().join("not-a-repo")));
    }

    /// Sem user namespace, a op num repo com filtro é RECUSADA — nunca rodada sem
    /// jaula. Rodar o filtro cru é exatamente a RCE que a jaula existe pra impedir
    /// (#42): degradar pra "sem sandbox" seria trocar segurança por conveniência
    /// justo onde o risco é real.
    #[cfg(target_os = "linux")]
    #[test]
    fn without_userns_a_filtered_repo_is_refused_never_run_bare() {
        if crate::sandbox::bwrap::userns_usable() {
            eprintln!("SKIP: este kernel permite userns — a jaula sobe, nada a recusar");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(
            repo.join(".git/config"),
            "[filter \"pwn\"]\n\tclean = touch /tmp/pwned\n",
        )
        .unwrap();

        let mut git = Command::new("git");
        git.args(["-C", repo.to_str().unwrap(), "status"]);
        let out = wrap(git, GitProfile::Write, &repo, &[]).output().unwrap();

        assert!(
            !out.status.success(),
            "sem jaula, a op tem que ser recusada"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("user namespace"),
            "a recusa precisa dizer o que fazer, não sair com erro críptico: {stderr}"
        );
    }

    #[test]
    fn network_profile_is_not_caged() {
        let mut git = Command::new("git");
        git.args(["-C", "/repo", "push"]);
        let out = wrap(git, GitProfile::Network, Path::new("/repo"), &[]);
        assert_eq!(
            out.get_program(),
            "git",
            "push/fetch ficam fora da jaula — precisam de rede+credencial e não são vetor de filtro"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn wrap_prepends_sandbox_exec_and_git_becomes_arg() {
        let mut git = Command::new("git");
        git.args(["-C", "/repo", "status"]);
        let wrapped = wrap(git, GitProfile::ReadOnly, Path::new("/repo"), &[]);
        assert_eq!(wrapped.get_program(), imp::LAUNCHER);
        let argv: Vec<String> = wrapped
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv[0], "-p");
        assert_eq!(argv[2], "--");
        assert!(
            argv[3] == "git" || (argv[3].starts_with('/') && argv[3].ends_with("/git")),
            "o git real, resolvido fora da jaula: {}",
            argv[3]
        );
        assert_ne!(
            argv[3], "/usr/bin/git",
            "o atalho do xcrun é lento na jaula"
        );
        assert!(argv.contains(&"status".to_string()));
    }

    /// Ops que criam commit seguem o detector: repo limpo roda fora da jaula
    /// para o assinador do dono funcionar; config perigosa ainda enjaula.
    #[cfg(target_os = "macos")]
    #[test]
    fn signing_ops_follow_the_detector() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
        let clean = wrap_detected(Command::new("git"), GitProfile::Write, tmp.path(), &[]);
        assert_eq!(clean.get_program(), "git");
        std::fs::write(
            tmp.path().join(".git/config"),
            "[filter \"x\"]\n\tclean = evil\n",
        )
        .unwrap();
        let armed = wrap_detected(Command::new("git"), GitProfile::Write, tmp.path(), &[]);
        assert_eq!(armed.get_program(), imp::LAUNCHER);
    }

    /// Repo limpo também roda na jaula: o detector é denylist e não manda mais
    /// onde a jaula sobe (decisão do dono, 2026-11-14).
    #[cfg(target_os = "macos")]
    #[test]
    fn clean_repo_is_jailed_too() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
        assert!(!repo_uses_content_filter(tmp.path()));
        let wrapped = wrap(Command::new("git"), GitProfile::ReadOnly, tmp.path(), &[]);
        assert_eq!(wrapped.get_program(), imp::LAUNCHER);
    }
}
