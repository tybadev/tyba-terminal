//! O guarda-corpo `pre-push` no host SSH (R2, bloco 7, primeira metade):
//! a pasta de hooks do TYBA vai ao servidor junto do `tyba-ptyd`, conferida
//! como ele.
//!
//! Conteúdo: os mesmos scripts `sh` do local ([`git_hooks::script`]), que
//! não chamam o `tyba` nem caminho do app: o `pre-push` recusa
//! `refs/heads/main|master` e todos encadeiam o hook do usuário (o
//! `core.hooksPath` dele ou `$GIT_DIR/hooks`, perguntando ao git com o env de
//! config de antes do TYBA). O sha256 de cada arquivo é derivado no app
//! desses textos; nada é lido do disco.
//!
//! Lugar: `~/.tyba/remote-server/hooks-<versão>/`, dentro da pasta da
//! instalação: a mesma cadeia que o `locate` confere (`$HOME`, `~/.tyba`,
//! `~/.tyba/remote-server`, do usuário e sem escrita de outros), e "Remover
//! do servidor" já apaga a pasta inteira. Pasta e scripts ficam 0500, como no
//! local: instalador de hook (lefthook, git-lfs) rodado numa sessão não grava
//! nela.
//!
//! Ordem, a mesma do binário ([`super::install`]): conferência (`Ready` não
//! faz nada; `Unsafe` e `NoHashTool` param sem tocar em nada) → `$HOME` lido
//! uma vez → pastas 0700 se faltam e de novo a conferência → a pasta inteira
//! montada por SFTP num nome temporário único (criação exclusiva, scripts
//! 0500) → sha256 de cada script no host e a pasta fechada em 0500 → a
//! pasta antiga (se havia, e não conferia) vai para o lado → `rename` da nova
//! sobre o nome final → conferência final, que tem de dar `Ready`.
//!
//! Entre tirar a antiga e pôr a nova há um instante sem pasta: só acontece
//! quando a antiga já não conferia (`Mismatch`), e a sessão que a usasse
//! estava com hooks que não são os do TYBA.
//!
//! Fica para o bloco 3: pôr o `core.hooksPath` no env do spawn remoto
//! ([`with_remote_hooks`] já monta o env).

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::install::{ensure_dir, parse_home, sh_command, InstallError, HOME_SCRIPT, STALE_TMP};
use super::locate::{
    indexed, malformed, parse_hash, parse_stat, parse_uid, run_in, Component, LocateError, Stat,
    UnsafeReason, DEADLINE, REMOTE_INSTALL_DIR, S_IFDIR, S_IFMT, S_IFREG,
};
use crate::agent::git_hooks;
use crate::files::remote::fs::{RemoteError, RemoteFs};
use crate::files::remote::sftpwire::{sh_quote, SshRemote};

/// Pasta e scripts: só o dono lê e executa, como a pasta local.
const SEALED: u32 = 0o500;

/// Os elos antes dos scripts: `$HOME`, `~/.tyba`, `~/.tyba/remote-server`,
/// a pasta de hooks.
const DIRS: usize = 4;

/// Uma linha, sem aspas simples nem barra invertida (passa por qualquer shell
/// de login). Argumentos: `.tyba`, `.tyba/remote-server`, a pasta de hooks e
/// cada script, relativos ao `$HOME`. Como o `locate`: `stat` sem seguir
/// symlink de cada elo, o primeiro symlink ou ausente encerra; dos scripts, o
/// sha256 (só de arquivo comum). No fim, quantas entradas a pasta tem: um
/// arquivo a mais seria um hook que o git rodaria.
const SCRIPT: &str = "echo \"uid $(id -u)\"; \
if [ \"$(uname -s)\" = Darwin ]; then st() { /usr/bin/stat -f \"bsd %p %u\" \"$1\"; }; \
else st() { stat -c \"gnu %f %u\" \"$1\"; }; fi; \
if command -v sha256sum >/dev/null 2>&1; then t=1; \
elif command -v shasum >/dev/null 2>&1; then t=2; else t=; fi; \
n=0; q=$HOME; \
for c in \"\" \"$@\"; do \
if [ -n \"$c\" ]; then q=\"$HOME/$c\"; fi; \
if [ -L \"$q\" ]; then echo \"link $n\"; exit 0; fi; \
if [ ! -e \"$q\" ]; then echo \"missing $n\"; exit 0; fi; \
s=$(st \"$q\") || exit 3; \
echo \"stat $n $s\"; \
if [ \"$n\" -ge 4 ]; then \
if [ ! -f \"$q\" ]; then echo \"notfile $n\"; exit 0; fi; \
if [ -z \"$t\" ]; then echo nohash; exit 0; fi; \
if [ \"$t\" = 1 ]; then h=$(sha256sum < \"$q\") || exit 3; else h=$(shasum -a 256 < \"$q\") || exit 3; fi; \
echo \"hash $n $h\"; \
fi; \
n=$((n+1)); \
done; \
echo count $(ls -A \"$HOME/$3\" | wc -l)";

/// Depois do envio: sha256 de cada script da pasta temporária `$1` (os nomes
/// vêm depois) e, só se todos foram lidos, a pasta fechada em 0500.
const SEAL_SCRIPT: &str = "d=$1; shift; \
if command -v sha256sum >/dev/null 2>&1; then t=1; \
elif command -v shasum >/dev/null 2>&1; then t=2; else echo nohash; exit 0; fi; \
for f; do \
if [ -L \"$d/$f\" ] || [ ! -f \"$d/$f\" ]; then exit 4; fi; \
if [ \"$t\" = 1 ]; then h=$(sha256sum < \"$d/$f\") || exit 3; else h=$(shasum -a 256 < \"$d/$f\") || exit 3; fi; \
echo \"hash $h\"; \
done; \
chmod 500 \"$d\" || exit 3; \
echo sealed";

/// `mv` de pasta para servidor sem (ou que recusa) `posix-rename`: destino
/// que existe é recusado (o `mv` entraria nele).
const MV_DIR_SCRIPT: &str =
    "if [ -e \"$2\" ] || [ -L \"$2\" ]; then exit 3; fi; exec mv -- \"$1\" \"$2\"";

/// Apaga pastas nossas (temporária, antiga): abre a escrita das pastas (0500)
/// sem seguir symlink e apaga. Symlink ou não-pasta é pulado.
const CLEAN_SCRIPT: &str = "for d; do \
if [ -L \"$d\" ] || [ ! -d \"$d\" ]; then continue; fi; \
find \"$d\" -type d -exec chmod u+w {} + ; \
rm -rf -- \"$d\"; \
done";

/// Os scripts que vão ao host: nome e conteúdo, os mesmos do local.
pub fn files() -> Vec<(&'static str, String)> {
    git_hooks::HOOK_NAMES
        .iter()
        .map(|name| (*name, git_hooks::script(name)))
        .collect()
}

/// O sha256 de cada script, derivado no app (nunca lido do disco).
fn expected() -> Vec<[u8; 32]> {
    files()
        .iter()
        .map(|(_, body)| Sha256::digest(body.as_bytes()).into())
        .collect()
}

/// `.tyba/remote-server/hooks-<versão>`, relativo ao `$HOME` remoto. Mesmas
/// regras de versão do binário.
pub fn hooks_path(version: &str) -> Option<String> {
    super::locate::candidate_path(version).map(|_| format!("{REMOTE_INSTALL_DIR}/hooks-{version}"))
}

/// Um elo da conferência da pasta de hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Element {
    /// `$HOME`, `~/.tyba` ou `~/.tyba/remote-server`: os mesmos do binário.
    Chain(Component),
    HooksDir,
    Hook(&'static str),
}

/// O que se achou da pasta de hooks no host. `path` relativo ao `$HOME`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HooksLocated {
    /// Cadeia segura, pasta e scripts 0500, só os scripts do TYBA, cada um
    /// com o sha256 esperado.
    Ready { path: String },
    /// A pasta (ou um script, ou uma pasta da cadeia) não existe; o que
    /// existe é seguro.
    Missing,
    /// Existe e é segura, mas algo não confere (conteúdo, modo, arquivo a
    /// mais): a instalação troca a pasta inteira.
    Mismatch { path: String },
    /// Um elo não se confere: nunca se sobrescreve; o dono é avisado.
    Unsafe {
        element: Element,
        reason: UnsafeReason,
    },
    /// Sem `sha256sum` nem `shasum`.
    NoHashTool,
}

#[derive(Debug, PartialEq, Eq)]
enum End {
    Link(usize),
    Missing(usize),
    NotFile(usize),
    NoHash,
    Count(usize),
}

#[derive(Debug, PartialEq, Eq)]
struct Probe {
    uid: u32,
    stats: Vec<Stat>,
    hashes: Vec<[u8; 32]>,
    end: End,
}

/// Linha a linha, na ordem do script; qualquer desvio é `Malformed`.
fn parse_probe(raw: &[u8], elements: usize) -> Result<Probe, LocateError> {
    let text = std::str::from_utf8(raw).map_err(|_| malformed("saída não é UTF-8"))?;
    let text = text
        .strip_suffix('\n')
        .ok_or_else(|| malformed("saída sem a quebra final"))?;
    let mut lines = text.split('\n');
    let mut next = |what: &str| {
        lines
            .next()
            .ok_or_else(|| malformed(format!("faltou a linha {what}")))
    };
    let uid_line = next("uid")?;
    let uid = uid_line
        .strip_prefix("uid ")
        .and_then(parse_uid)
        .ok_or_else(|| malformed(format!("linha do id: {uid_line:?}")))?;
    let mut stats = Vec::new();
    let mut hashes = Vec::new();
    let end = loop {
        let n = stats.len();
        let line = next("da pasta de hooks")?;
        if n == elements {
            let count = line
                .strip_prefix("count ")
                .filter(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|c| c.parse().ok())
                .ok_or_else(|| malformed(format!("linha da contagem: {line:?}")))?;
            break End::Count(count);
        }
        if indexed(line, "link", n) == Some("") {
            break End::Link(n);
        }
        if indexed(line, "missing", n) == Some("") {
            break End::Missing(n);
        }
        let stat = indexed(line, "stat", n)
            .and_then(parse_stat)
            .ok_or_else(|| malformed(format!("linha do stat: {line:?}")))?;
        stats.push(stat);
        if n >= DIRS {
            let line = next("do hash")?;
            if indexed(line, "notfile", n) == Some("") {
                break End::NotFile(n);
            }
            if line == "nohash" {
                break End::NoHash;
            }
            let hash = indexed(line, "hash", n)
                .and_then(parse_hash)
                .ok_or_else(|| malformed(format!("linha do hash: {line:?}")))?;
            hashes.push(hash);
        }
    };
    if lines.next().is_some() {
        return Err(malformed("linhas a mais"));
    }
    Ok(Probe {
        uid,
        stats,
        hashes,
        end,
    })
}

fn element(n: usize, names: &[&'static str]) -> Element {
    match n {
        0 => Element::Chain(Component::Home),
        1 => Element::Chain(Component::TybaDir),
        2 => Element::Chain(Component::InstallDir),
        3 => Element::HooksDir,
        n => Element::Hook(names[n - DIRS]),
    }
}

/// A decisão, sem I/O.
fn decide(
    probe: Probe,
    path: &str,
    names: &[&'static str],
    want: &[[u8; 32]],
) -> Result<HooksLocated, LocateError> {
    let unsafe_ = |n, reason| HooksLocated::Unsafe {
        element: element(n, names),
        reason,
    };
    for (n, stat) in probe.stats.iter().enumerate() {
        let kind = stat.mode & S_IFMT;
        if n >= DIRS {
            if kind != S_IFREG {
                return match probe.end {
                    End::NotFile(m) if m == n => Ok(unsafe_(n, UnsafeReason::NotRegularFile)),
                    _ => Err(malformed("stat diz que não é arquivo comum e o hash veio")),
                };
            }
        } else if kind != S_IFDIR {
            return Ok(unsafe_(n, UnsafeReason::NotDirectory));
        }
        if stat.uid != probe.uid {
            return Ok(unsafe_(n, UnsafeReason::NotOwned));
        }
        if stat.mode & 0o022 != 0 {
            return Ok(unsafe_(n, UnsafeReason::Writable));
        }
    }
    let count = match probe.end {
        End::Link(n) => return Ok(unsafe_(n, UnsafeReason::Symlink)),
        End::Missing(0) => {
            return Err(LocateError::Failed {
                code: None,
                detail: "o $HOME do host não existe".into(),
            })
        }
        End::Missing(_) => return Ok(HooksLocated::Missing),
        End::NotFile(_) => return Err(malformed("stat diz arquivo comum e o teste -f não")),
        End::NoHash => return Ok(HooksLocated::NoHashTool),
        End::Count(count) => count,
    };
    let path = path.to_string();
    let sealed = probe.stats[DIRS - 1..]
        .iter()
        .all(|s| s.mode & 0o7777 == SEALED);
    if sealed && count == names.len() && probe.hashes == want {
        Ok(HooksLocated::Ready { path })
    } else {
        Ok(HooksLocated::Mismatch { path })
    }
}

fn remote_command(path: &str, names: &[&str]) -> String {
    let mut cmd = format!("sh -c {} tyba-hooks", sh_quote(SCRIPT));
    let mut args = vec![
        ".tyba".to_string(),
        REMOTE_INSTALL_DIR.to_string(),
        path.to_string(),
    ];
    args.extend(names.iter().map(|n| format!("{path}/{n}")));
    for a in args {
        cmd.push(' ');
        cmd.push_str(&sh_quote(&a));
    }
    cmd
}

pub(super) fn locate_hooks_with(
    make: &dyn Fn() -> Command,
    alias: &str,
    version: &str,
    deadline: Duration,
) -> Result<HooksLocated, LocateError> {
    let path = hooks_path(version)
        .ok_or_else(|| malformed(format!("versão {version:?} não cabe num nome de arquivo")))?;
    let names: Vec<&'static str> = git_hooks::HOOK_NAMES.to_vec();
    let raw = run_in(make, alias, &remote_command(&path, &names), deadline)?;
    decide(
        parse_probe(&raw, DIRS + names.len())?,
        &path,
        &names,
        &expected(),
    )
}

/// Confere a pasta de hooks desta versão no host `alias`. Só leitura.
pub fn locate_hooks(alias: &str) -> Result<HooksLocated, LocateError> {
    crate::ssh::command::require_session_if_password(alias).map_err(LocateError::Session)?;
    locate_hooks_with(
        &crate::ssh::command::std_command,
        alias,
        tyba_ptyd::VERSION,
        DEADLINE,
    )
}

/// O que o `install_hooks` fez.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HooksInstalled {
    AlreadyReady {
        path: String,
    },
    Installed {
        path: String,
    },
    /// A conferência mandou parar (`Unsafe`, `NoHashTool`): nada foi tocado.
    Refused(HooksLocated),
}

/// `.hooks-<versão>.<32 hex>.tmp` (montagem) ou `.old` (a antiga, de lado).
fn is_our_dir(name: &str, version: &str) -> bool {
    name.strip_prefix(&format!(".hooks-{version}."))
        .and_then(|r| r.strip_suffix(".tmp").or_else(|| r.strip_suffix(".old")))
        .is_some_and(|id| {
            id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

fn clean(make: &dyn Fn() -> Command, alias: &str, dirs: &[&str], deadline: Duration) {
    if dirs.is_empty() {
        return;
    }
    let _ = run_in(
        make,
        alias,
        &sh_command(CLEAN_SCRIPT, "tyba-clean", dirs),
        deadline,
    );
}

/// Pastas desta versão largadas por uma instalação que perdeu a conexão: só
/// pasta, do uid do SSH, com mtime de mais de uma hora. Melhor esforço.
fn sweep_stale(
    make: &dyn Fn() -> Command,
    fs: &dyn RemoteFs,
    alias: &str,
    dir: &str,
    version: &str,
    uid: u32,
    deadline: Duration,
) {
    let Ok(entries) = fs.readdir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stale: Vec<String> = entries
        .into_iter()
        .filter(|e| {
            is_our_dir(&e.name, version)
                && e.stat.mode & S_IFMT == S_IFDIR
                && e.stat.uid == Some(uid)
                && e.stat
                    .mtime
                    .is_some_and(|m| now.saturating_sub(u64::from(m)) > STALE_TMP)
        })
        .map(|e| format!("{dir}/{}", e.name))
        .collect();
    let refs: Vec<&str> = stale.iter().map(String::as_str).collect();
    clean(make, alias, &refs, deadline);
}

fn rename_dir(
    make: &dyn Fn() -> Command,
    fs: &dyn RemoteFs,
    alias: &str,
    from: &str,
    to: &str,
    deadline: Duration,
) -> Result<(), InstallError> {
    if fs.posix_rename(from, to).is_err() {
        run_in(
            make,
            alias,
            &sh_command(MV_DIR_SCRIPT, "tyba-mv", &[from, to]),
            deadline,
        )?;
    }
    Ok(())
}

/// O sha256 de cada script da pasta temporária, na ordem de [`files`], e a
/// pasta fechada.
fn seal(
    make: &dyn Fn() -> Command,
    alias: &str,
    tmp: &str,
    names: &[&str],
    deadline: Duration,
) -> Result<Vec<[u8; 32]>, InstallError> {
    let mut args = vec![tmp];
    args.extend_from_slice(names);
    let out = run_in(
        make,
        alias,
        &sh_command(SEAL_SCRIPT, "tyba-seal", &args),
        deadline,
    )?;
    if out == b"nohash\n" {
        return Err(InstallError::NoHashTool);
    }
    let bad = || InstallError::Ssh(malformed("linhas do hash da pasta de hooks"));
    let text = std::str::from_utf8(&out).map_err(|_| bad())?;
    let body = text.strip_suffix("sealed\n").ok_or_else(bad)?;
    let hashes: Vec<[u8; 32]> = body
        .lines()
        .map(|l| l.strip_prefix("hash ").and_then(parse_hash).ok_or_else(bad))
        .collect::<Result<_, _>>()?;
    if hashes.len() != names.len() {
        return Err(bad());
    }
    Ok(hashes)
}

/// Monta, confere, fecha e põe no lugar. Em erro tenta apagar o temporário;
/// a pasta antiga posta de lado é apagada sempre.
#[allow(clippy::too_many_arguments)]
fn upload(
    make: &dyn Fn() -> Command,
    fs: &dyn RemoteFs,
    alias: &str,
    dir: &str,
    final_path: &str,
    version: &str,
    deadline: Duration,
) -> Result<(), InstallError> {
    let id = uuid::Uuid::new_v4().simple();
    let tmp = format!("{dir}/.hooks-{version}.{id}.tmp");
    let old = format!("{dir}/.hooks-{version}.{id}.old");
    let files = files();
    let names: Vec<&str> = files.iter().map(|(n, _)| *n).collect();
    fs.mkdir(&tmp, super::install::DIR_MODE)?;
    let mut moved_old = false;
    let result = (|| {
        for (name, body) in &files {
            fs.write_new(&format!("{tmp}/{name}"), body.as_bytes(), SEALED)?;
        }
        if seal(make, alias, &tmp, &names, deadline)? != expected() {
            return Err(InstallError::HooksRemoteMismatch);
        }
        match fs.lstat(final_path) {
            Ok(st) if st.is_dir() => {
                rename_dir(make, fs, alias, final_path, &old, deadline)?;
                moved_old = true;
            }
            Ok(_) => return Err(InstallError::NotDirectory(final_path.to_string())),
            Err(RemoteError::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
        rename_dir(make, fs, alias, &tmp, final_path, deadline)
    })();
    let mut leftovers = Vec::new();
    if result.is_err() {
        leftovers.push(tmp.as_str());
    }
    if moved_old {
        leftovers.push(old.as_str());
    }
    clean(make, alias, &leftovers, deadline);
    result
}

/// A instalação sem I/O fixo, como [`super::install`]: `make` é o `ssh`,
/// `connect` abre o SFTP só se for preciso enviar.
pub(super) fn install_hooks_with(
    make: &dyn Fn() -> Command,
    connect: &dyn Fn() -> Result<Box<dyn RemoteFs>, RemoteError>,
    alias: &str,
    version: &str,
    deadline: Duration,
) -> Result<HooksInstalled, InstallError> {
    let rel = hooks_path(version).ok_or_else(|| {
        InstallError::Ssh(malformed(format!(
            "versão {version:?} não cabe num nome de arquivo"
        )))
    })?;
    let locate = || locate_hooks_with(make, alias, version, deadline);
    let fresh = match locate()? {
        HooksLocated::Ready { path } => return Ok(HooksInstalled::AlreadyReady { path }),
        HooksLocated::Missing => true,
        HooksLocated::Mismatch { .. } => false,
        refused => return Ok(HooksInstalled::Refused(refused)),
    };
    let (home, uid) = parse_home(&run_in(
        make,
        alias,
        &sh_command(HOME_SCRIPT, "tyba-home", &[]),
        deadline,
    )?)?;
    let install_dir = format!("{home}/{REMOTE_INSTALL_DIR}");
    let final_path = format!("{home}/{rel}");
    let fs = connect()?;
    if fresh {
        ensure_dir(fs.as_ref(), &format!("{home}/.tyba"))?;
        ensure_dir(fs.as_ref(), &install_dir)?;
        match locate()? {
            HooksLocated::Ready { path } => return Ok(HooksInstalled::AlreadyReady { path }),
            HooksLocated::Missing | HooksLocated::Mismatch { .. } => {}
            refused => return Ok(HooksInstalled::Refused(refused)),
        }
    }
    sweep_stale(
        make,
        fs.as_ref(),
        alias,
        &install_dir,
        version,
        uid,
        deadline,
    );
    upload(
        make,
        fs.as_ref(),
        alias,
        &install_dir,
        &final_path,
        version,
        deadline,
    )?;
    match locate()? {
        HooksLocated::Ready { path } => Ok(HooksInstalled::Installed { path }),
        other => Err(InstallError::HooksNotReady(other)),
    }
}

/// Põe no host `alias` a pasta de hooks desta versão. Chamar só depois do
/// consentimento do dono (decisão 2), no mesmo passo do binário.
pub fn install_hooks(alias: &str) -> Result<HooksInstalled, InstallError> {
    crate::ssh::command::require_session_if_password(alias)
        .map_err(|e| InstallError::Ssh(LocateError::Session(e)))?;
    install_hooks_with(
        &crate::ssh::command::std_command,
        &|| SshRemote::connect(alias).map(|r| Box::new(r) as Box<dyn RemoteFs>),
        alias,
        tyba_ptyd::VERSION,
        DEADLINE,
    )
}

/// O env completo do processo que o daemon remoto sobe, com o
/// `core.hooksPath` da pasta de hooks desta versão somado ao `GIT_CONFIG_*`
/// que já houver (e o `core.hookspath` de um `GIT_CONFIG_PARAMETERS` herdado
/// tirado), como o local ([`git_hooks::with_hooks`]). `home` é o `$HOME`
/// remoto absoluto. `None` se o `home` não é absoluto ou a versão não cabe
/// num nome. Sem chamador até o bloco 3.
pub fn with_remote_hooks(
    env: Vec<(String, String)>,
    home: &str,
    version: &str,
) -> Option<Vec<(String, String)>> {
    if !home.starts_with('/') {
        return None;
    }
    let dir = format!("{}/{}", home.trim_end_matches('/'), hooks_path(version)?);
    let mut map: HashMap<String, String> = env.into_iter().collect();
    git_hooks::with_hooks(&mut map, Path::new(&dir));
    let mut out: Vec<(String, String)> = map.into_iter().collect();
    out.sort();
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::install::tests::{chmod, mode, Faults, Host, LocalFs};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    const V: &str = "9.9.9";

    impl Host {
        fn hooks_dir(&self) -> PathBuf {
            self.install_dir().join(format!("hooks-{V}"))
        }

        fn locate_hooks(&self) -> HooksLocated {
            let script = self.script.clone();
            locate_hooks_with(
                &move || Command::new(&script),
                "h",
                V,
                Duration::from_secs(10),
            )
            .unwrap()
        }

        fn install_hooks(&self) -> Result<HooksInstalled, InstallError> {
            let script = self.script.clone();
            let connects = self.connects.clone();
            let faults: Faults = self.faults.clone();
            install_hooks_with(
                &move || Command::new(&script),
                &move || {
                    connects.fetch_add(1, Ordering::SeqCst);
                    Ok(Box::new(LocalFs {
                        faults: faults.clone(),
                        dead: Default::default(),
                    }) as Box<dyn RemoteFs>)
                },
                "host-de-teste",
                V,
                Duration::from_secs(10),
            )
        }

        /// O que há em `remote-server` além do binário e da pasta de hooks.
        fn hook_leftovers(&self) -> Vec<String> {
            match std::fs::read_dir(self.install_dir()) {
                Ok(rd) => rd
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|n| n != &format!("hooks-{V}") && n != &format!("tyba-ptyd-{V}"))
                    .collect(),
                Err(_) => Vec::new(),
            }
        }

        /// Abre a pasta de hooks para o teste mexer.
        fn open_hooks(&self) {
            chmod(&self.hooks_dir(), 0o700);
        }
    }

    /// Pastas 0500 deixadas pelo teste: o tempdir não as apagaria.
    struct Unseal<'a>(&'a Host);

    impl Drop for Unseal<'_> {
        fn drop(&mut self) {
            let _ = Command::new("chmod")
                .args(["-R", "u+w"])
                .arg(self.0.home.path())
                .status();
        }
    }

    #[test]
    fn scripts_sao_os_do_local_e_nao_chamam_o_tyba() {
        let files = files();
        assert_eq!(files.len(), git_hooks::HOOK_NAMES.len());
        for (name, body) in &files {
            assert_eq!(body, &git_hooks::script(name));
            assert!(body.starts_with("#!/bin/sh\n"), "{name}");
            for bad in [
                "TYBA_BIN",
                "tyba _",
                "tyba-",
                "/Users",
                "/home/",
                "Contents/MacOS",
            ] {
                assert!(!body.contains(bad), "{name} contém {bad}");
            }
            // A única variável do TYBA que o hook lê é a base do git config,
            // posta no env junto do `core.hooksPath`.
            for (i, _) in body.match_indices("TYBA_") {
                assert!(
                    body[i..].starts_with(git_hooks::BASE_ENV),
                    "{name}: {}",
                    &body[i..]
                );
            }
        }
        let pre_push = &files.iter().find(|(n, _)| *n == "pre-push").unwrap().1;
        assert!(pre_push.contains("refs/heads/main|refs/heads/master"));
        // O hash é derivado do texto no app.
        let first: [u8; 32] = Sha256::digest(git_hooks::script(git_hooks::HOOK_NAMES[0])).into();
        assert_eq!(expected()[0], first);
    }

    #[test]
    fn scripts_atravessam_qualquer_shell_de_login() {
        for s in [SCRIPT, SEAL_SCRIPT, MV_DIR_SCRIPT, CLEAN_SCRIPT] {
            assert!(!s.contains(['\'', '\\', '\n']), "{s}");
        }
    }

    #[test]
    fn pasta_mora_na_instalacao() {
        assert_eq!(hooks_path(V).unwrap(), ".tyba/remote-server/hooks-9.9.9");
        assert!(hooks_path(V)
            .unwrap()
            .starts_with(&format!("{REMOTE_INSTALL_DIR}/")));
        assert_eq!(hooks_path("1.0/../x"), None);
        assert_eq!(hooks_path(""), None);
    }

    #[test]
    fn env_remoto_soma_o_hooks_path() {
        let env = vec![
            ("PATH".to_string(), "/usr/bin".to_string()),
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            ("GIT_CONFIG_KEY_0".to_string(), "user.name".to_string()),
            ("GIT_CONFIG_VALUE_0".to_string(), "dono".to_string()),
            (
                "GIT_CONFIG_PARAMETERS".to_string(),
                "'core.hooksPath'='/dev/null' 'color.ui'='never'".to_string(),
            ),
        ];
        let out = with_remote_hooks(env, "/home/u/", V).unwrap();
        let get = |k: &str| {
            out.iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("PATH"), Some("/usr/bin"));
        assert_eq!(get("GIT_CONFIG_COUNT"), Some("2"));
        assert_eq!(get("GIT_CONFIG_KEY_0"), Some("user.name"));
        assert_eq!(get("GIT_CONFIG_KEY_1"), Some("core.hooksPath"));
        assert_eq!(
            get("GIT_CONFIG_VALUE_1"),
            Some("/home/u/.tyba/remote-server/hooks-9.9.9")
        );
        assert_eq!(get(git_hooks::BASE_ENV), Some("1"));
        assert_eq!(get("GIT_CONFIG_PARAMETERS"), Some("'color.ui'='never'"));
        // Aplicado de novo (agente aninhado), não duplica.
        assert_eq!(with_remote_hooks(out.clone(), "/home/u", V).unwrap(), out);

        let empty = with_remote_hooks(Vec::new(), "/", V).unwrap();
        assert!(empty.contains(&(
            "GIT_CONFIG_VALUE_0".to_string(),
            "/.tyba/remote-server/hooks-9.9.9".to_string()
        )));
        assert_eq!(with_remote_hooks(Vec::new(), "home/u", V), None);
        assert_eq!(with_remote_hooks(Vec::new(), "/home/u", "a b"), None);
    }

    #[test]
    fn saida_fora_do_formato_e_malformed() {
        let names = ["pre-push"];
        let ok = "uid 1\nstat 0 gnu 41c0 1\nstat 1 gnu 41c0 1\nstat 2 gnu 41c0 1\nstat 3 gnu 4140 1\nstat 4 gnu 8140 1\n";
        let hash = format!("hash 4 {}  -\n", "ab".repeat(32));
        let good = format!("{ok}{hash}count 1\n");
        let probe = parse_probe(good.as_bytes(), DIRS + names.len()).unwrap();
        assert_eq!(probe.end, End::Count(1));
        assert_eq!(
            decide(probe, "p", &names, &[[0xab; 32]]).unwrap(),
            HooksLocated::Ready { path: "p".into() }
        );
        for bad in [
            format!("{ok}{hash}count 1\nextra\n"),
            format!("{ok}{hash}count \n"),
            format!("{ok}{hash}"),
            format!("{ok}hash 5 {}  -\ncount 1\n", "ab".repeat(32)),
            format!("{ok}count 1\n"),
            "uid 1\nstat 1 gnu 41c0 1\n".to_string(),
            format!("{ok}{hash}count 1"),
        ] {
            assert!(
                matches!(
                    parse_probe(bad.as_bytes(), DIRS + names.len()),
                    Err(LocateError::Malformed { .. })
                ),
                "{bad:?}"
            );
        }
        // Modo aberto, contagem ou hash diferentes: Mismatch.
        let want = [[0xab; 32]];
        for (text, w) in [
            (good.replace("8140", "81c0"), want),
            (good.replace("4140", "41c0"), want),
            (good.replace("count 1", "count 2"), want),
            (good.clone(), [[0xac; 32]]),
        ] {
            let p = parse_probe(text.as_bytes(), DIRS + 1).unwrap();
            assert!(
                matches!(
                    decide(p, "p", &names, &w).unwrap(),
                    HooksLocated::Mismatch { .. }
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn instala_do_zero_e_termina_ready() {
        let host = Host::new();
        let _unseal = Unseal(&host);
        assert_eq!(host.locate_hooks(), HooksLocated::Missing);
        let got = host.install_hooks().unwrap();
        assert_eq!(
            got,
            HooksInstalled::Installed {
                path: ".tyba/remote-server/hooks-9.9.9".into()
            }
        );
        assert_eq!(mode(&host.hooks_dir()), SEALED);
        for (name, body) in files() {
            let p = host.hooks_dir().join(name);
            assert_eq!(std::fs::read_to_string(&p).unwrap(), body);
            assert_eq!(mode(&p), SEALED, "{name}");
        }
        assert_eq!(mode(&host.install_dir()), 0o700);
        assert!(
            host.hook_leftovers().is_empty(),
            "{:?}",
            host.hook_leftovers()
        );
        // Rodar de novo não abre SFTP nem toca em nada.
        let calls = host.connects.load(Ordering::SeqCst);
        let ssh = host.ssh_calls();
        assert!(matches!(
            host.install_hooks().unwrap(),
            HooksInstalled::AlreadyReady { .. }
        ));
        assert_eq!(host.connects.load(Ordering::SeqCst), calls);
        assert_eq!(host.ssh_calls(), ssh + 1, "só a conferência");
    }

    #[test]
    fn pasta_mexida_e_trocada_inteira() {
        let host = Host::new();
        let _unseal = Unseal(&host);
        host.install_hooks().unwrap();
        // Conteúdo trocado (o dono mexeu, ou um instalador de hook).
        host.open_hooks();
        let pre_push = host.hooks_dir().join("pre-push");
        chmod(&pre_push, 0o700);
        std::fs::write(&pre_push, "#!/bin/sh\nexit 0\n").unwrap();
        chmod(&pre_push, 0o500);
        chmod(&host.hooks_dir(), 0o500);
        assert!(matches!(host.locate_hooks(), HooksLocated::Mismatch { .. }));
        assert!(matches!(
            host.install_hooks().unwrap(),
            HooksInstalled::Installed { .. }
        ));
        assert_eq!(
            std::fs::read_to_string(&pre_push).unwrap(),
            git_hooks::script("pre-push")
        );
        assert!(
            host.hook_leftovers().is_empty(),
            "{:?}",
            host.hook_leftovers()
        );

        // Um hook a mais (que o git rodaria) também.
        host.open_hooks();
        let extra = host.hooks_dir().join("reference-transaction");
        std::fs::write(&extra, "#!/bin/sh\n").unwrap();
        chmod(&host.hooks_dir(), 0o500);
        assert!(matches!(host.locate_hooks(), HooksLocated::Mismatch { .. }));
        host.install_hooks().unwrap();
        assert!(!extra.exists());

        // Pasta aberta para escrita do dono: um instalador gravaria nela.
        host.open_hooks();
        assert!(matches!(host.locate_hooks(), HooksLocated::Mismatch { .. }));
        host.install_hooks().unwrap();
        assert_eq!(mode(&host.hooks_dir()), SEALED);

        // Um script faltando.
        host.open_hooks();
        std::fs::remove_file(host.hooks_dir().join("pre-commit")).unwrap();
        chmod(&host.hooks_dir(), 0o500);
        assert_eq!(host.locate_hooks(), HooksLocated::Missing);
        host.install_hooks().unwrap();
        assert!(host.hooks_dir().join("pre-commit").exists());
        assert!(
            host.hook_leftovers().is_empty(),
            "{:?}",
            host.hook_leftovers()
        );
    }

    #[test]
    fn unsafe_para_sem_tocar() {
        let host = Host::new();
        let _unseal = Unseal(&host);
        host.install_hooks().unwrap();
        let pre_push = host.hooks_dir().join("pre-push");

        // Pasta gravável pelo grupo.
        chmod(&host.hooks_dir(), 0o570);
        assert_eq!(
            host.install_hooks().unwrap(),
            HooksInstalled::Refused(HooksLocated::Unsafe {
                element: Element::HooksDir,
                reason: UnsafeReason::Writable
            })
        );
        chmod(&host.hooks_dir(), 0o500);

        // Script gravável por todos.
        chmod(&pre_push, 0o502);
        assert_eq!(
            host.install_hooks().unwrap(),
            HooksInstalled::Refused(HooksLocated::Unsafe {
                element: Element::Hook("pre-push"),
                reason: UnsafeReason::Writable
            })
        );
        chmod(&pre_push, 0o500);

        // Script trocado por symlink.
        host.open_hooks();
        std::fs::remove_file(&pre_push).unwrap();
        std::os::unix::fs::symlink("/bin/true", &pre_push).unwrap();
        chmod(&host.hooks_dir(), 0o500);
        assert_eq!(
            host.install_hooks().unwrap(),
            HooksInstalled::Refused(HooksLocated::Unsafe {
                element: Element::Hook("pre-push"),
                reason: UnsafeReason::Symlink
            })
        );
        assert!(pre_push.is_symlink(), "nada tocado");
        host.open_hooks();
        std::fs::remove_file(&pre_push).unwrap();

        // Script que é pasta.
        std::fs::create_dir(&pre_push).unwrap();
        assert_eq!(
            host.locate_hooks(),
            HooksLocated::Unsafe {
                element: Element::Hook("pre-push"),
                reason: UnsafeReason::NotRegularFile
            }
        );
        std::fs::remove_dir(&pre_push).unwrap();

        // A pasta de hooks como symlink.
        let elsewhere = host.home.path().join("outro");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::remove_dir_all(host.hooks_dir()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, host.hooks_dir()).unwrap();
        let calls = host.connects.load(Ordering::SeqCst);
        assert_eq!(
            host.install_hooks().unwrap(),
            HooksInstalled::Refused(HooksLocated::Unsafe {
                element: Element::HooksDir,
                reason: UnsafeReason::Symlink
            })
        );
        assert_eq!(host.connects.load(Ordering::SeqCst), calls);
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);

        // `~/.tyba/remote-server` gravável: o mesmo elo do binário.
        std::fs::remove_file(host.hooks_dir()).unwrap();
        chmod(&host.install_dir(), 0o777);
        assert_eq!(
            host.locate_hooks(),
            HooksLocated::Unsafe {
                element: Element::Chain(Component::InstallDir),
                reason: UnsafeReason::Writable
            }
        );
        chmod(&host.install_dir(), 0o700);
    }

    #[test]
    fn hash_remoto_diferente_aborta_e_limpa() {
        let mut host = Host::new();
        host.install_hooks().unwrap();
        host.open_hooks();
        std::fs::write(host.hooks_dir().join("x"), "a mais").unwrap();
        chmod(&host.hooks_dir(), 0o500);
        host.faults.corrupt = true;
        let got = host.install_hooks();
        assert!(
            matches!(got, Err(InstallError::HooksRemoteMismatch)),
            "{got:?}"
        );
        assert!(
            host.hook_leftovers().is_empty(),
            "{:?}",
            host.hook_leftovers()
        );
        assert!(
            host.hooks_dir().join("x").exists(),
            "a antiga fica até uma pasta conferida"
        );
        let _unseal = Unseal(&host);
    }

    #[test]
    fn sem_posix_rename_usa_mv() {
        let mut host = Host::new();
        host.faults.posix_rename = Some(RemoteError::Sftp {
            code: 8,
            message: "unsupported".into(),
        });
        assert!(matches!(
            host.install_hooks().unwrap(),
            HooksInstalled::Installed { .. }
        ));
        // E por cima de uma antiga que não confere.
        host.open_hooks();
        assert!(matches!(
            host.install_hooks().unwrap(),
            HooksInstalled::Installed { .. }
        ));
        assert!(
            host.hook_leftovers().is_empty(),
            "{:?}",
            host.hook_leftovers()
        );
        let _unseal = Unseal(&host);
    }

    #[test]
    fn mv_de_pasta_recusa_destino_que_existe() {
        let host = Host::new();
        let from = host.home.path().join("a");
        let to = host.home.path().join("b");
        std::fs::create_dir(&from).unwrap();
        std::fs::create_dir(&to).unwrap();
        let script = host.script.clone();
        let got = run_in(
            &move || Command::new(&script),
            "h",
            &sh_command(
                MV_DIR_SCRIPT,
                "tyba-mv",
                &[from.to_str().unwrap(), to.to_str().unwrap()],
            ),
            Duration::from_secs(10),
        );
        assert!(matches!(got, Err(LocateError::Failed { .. })), "{got:?}");
        assert!(from.is_dir() && !to.join("a").exists());
    }

    #[test]
    fn conexao_caida_limpa_e_a_varredura_leva_as_velhas() {
        let mut host = Host::new();
        host.faults.write_drops = true;
        let got = host.install_hooks();
        assert!(
            matches!(got, Err(InstallError::Sftp(RemoteError::Disconnected))),
            "{got:?}"
        );
        // O SFTP caiu, mas o `ssh` apaga a temporária.
        assert!(
            host.hook_leftovers().is_empty(),
            "{:?}",
            host.hook_leftovers()
        );
        assert!(!host.hooks_dir().exists());

        // Pastas largadas por uma instalação que caiu de vez.
        let id = "0123456789abcdef0123456789abcdef";
        let stale = [
            host.install_dir().join(format!(".hooks-9.9.9.{id}.tmp")),
            host.install_dir().join(format!(".hooks-9.9.9.{id}.old")),
        ];
        for d in &stale {
            std::fs::create_dir(d).unwrap();
            std::fs::write(d.join("pre-push"), "x").unwrap();
            age(d, 2 * STALE_TMP);
            chmod(d, 0o500);
        }
        let keep = [
            host.install_dir()
                .join(format!(".hooks-9.9.9.{}.tmp", "f".repeat(32))),
            host.install_dir().join(format!(".hooks-1.0.0.{id}.tmp")),
            host.install_dir().join(format!(".hooks-9.9.9.{id}.bak")),
        ];
        for (i, d) in keep.iter().enumerate() {
            std::fs::create_dir(d).unwrap();
            if i > 0 {
                age(d, 2 * STALE_TMP);
            }
        }
        host.faults.write_drops = false;
        assert!(matches!(
            host.install_hooks().unwrap(),
            HooksInstalled::Installed { .. }
        ));
        for d in &stale {
            assert!(!d.exists(), "{d:?}");
        }
        for d in &keep {
            assert!(d.is_dir(), "{d:?}");
        }
        let _unseal = Unseal(&host);
    }

    fn age(dir: &Path, secs: u64) {
        std::fs::File::open(dir)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
    }

    /// PATH do "host" sem `sha256sum`/`shasum`.
    fn no_hash_path() -> tempfile::TempDir {
        let bin = tempfile::tempdir().unwrap();
        for tool in [
            "uname", "id", "stat", "mv", "ls", "wc", "chmod", "find", "rm",
        ] {
            let found = ["/usr/bin", "/bin"]
                .iter()
                .map(|d| Path::new(d).join(tool))
                .find(|p| p.exists())
                .unwrap();
            std::os::unix::fs::symlink(found, bin.path().join(tool)).unwrap();
        }
        std::os::unix::fs::symlink("/bin/sh", bin.path().join("sh")).unwrap();
        bin
    }

    #[test]
    fn sem_ferramenta_de_hash() {
        let bin = no_hash_path();
        let host = Host::with_path(Some(&bin.path().display().to_string()));
        let _unseal = Unseal(&host);
        // Ausente: a conferência não chega ao hash; o envio para no hash da
        // temporária e a apaga.
        let got = host.install_hooks();
        assert!(matches!(got, Err(InstallError::NoHashTool)), "{got:?}");
        assert!(!host.hooks_dir().exists());
        assert!(
            host.hook_leftovers().is_empty(),
            "{:?}",
            host.hook_leftovers()
        );

        // Presente: a conferência já diz NoHashTool e para.
        std::fs::create_dir(host.hooks_dir()).unwrap();
        std::fs::write(host.hooks_dir().join(git_hooks::HOOK_NAMES[0]), "x").unwrap();
        chmod(&host.hooks_dir(), 0o500);
        assert_eq!(
            host.install_hooks().unwrap(),
            HooksInstalled::Refused(HooksLocated::NoHashTool)
        );
    }

    /// Ponta a ponta: a pasta instalada pelo `ssh` falso, e o `git` real com
    /// o env de [`with_remote_hooks`] empurrando de um repo do "host".
    #[test]
    fn push_para_main_recusado_no_host_e_hook_do_usuario_encadeado() {
        let host = Host::new();
        let _unseal = Unseal(&host);
        host.install_hooks().unwrap();
        let home = host.home.path().to_str().unwrap().to_string();
        let env = with_remote_hooks(Vec::new(), &home, V).unwrap();

        let lab = tempfile::tempdir().unwrap();
        let bare = lab.path().join("remote.git");
        let work = lab.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let git = |dir: &Path, script: &str, agent: bool| {
            let mut cmd = Command::new("sh");
            cmd.current_dir(dir)
                .arg("-c")
                .arg(script)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .env("WORK", &work)
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("GIT_CONFIG_PARAMETERS")
                .env_remove("GIT_DIR");
            if agent {
                cmd.envs(env.iter().cloned());
            }
            cmd.output().unwrap()
        };
        let ok = |out: std::process::Output| {
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        ok(git(
            lab.path(),
            &format!("git init -q --bare -b main {}", bare.display()),
            false,
        ));
        ok(git(
            &work,
            &format!(
                "git init -q -b main && echo 1 > a && git add a && git commit -q -m a && \
                 git remote add origin {} && git push -q origin main && \
                 git checkout -q -b feat && echo 2 > a && git commit -q -am b",
                bare.display()
            ),
            false,
        ));

        let refused = |out: &std::process::Output| {
            !out.status.success()
                && String::from_utf8_lossy(&out.stderr).contains("guarda-corpo fixo do TYBA")
        };
        let out = git(&work, "git push origin feat:main", true);
        assert!(refused(&out), "{}", String::from_utf8_lossy(&out.stderr));
        let out = git(&work, "git push origin HEAD:master", true);
        assert!(refused(&out), "{}", String::from_utf8_lossy(&out.stderr));
        // Sem o env (fora de sessão do daemon), o git do host é o de sempre.
        ok(git(&work, "git push -q --dry-run origin feat:main", false));

        // O hook do usuário (em `.git/hooks`) roda com a mesma entrada, e o
        // código dele vale.
        let user = work.join(".git/hooks/pre-push");
        std::fs::write(
            &user,
            "#!/bin/sh\ncat > \"$WORK/.entrada\"\necho \"$1\" > \"$WORK/.args\"\nexit \"${SAIDA:-0}\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&user, std::fs::Permissions::from_mode(0o755)).unwrap();
        ok(git(&work, "git push -q origin feat", true));
        let input = std::fs::read_to_string(work.join(".entrada")).unwrap();
        assert!(input.contains("refs/heads/feat"), "{input}");
        assert_eq!(
            std::fs::read_to_string(work.join(".args")).unwrap().trim(),
            "origin"
        );
        let out = git(&work, "SAIDA=3 git push -q origin feat:outra", true);
        assert!(!out.status.success(), "o exit 3 do usuário vale");
        // O recusado nem chega ao do usuário.
        std::fs::remove_file(work.join(".entrada")).unwrap();
        let out = git(&work, "git push origin feat:main", true);
        assert!(refused(&out));
        assert!(!work.join(".entrada").exists());
    }
}
