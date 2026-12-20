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
//! Lugar: `~/.tyba/remote-server/hooks-<id>/`, dentro da pasta da instalação
//! (a mesma cadeia que o `locate` confere: `$HOME`, `~/.tyba`,
//! `~/.tyba/remote-server`, do usuário e sem escrita de outros; "Remover do
//! servidor" apaga tudo). O `<id>` é o sha256 (curto) do conjunto de
//! scripts: a pasta é endereçada pelo conteúdo (gate do #516). Pasta e
//! scripts ficam 0500, como no local: instalador de hook (lefthook,
//! git-lfs) rodado numa sessão não grava nela.
//!
//! Uma pasta posta no lugar nunca é trocada nem apagada por instalar,
//! conferir ou login: o `core.hooksPath` de uma sessão viva aponta para ela,
//! e sem a pasta o git não roda hook nenhum (o push para main passaria).
//! Builds com hooks diferentes (TYBA Dev e release da mesma versão) têm
//! pastas diferentes e convivem. Pasta com o `<id>` certo que não confere
//! (mexida à mão) é `Mismatch` e não se toca: o reparo é "Remover do
//! servidor", que encerra as sessões do daemon antes de apagar, e instalar
//! de novo — sem sessão viva, não há quem fique sem hook.
//!
//! Ordem, a mesma do binário ([`super::install`]): conferência (`Ready` não
//! faz nada; `Mismatch`, `Unsafe` e `NoHashTool` param sem tocar em nada) →
//! `$HOME` lido uma vez → pastas 0700 se faltam e de novo a conferência → a
//! pasta inteira montada por SFTP num nome temporário único (criação
//! exclusiva, scripts 0500) → sha256 de cada script no host e a pasta
//! fechada em 0500 → `rename` para o nome final, que não existe (um destino
//! que apareceu no meio recusa o `rename`) → conferência final `Ready`.
//!
//! A pasta do agente (SSH fase 2, bloco 5): `agent-<id>/`, ao lado da de
//! hooks e pelo mesmo caminho ([`HookSet::agent`]), com os shims `claude` e
//! `codex` que só passam ao `tyba-ptyd` (`_jail`/`_codex`, bloco 6). O
//! `locate_hooks`/`install_hooks` cobrem as duas, e o link exige as duas
//! prontas (decisão 11 da fase 2), como já exigia a de hooks.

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
/// Setgid de pasta: herdado de um `$HOME` com g+s, e o `chmod 500` do GNU o
/// preserva em pasta. Só decide o grupo dos arquivos criados nela; não dá
/// escrita a ninguém, então a pasta de hooks o aceita.
const S_ISGID: u32 = 0o2000;

/// Os elos antes dos scripts: `$HOME`, `~/.tyba`, `~/.tyba/remote-server`,
/// a pasta de hooks.
const DIRS: usize = 4;

/// Hex do sha256 do conjunto que dá nome à pasta: 64 bits bastam para dois
/// builds não colidirem (e a conferência compara os 25 hashes inteiros).
const ID_HEX: usize = 16;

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

/// Apaga temporárias nossas: abre a escrita das pastas (0500) sem seguir
/// symlink e apaga. Symlink ou não-pasta é pulado.
const CLEAN_SCRIPT: &str = "for d; do \
if [ -L \"$d\" ] || [ ! -d \"$d\" ]; then continue; fi; \
find \"$d\" -type d -exec chmod u+w {} + ; \
rm -rf -- \"$d\"; \
done";

/// Um shim da pasta do agente, espelho dos wrappers locais
/// (`session/tyba-claude-wrapper.sh`, `tyba-codex-wrapper.sh`): passa ao
/// `tyba-ptyd` (`_jail`/`_codex`, bloco 6) com o mesmo `--`; sem o binário
/// executável (removido por "Remover do servidor" de outro build), falha
/// aberta: o `name` de verdade pelo `PATH`, pulando esta pasta (decisão 11).
/// Nenhum caminho do app. O texto entra no id da pasta.
fn agent_shim(name: &str, mode: &str) -> String {
    AGENT_SHIM_TEMPLATE
        .replace("@NAME@", name)
        .replace("@MODE@", mode)
}

const AGENT_SHIM_TEMPLATE: &str = r#"#!/bin/sh
# `@NAME@` do TYBA no servidor: passa ao `tyba-ptyd @MODE@`. Sem ele, o
# @NAME@ de verdade pelo PATH, pulando esta pasta e qualquer outra pasta de
# agente do TYBA (duas no PATH se chamariam sem fim).
if [ -n "${TYBA_BIN:-}" ] && [ -x "$TYBA_BIN" ]; then
  exec "$TYBA_BIN" @MODE@ -- "$@"
fi

self_dir="${0%/*}"
old_ifs="$IFS"
IFS=:
for dir in $PATH; do
  case "$dir" in
    */.tyba/remote-server/agent-*) continue ;;
    /*) ;;
    *) continue ;;
  esac
  [ "$dir" = "$self_dir" ] && continue
  if [ -x "$dir/@NAME@" ]; then
    IFS="$old_ifs"
    exec "$dir/@NAME@" "$@"
  fi
done
IFS="$old_ifs"

echo "tyba: @NAME@ nao encontrado no PATH" >&2
exit 127
"#;

/// O `tyba` da pasta do agente (CLI remota, fatia 5): passa ao
/// `tyba-ptyd _cli`, que pergunta ao TYBA que mostra esta sessão. FECHADO:
/// sem o binário, falha. Cair no `PATH` é o bug que isto corrige — o `tyba`
/// de outra pasta é o TYBA desta máquina (o servidor), não o que mostra a
/// sessão, e um agente ali agiria nele achando que age aqui.
const TYBA_SHIM: &str = r#"#!/bin/sh
# `tyba` do TYBA no servidor: a CLI remota, pelo `tyba-ptyd _cli`. Nunca o
# `tyba` de outra pasta do PATH: aquele e o TYBA desta maquina, nao o que
# mostra esta sessao.
if [ -n "${TYBA_BIN:-}" ] && [ -x "$TYBA_BIN" ]; then
  exec "$TYBA_BIN" _cli -- "$@"
fi
echo "tyba: this session is not linked to a TYBA (reopen it)" >&2
exit 4
"#;

/// Um conjunto de scripts numa pasta endereçada pelo conteúdo,
/// `<kind>-<id>`: a de hooks deste build ([`HookSet::current`]), a do
/// agente ([`HookSet::agent`]) e, nos testes, a de outro build.
#[derive(Debug, Clone)]
pub struct HookSet {
    kind: &'static str,
    files: Vec<(&'static str, String)>,
}

impl HookSet {
    /// Os scripts deste build, os mesmos do local.
    pub fn current() -> Self {
        Self {
            kind: "hooks",
            files: git_hooks::HOOK_NAMES
                .iter()
                .map(|name| (*name, git_hooks::script(name)))
                .collect(),
        }
    }

    /// A pasta do agente (o `TYBA_WRAPPER_DIR` da sessão remota): os shims
    /// `claude` e `codex` e o `tyba` da CLI remota ([`TYBA_SHIM`]). Mudar
    /// um deles muda o id da pasta: o host instalado antes cai no
    /// `AgentNotReady` do link e no consentimento/instalação de sempre.
    pub fn agent() -> Self {
        Self {
            kind: "agent",
            files: vec![
                ("claude", agent_shim("claude", "_jail")),
                ("codex", agent_shim("codex", "_codex")),
                ("tyba", TYBA_SHIM.to_string()),
            ],
        }
    }

    pub fn files(&self) -> &[(&'static str, String)] {
        &self.files
    }

    fn names(&self) -> Vec<&'static str> {
        self.files.iter().map(|(n, _)| *n).collect()
    }

    /// O sha256 de cada script, derivado no app (nunca lido do disco).
    fn hashes(&self) -> Vec<[u8; 32]> {
        self.files
            .iter()
            .map(|(_, body)| Sha256::digest(body.as_bytes()).into())
            .collect()
    }

    /// O nome da pasta: sha256 da versão do protocolo e do app e do manifesto
    /// `<nome>\0<sha256 hex>\n` de cada script, em hex curto. A versão entra
    /// porque o "Remover do servidor" deixa as `hooks-*` de outro id e só
    /// encerra o daemon desta versão: duas versões com os mesmos scripts
    /// dividiriam a pasta, e remover por uma tiraria o `pre-push` das sessões
    /// vivas da outra (gate do 3b-3).
    pub fn id(&self) -> String {
        // A identidade do daemon, como no nome do socket: protocolo e app.
        // Dois builds da mesma versão do app com protocolos diferentes têm
        // daemons diferentes, e remover por um não pode tirar a pasta das
        // sessões vivas do outro (re-gate do 4a).
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let protocol = tyba_ptyd::protocol::PROTOCOL_VERSION;
        // Sem daemon no Windows: o remoto não roda dali (ver `remote`).
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let protocol = 0;
        self.id_of(&format!("v{protocol}-{}", env!("CARGO_PKG_VERSION")))
    }

    fn id_of(&self, version: &str) -> String {
        let mut manifest = Sha256::new();
        manifest.update(version.as_bytes());
        manifest.update([0]);
        for ((name, _), hash) in self.files.iter().zip(self.hashes()) {
            manifest.update(name.as_bytes());
            manifest.update([0]);
            manifest.update(hex(&hash).as_bytes());
            manifest.update(b"\n");
        }
        hex(&manifest.finalize())[..ID_HEX].to_string()
    }

    /// `hooks-<id>` (ou `agent-<id>`).
    pub fn dir_name(&self) -> String {
        format!("{}-{}", self.kind, self.id())
    }

    /// `.tyba/remote-server/hooks-<id>` (ou `agent-<id>`), relativo ao
    /// `$HOME` remoto.
    pub fn path(&self) -> String {
        format!("{REMOTE_INSTALL_DIR}/{}", self.dir_name())
    }
}

/// As pastas que a sessão remota exige prontas: hooks (`pre-push`) e agente.
fn guard_sets() -> [HookSet; 2] {
    [HookSet::current(), HookSet::agent()]
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
    /// A pasta (ou uma pasta da cadeia) não existe; o que existe é seguro.
    Missing,
    /// A pasta existe e é segura, mas algo não confere (conteúdo, modo,
    /// script faltando ou a mais). Nunca se toca: pode estar em uso.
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
    let path = path.to_string();
    let count = match probe.end {
        End::Link(n) => return Ok(unsafe_(n, UnsafeReason::Symlink)),
        End::Missing(0) => {
            return Err(LocateError::Failed {
                code: None,
                detail: "o $HOME do host não existe".into(),
            })
        }
        // A pasta de hooks (ou antes dela) não existe: instalar põe.
        End::Missing(n) if n < DIRS => return Ok(HooksLocated::Missing),
        // A pasta existe sem um script: não é uma pasta nossa inteira.
        End::Missing(_) => return Ok(HooksLocated::Mismatch { path }),
        End::NotFile(_) => return Err(malformed("stat diz arquivo comum e o teste -f não")),
        End::NoHash => return Ok(HooksLocated::NoHashTool),
        End::Count(count) => count,
    };
    let dir_sealed = probe.stats[DIRS - 1].mode & 0o7777 & !S_ISGID == SEALED;
    let files_sealed = probe.stats[DIRS..]
        .iter()
        .all(|s| s.mode & 0o7777 == SEALED);
    if dir_sealed && files_sealed && count == names.len() && probe.hashes == want {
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
    set: &HookSet,
    deadline: Duration,
) -> Result<HooksLocated, LocateError> {
    let path = set.path();
    let names = set.names();
    let raw = run_in(make, alias, &remote_command(&path, &names), deadline)?;
    decide(
        parse_probe(&raw, DIRS + names.len())?,
        &path,
        &names,
        &set.hashes(),
    )
}

/// Confere cada conjunto, na ordem: o primeiro que não está `Ready` é o
/// resultado; todos prontos, o `Ready` do primeiro.
pub(super) fn locate_all_with(
    make: &dyn Fn() -> Command,
    alias: &str,
    sets: &[&HookSet],
    deadline: Duration,
) -> Result<HooksLocated, LocateError> {
    let mut first = None;
    for set in sets {
        match locate_hooks_with(make, alias, set, deadline)? {
            ready @ HooksLocated::Ready { .. } => {
                first.get_or_insert(ready);
            }
            other => return Ok(other),
        }
    }
    first.ok_or_else(|| malformed("nenhum conjunto a conferir"))
}

/// Confere as pastas de hooks e do agente deste build no host `alias`. Só
/// leitura.
pub fn locate_hooks(alias: &str) -> Result<HooksLocated, LocateError> {
    crate::ssh::command::require_session_if_password(alias).map_err(LocateError::Session)?;
    locate_all_with(
        &crate::ssh::command::std_command,
        alias,
        &guard_sets().each_ref(),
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
    /// A conferência mandou parar (`Mismatch`, `Unsafe`, `NoHashTool`): nada
    /// foi tocado.
    Refused(HooksLocated),
}

/// `.<kind>-<id>.<32 hex>.tmp`, a pasta em montagem.
fn is_our_tmp(name: &str, dir_name: &str) -> bool {
    name.strip_prefix(&format!(".{dir_name}."))
        .and_then(|r| r.strip_suffix(".tmp"))
        .is_some_and(|u| u.len() == 32 && u.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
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

/// Temporárias deste conjunto largadas por uma instalação que perdeu a
/// conexão: só pasta, do uid do SSH, com mtime de mais de uma hora. Nunca uma
/// pasta de hooks posta no lugar. Melhor esforço.
fn sweep_stale(
    make: &dyn Fn() -> Command,
    fs: &dyn RemoteFs,
    alias: &str,
    dir: &str,
    dir_name: &str,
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
            is_our_tmp(&e.name, dir_name)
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

/// `rename` para um nome que não existe: `posix-rename` não troca pasta com
/// conteúdo, e o `mv` de reserva recusa destino que existe.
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

/// O sha256 de cada script da pasta temporária, na ordem do conjunto, e a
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

/// Monta, confere, fecha e põe no lugar (nome final ausente). Em erro tenta
/// apagar só a temporária; o que já está no lugar não é tocado.
fn upload(
    make: &dyn Fn() -> Command,
    fs: &dyn RemoteFs,
    alias: &str,
    dir: &str,
    final_path: &str,
    set: &HookSet,
    deadline: Duration,
) -> Result<(), InstallError> {
    let tmp = format!(
        "{dir}/.{}.{}.tmp",
        set.dir_name(),
        uuid::Uuid::new_v4().simple()
    );
    let names = set.names();
    fs.mkdir(&tmp, super::install::DIR_MODE)?;
    let result = (|| {
        for (name, body) in set.files() {
            fs.write_new(&format!("{tmp}/{name}"), body.as_bytes(), SEALED)?;
        }
        if seal(make, alias, &tmp, &names, deadline)? != set.hashes() {
            return Err(InstallError::HooksRemoteMismatch);
        }
        rename_dir(make, fs, alias, &tmp, final_path, deadline)
    })();
    if result.is_err() {
        clean(make, alias, &[tmp.as_str()], deadline);
    }
    result
}

/// A instalação sem I/O fixo, como [`super::install`]: `make` é o `ssh`,
/// `connect` abre o SFTP só se for preciso enviar.
pub(super) fn install_hooks_with(
    make: &dyn Fn() -> Command,
    connect: &dyn Fn() -> Result<Box<dyn RemoteFs>, RemoteError>,
    alias: &str,
    set: &HookSet,
    deadline: Duration,
) -> Result<HooksInstalled, InstallError> {
    let locate = || locate_hooks_with(make, alias, set, deadline);
    match locate()? {
        HooksLocated::Ready { path } => return Ok(HooksInstalled::AlreadyReady { path }),
        HooksLocated::Missing => {}
        refused => return Ok(HooksInstalled::Refused(refused)),
    }
    let (home, uid) = parse_home(&run_in(
        make,
        alias,
        &sh_command(HOME_SCRIPT, "tyba-home", &[]),
        deadline,
    )?)?;
    let install_dir = format!("{home}/{REMOTE_INSTALL_DIR}");
    let final_path = format!("{home}/{}", set.path());
    let fs = connect()?;
    ensure_dir(fs.as_ref(), &format!("{home}/.tyba"))?;
    ensure_dir(fs.as_ref(), &install_dir)?;
    // Confere as pastas criadas (ou que outro criou no meio).
    match locate()? {
        HooksLocated::Ready { path } => return Ok(HooksInstalled::AlreadyReady { path }),
        HooksLocated::Missing => {}
        refused => return Ok(HooksInstalled::Refused(refused)),
    }
    sweep_stale(
        make,
        fs.as_ref(),
        alias,
        &install_dir,
        &set.dir_name(),
        uid,
        deadline,
    );
    upload(
        make,
        fs.as_ref(),
        alias,
        &install_dir,
        &final_path,
        set,
        deadline,
    )?;
    match locate()? {
        HooksLocated::Ready { path } => Ok(HooksInstalled::Installed { path }),
        other => Err(InstallError::HooksNotReady(other)),
    }
}

/// Instala cada conjunto, na ordem; o primeiro recusado para (nada mais é
/// tocado). `Installed` se algum foi posto agora; o `path` é o do primeiro.
pub(super) fn install_all_with(
    make: &dyn Fn() -> Command,
    connect: &dyn Fn() -> Result<Box<dyn RemoteFs>, RemoteError>,
    alias: &str,
    sets: &[&HookSet],
    deadline: Duration,
) -> Result<HooksInstalled, InstallError> {
    let mut first = None;
    let mut installed = false;
    for set in sets {
        let path = match install_hooks_with(make, connect, alias, set, deadline)? {
            HooksInstalled::AlreadyReady { path } => path,
            HooksInstalled::Installed { path } => {
                installed = true;
                path
            }
            refused => return Ok(refused),
        };
        first.get_or_insert(path);
    }
    let path = first.ok_or_else(|| InstallError::Ssh(malformed("nenhum conjunto a instalar")))?;
    Ok(if installed {
        HooksInstalled::Installed { path }
    } else {
        HooksInstalled::AlreadyReady { path }
    })
}

/// Põe no host `alias` as pastas de hooks e do agente deste build. Chamar só
/// depois do consentimento do dono (decisão 2), no mesmo passo do binário.
pub fn install_hooks(alias: &str) -> Result<HooksInstalled, InstallError> {
    crate::ssh::command::require_session_if_password(alias)
        .map_err(|e| InstallError::Ssh(LocateError::Session(e)))?;
    install_all_with(
        &crate::ssh::command::std_command,
        &|| SshRemote::connect(alias).map(|r| Box::new(r) as Box<dyn RemoteFs>),
        alias,
        &guard_sets().each_ref(),
        DEADLINE,
    )
}

/// A pasta do agente deste build no `$HOME` remoto absoluto `home` (o
/// `TYBA_WRAPPER_DIR` da sessão); `None` se `home` não for absoluto.
pub fn remote_agent_dir(home: &str) -> Option<String> {
    home.starts_with('/')
        .then(|| format!("{}/{}", home.trim_end_matches('/'), HookSet::agent().path()))
}

/// O env completo do processo que o daemon remoto sobe, com o
/// `core.hooksPath` da pasta de hooks deste build somado ao `GIT_CONFIG_*`
/// que já houver (e o `core.hookspath` de um `GIT_CONFIG_PARAMETERS` herdado
/// tirado), como o local ([`git_hooks::with_hooks`]). `home` é o `$HOME`
/// remoto absoluto; `None` se não for. Sem chamador até o bloco 3, que só
/// deve usá-lo com [`locate_hooks`] em `Ready`.
pub fn with_remote_hooks(env: Vec<(String, String)>, home: &str) -> Option<Vec<(String, String)>> {
    with_hooks_of(env, home, &HookSet::current())
}

fn with_hooks_of(
    env: Vec<(String, String)>,
    home: &str,
    set: &HookSet,
) -> Option<Vec<(String, String)>> {
    if !home.starts_with('/') {
        return None;
    }
    let dir = format!("{}/{}", home.trim_end_matches('/'), set.path());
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

    /// O prazo do host falso: cada `locate`/`install` faz um hash por script
    /// (no macOS o `shasum` é Perl), e no runner macOS carregado 10 s não
    /// bastavam. Só um host travado chega perto disto.
    const PRAZO: Duration = Duration::from_secs(60);

    /// Os hooks de outro build (TYBA Dev × release da mesma versão).
    fn other_build() -> HookSet {
        let mut set = HookSet::current();
        for (name, body) in &mut set.files {
            if *name == "pre-push" {
                body.push_str("# outro build\n");
            }
        }
        set
    }

    impl Host {
        fn dir_of(&self, set: &HookSet) -> PathBuf {
            self.home.path().join(set.path())
        }

        fn hooks_dir(&self) -> PathBuf {
            self.dir_of(&HookSet::current())
        }

        fn locate_of(&self, set: &HookSet) -> HooksLocated {
            let script = self.script.clone();
            locate_hooks_with(&move || Command::new(&script), "h", set, PRAZO).unwrap()
        }

        fn locate_hooks(&self) -> HooksLocated {
            self.locate_of(&HookSet::current())
        }

        fn install_of(&self, set: &HookSet) -> Result<HooksInstalled, InstallError> {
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
                set,
                PRAZO,
            )
        }

        fn install_hooks(&self) -> Result<HooksInstalled, InstallError> {
            self.install_of(&HookSet::current())
        }

        /// O que há em `remote-server` além de binários e pastas de hooks.
        fn hook_leftovers(&self) -> Vec<String> {
            match std::fs::read_dir(self.install_dir()) {
                Ok(rd) => rd
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|n| {
                        !n.starts_with("hooks-")
                            && !n.starts_with("agent-")
                            && !n.starts_with("tyba-ptyd-")
                    })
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
    struct Unseal(PathBuf);

    impl Drop for Unseal {
        fn drop(&mut self) {
            let _ = Command::new("chmod")
                .args(["-R", "u+w"])
                .arg(&self.0)
                .status();
        }
    }

    /// Conteúdo e modo de cada arquivo da pasta, para ver que nada mudou.
    fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>, u32)> {
        let mut out: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let p = e.unwrap().path();
                (
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    std::fs::read(&p).unwrap_or_default(),
                    mode(&p),
                )
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn scripts_sao_os_do_local_e_nao_chamam_o_tyba() {
        let set = HookSet::current();
        assert_eq!(set.files().len(), git_hooks::HOOK_NAMES.len());
        for (name, body) in set.files() {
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
        let pre_push = &set
            .files()
            .iter()
            .find(|(n, _)| *n == "pre-push")
            .unwrap()
            .1;
        assert!(pre_push.contains("refs/heads/main|refs/heads/master"));
        // O hash é derivado do texto no app.
        let first: [u8; 32] = Sha256::digest(git_hooks::script(git_hooks::HOOK_NAMES[0])).into();
        assert_eq!(set.hashes()[0], first);
    }

    #[test]
    fn scripts_atravessam_qualquer_shell_de_login() {
        for s in [SCRIPT, SEAL_SCRIPT, MV_DIR_SCRIPT, CLEAN_SCRIPT] {
            assert!(!s.contains(['\'', '\\', '\n']), "{s}");
        }
    }

    #[test]
    fn pasta_e_endereçada_pelo_conteudo() {
        let set = HookSet::current();
        let id = set.id();
        assert_eq!(id.len(), ID_HEX);
        assert!(id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(set.path(), format!("{REMOTE_INSTALL_DIR}/hooks-{id}"));
        assert_eq!(HookSet::current().id(), id, "determinístico");
        assert_ne!(other_build().id(), id, "outro conteúdo, outra pasta");
        // Mesmos scripts, outra versão: outra pasta (gate do 3b-3).
        let set = HookSet::current();
        assert_ne!(set.id_of("v7-2.0.0"), set.id_of("v7-2.0.1"));
        assert_ne!(set.id_of("v6-2.0.0"), set.id_of("v7-2.0.0"));
        // Trocar o nome de um script também muda o id.
        let mut renamed = HookSet::current();
        renamed.files[0].0 = "pre-commit-x";
        assert_ne!(renamed.id(), id);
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
        let out = with_remote_hooks(env, "/home/u/").unwrap();
        let get = |k: &str| {
            out.iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.as_str())
        };
        let dir = format!("/home/u/{}", HookSet::current().path());
        assert_eq!(get("PATH"), Some("/usr/bin"));
        assert_eq!(get("GIT_CONFIG_COUNT"), Some("2"));
        assert_eq!(get("GIT_CONFIG_KEY_0"), Some("user.name"));
        assert_eq!(get("GIT_CONFIG_KEY_1"), Some("core.hooksPath"));
        assert_eq!(get("GIT_CONFIG_VALUE_1"), Some(dir.as_str()));
        assert_eq!(get(git_hooks::BASE_ENV), Some("1"));
        assert_eq!(get("GIT_CONFIG_PARAMETERS"), Some("'color.ui'='never'"));
        // Aplicado de novo (agente aninhado), não duplica.
        assert_eq!(with_remote_hooks(out.clone(), "/home/u").unwrap(), out);

        let empty = with_remote_hooks(Vec::new(), "/").unwrap();
        assert!(empty.contains(&(
            "GIT_CONFIG_VALUE_0".to_string(),
            format!("/{}", HookSet::current().path())
        )));
        assert_eq!(with_remote_hooks(Vec::new(), "home/u"), None);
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
            (good.replace("8140", "8540"), want),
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
        // Pasta sem um script: Mismatch (não é Missing, que instalaria por
        // cima); sem a pasta: Missing.
        let p = parse_probe(
            ok.replace("stat 4 gnu 8140 1\n", "missing 4\n").as_bytes(),
            DIRS + 1,
        );
        assert!(matches!(
            decide(p.unwrap(), "p", &names, &want).unwrap(),
            HooksLocated::Mismatch { .. }
        ));
        let p = parse_probe(
            b"uid 1\nstat 0 gnu 41c0 1\nstat 1 gnu 41c0 1\nstat 2 gnu 41c0 1\nmissing 3\n",
            DIRS + 1,
        );
        assert_eq!(
            decide(p.unwrap(), "p", &names, &want).unwrap(),
            HooksLocated::Missing
        );
    }

    /// Gate do #516 (2): `$HOME` com setgid num GNU — a pasta herda o g+s e o
    /// `chmod 500` o preserva (`stat -c %f` dá 4540).
    #[test]
    fn pasta_com_setgid_herdado_e_ready() {
        let names = ["pre-push"];
        let text = format!(
            "uid 1\nstat 0 gnu 45c0 1\nstat 1 gnu 45c0 1\nstat 2 gnu 45c0 1\nstat 3 gnu 4540 1\nstat 4 gnu 8140 1\nhash 4 {}  -\ncount 1\n",
            "ab".repeat(32)
        );
        let p = parse_probe(text.as_bytes(), DIRS + 1).unwrap();
        assert_eq!(
            decide(p, "p", &names, &[[0xab; 32]]).unwrap(),
            HooksLocated::Ready { path: "p".into() }
        );
        // O setgid não abre nada além disso: com escrita do dono, Mismatch;
        // setuid na pasta, Mismatch.
        for dir in ["45c0", "4940"] {
            let p = parse_probe(text.replace("4540", dir).as_bytes(), DIRS + 1).unwrap();
            assert!(
                matches!(
                    decide(p, "p", &names, &[[0xab; 32]]).unwrap(),
                    HooksLocated::Mismatch { .. }
                ),
                "{dir}"
            );
        }
    }

    #[test]
    fn instala_do_zero_e_termina_ready() {
        let host = Host::new();
        let _unseal = Unseal(host.home.path().to_path_buf());
        assert_eq!(host.locate_hooks(), HooksLocated::Missing);
        let got = host.install_hooks().unwrap();
        assert_eq!(
            got,
            HooksInstalled::Installed {
                path: HookSet::current().path()
            }
        );
        assert_eq!(mode(&host.hooks_dir()), SEALED);
        for (name, body) in HookSet::current().files() {
            let p = host.hooks_dir().join(name);
            assert_eq!(&std::fs::read_to_string(&p).unwrap(), body);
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

    /// Os dois conjuntos pelo caminho de produção (`install_all_with`).
    fn install_guard(host: &Host) -> Result<HooksInstalled, InstallError> {
        let script = host.script.clone();
        let faults: Faults = host.faults.clone();
        install_all_with(
            &move || Command::new(&script),
            &move || {
                Ok(Box::new(LocalFs {
                    faults: faults.clone(),
                    dead: Default::default(),
                }) as Box<dyn RemoteFs>)
            },
            "host-de-teste",
            &guard_sets().each_ref(),
            PRAZO,
        )
    }

    fn locate_guard(host: &Host) -> HooksLocated {
        let script = host.script.clone();
        locate_all_with(
            &move || Command::new(&script),
            "h",
            &guard_sets().each_ref(),
            PRAZO,
        )
        .unwrap()
    }

    /// Fase 2, bloco 5: os shims só passam ao `tyba-ptyd`, sem caminho do
    /// app, e a pasta mora ao lado da de hooks, com nome próprio.
    #[test]
    fn shims_do_agente_so_passam_ao_tyba_ptyd() {
        let agent = HookSet::agent();
        let names: Vec<_> = agent.files().iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["claude", "codex", "tyba"]);
        for ((name, body), mode) in agent.files().iter().zip(["_jail", "_codex", "_cli"]) {
            assert!(body.starts_with("#!/bin/sh\n"), "{name}");
            assert!(
                body.contains(&format!("  exec \"$TYBA_BIN\" {mode} -- \"$@\"\n")),
                "{body}"
            );
            for bad in ["/Users", "/home/", "Contents/MacOS", "TYBA_REAL_"] {
                assert!(!body.contains(bad), "{name}: {bad}");
            }
        }
        let path = agent.path();
        let id = path
            .strip_prefix(".tyba/remote-server/agent-")
            .expect("ao lado da de hooks");
        assert_eq!(id.len(), ID_HEX);
        assert_ne!(agent.id(), HookSet::current().id());
        assert!(is_our_tmp(
            &format!(".{}.{}.tmp", agent.dir_name(), "b".repeat(32)),
            &agent.dir_name()
        ));
        // A temporária dos hooks não é a do agente (e vice-versa).
        assert!(!is_our_tmp(
            &format!(".{}.{}.tmp", HookSet::current().dir_name(), "b".repeat(32)),
            &agent.dir_name()
        ));
    }

    /// CLI remota (fatia 5), com `sh` de verdade: o `tyba` da pasta do
    /// agente passa ao `tyba-ptyd _cli`; sem o binário (vazio, inexistente
    /// ou não executável) FALHA com 4 — nunca o `tyba` de outra pasta do
    /// `PATH`, que é o TYBA do servidor.
    #[test]
    fn o_shim_tyba_falha_fechado() {
        let root = tempfile::tempdir().unwrap();
        let own = root.path().join("agent");
        let other = root.path().join("other");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let exe = |p: &Path, body: &str| {
            std::fs::write(p, body).unwrap();
            chmod(p, 0o700);
        };
        let shim = HookSet::agent()
            .files()
            .iter()
            .find(|(n, _)| *n == "tyba")
            .map(|(_, b)| b.clone())
            .expect("o shim tyba");
        exe(&own.join("tyba"), &shim);
        exe(&other.join("tyba"), "#!/bin/sh\necho \"OUTRO-TYBA $*\"\n");
        let bin = root.path().join("tyba-ptyd");
        exe(&bin, "#!/bin/sh\necho \"PTYD $*\"\n");
        let not_exec = root.path().join("nao-executavel");
        std::fs::write(&not_exec, "#!/bin/sh\necho NUNCA\n").unwrap();
        chmod(&not_exec, 0o600);
        let path = format!("{}:{}:/usr/bin:/bin", own.display(), other.display());
        let run = |tyba_bin: Option<&Path>| {
            let mut cmd = Command::new("/bin/sh");
            cmd.arg(own.join("tyba"))
                .args(["pane", "a b"])
                .env_clear()
                .env("PATH", &path);
            if let Some(b) = tyba_bin {
                cmd.env("TYBA_BIN", b);
            }
            let out = cmd.output().unwrap();
            (
                out.status.code(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )
        };
        let (code, out, _) = run(Some(&bin));
        assert_eq!((code, out.as_str()), (Some(0), "PTYD _cli -- pane a b\n"));
        let missing = root.path().join("sumiu");
        let empty = Path::new("");
        for tyba_bin in [
            None,
            Some(empty),
            Some(missing.as_path()),
            Some(not_exec.as_path()),
        ] {
            let (code, out, err) = run(tyba_bin);
            assert_eq!(code, Some(4), "{tyba_bin:?}");
            assert!(out.is_empty(), "caiu no PATH: {out}");
            assert!(err.contains("not linked to a TYBA"), "{err}");
        }
    }

    /// Falha aberta, com `sh` de verdade: o binário presente recebe o modo e
    /// os args; sem ele (vazio, inexistente ou não executável), o shim cai no
    /// agente de outra pasta do `PATH` e pula a própria; sem nenhum, 127 com
    /// erro claro.
    #[test]
    fn shim_sem_o_binario_cai_no_agente_do_path() {
        let root = tempfile::tempdir().unwrap();
        let agent = HookSet::agent();
        let own = root.path().join("agent");
        let real = root.path().join("real");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(&real).unwrap();
        let exe = |p: &Path, body: &str| {
            std::fs::write(p, body).unwrap();
            chmod(p, 0o700);
        };
        for (name, body) in agent.files() {
            exe(&own.join(name), body);
            exe(
                &real.join(name),
                &format!("#!/bin/sh\necho \"REAL-{name} $*\"\n"),
            );
        }
        let bin = root.path().join("tyba-ptyd");
        exe(&bin, "#!/bin/sh\necho \"PTYD $*\"\n");
        let not_exec = root.path().join("nao-executavel");
        std::fs::write(&not_exec, "#!/bin/sh\necho NUNCA\n").unwrap();
        chmod(&not_exec, 0o600);

        let run = |name: &str, tyba_bin: Option<&Path>, path: String| {
            let mut cmd = Command::new("/bin/sh");
            cmd.arg(own.join(name))
                .args(["a b", "c"])
                .env_clear()
                .env("PATH", path);
            if let Some(b) = tyba_bin {
                cmd.env("TYBA_BIN", b);
            }
            let out = cmd.output().unwrap();
            (
                out.status.code(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )
        };
        // A própria pasta vem antes no PATH, como o rc a põe.
        let path = format!("{}:{}:/usr/bin:/bin", own.display(), real.display());

        let (code, out, _) = run("claude", Some(&bin), path.clone());
        assert_eq!((code, out.as_str()), (Some(0), "PTYD _jail -- a b c\n"));
        let (_, out, _) = run("codex", Some(&bin), path.clone());
        assert_eq!(out, "PTYD _codex -- a b c\n");

        let missing = root.path().join("sumiu");
        for tyba_bin in [None, Some(missing.as_path()), Some(not_exec.as_path())] {
            for name in ["claude", "codex"] {
                let (code, out, _) = run(name, tyba_bin, path.clone());
                assert_eq!(
                    (code, out),
                    (Some(0), format!("REAL-{name} a b c\n")),
                    "{tyba_bin:?}"
                );
            }
        }
        // Sem agente de verdade: a própria pasta é pulada (sem laço) e o
        // erro é claro.
        let (code, out, err) = run(
            "claude",
            Some(&missing),
            format!("{}:/usr/bin:/bin", own.display()),
        );
        assert_eq!(code, Some(127));
        assert!(out.is_empty(), "{out}");
        assert!(err.contains("claude nao encontrado no PATH"), "{err}");
    }

    /// Duas pastas de agente no `PATH` (dois builds), sem `TYBA_BIN`: um
    /// shim não chama o outro sem fim; o agente de verdade, depois, roda.
    #[test]
    fn shim_pula_toda_pasta_de_agente_do_path() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join(".tyba/remote-server");
        let (a, b) = (install.join("agent-aaaa"), install.join("agent-bbbb"));
        let real = root.path().join("real");
        for dir in [&a, &b, &real] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let exe = |p: &Path, body: &str| {
            std::fs::write(p, body).unwrap();
            chmod(p, 0o700);
        };
        for (name, body) in HookSet::agent().files() {
            exe(&a.join(name), body);
            exe(&b.join(name), body);
            exe(
                &real.join(name),
                &format!("#!/bin/sh\necho \"REAL-{name} $*\"\n"),
            );
        }
        // Com e sem a barra no fim; o de A vem antes, o de B depois.
        let path = format!(
            "{}:{}/:{}:/usr/bin:/bin",
            a.display(),
            b.display(),
            real.display()
        );
        for (shim, name) in [(&a, "claude"), (&b, "claude"), (&a, "codex")] {
            let mut child = Command::new("/bin/sh")
                .arg(shim.join(name))
                .arg("x")
                .env_clear()
                .env("PATH", &path)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let started = std::time::Instant::now();
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if started.elapsed() > Duration::from_secs(10) {
                    let _ = child.kill();
                    panic!("{name} em laço entre as pastas de agente");
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            let out = child.wait_with_output().unwrap();
            assert!(status.success());
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                format!("REAL-{name} x\n")
            );
        }
    }

    /// A pasta do agente instalada pelo mesmo pipeline: conteúdo, 0500,
    /// e as duas conferidas juntas.
    #[test]
    fn instala_a_pasta_do_agente_com_os_hooks() {
        let host = Host::new();
        let _unseal = Unseal(host.home.path().to_path_buf());
        assert_eq!(locate_guard(&host), HooksLocated::Missing);
        assert_eq!(
            install_guard(&host).unwrap(),
            HooksInstalled::Installed {
                path: HookSet::current().path()
            }
        );
        let agent = HookSet::agent();
        let dir = host.dir_of(&agent);
        assert_eq!(mode(&dir), SEALED);
        for (name, body) in agent.files() {
            let p = dir.join(name);
            assert_eq!(&std::fs::read_to_string(&p).unwrap(), body);
            assert_eq!(mode(&p), SEALED, "{name}");
        }
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            agent.files().len()
        );
        assert!(matches!(host.locate_hooks(), HooksLocated::Ready { .. }));
        assert!(matches!(locate_guard(&host), HooksLocated::Ready { .. }));
        assert!(
            host.hook_leftovers().is_empty(),
            "{:?}",
            host.hook_leftovers()
        );
        // De novo: nada a fazer.
        assert!(matches!(
            install_guard(&host).unwrap(),
            HooksInstalled::AlreadyReady { .. }
        ));

        // Sem a do agente (hooks no lugar), a conferência não dá `Ready`, e
        // instalar põe só ela.
        chmod(&dir, 0o700);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(locate_guard(&host), HooksLocated::Missing);
        assert!(matches!(
            install_guard(&host).unwrap(),
            HooksInstalled::Installed { .. }
        ));
        assert!(matches!(locate_guard(&host), HooksLocated::Ready { .. }));
    }

    /// O sha256 que não bate lá: falha fechado (nada no lugar, temporária
    /// apagada); a próxima instalação põe a pasta. Uma pasta no lugar que
    /// não confere nunca é trocada: `Mismatch`, e o link a recusa.
    #[test]
    fn pasta_do_agente_com_sha_errado_falha_fechado_e_reinstala() {
        let mut host = Host::new();
        let _unseal = Unseal(host.home.path().to_path_buf());
        let agent = HookSet::agent();
        host.install_hooks().unwrap();
        host.faults.corrupt = true;
        let got = host.install_of(&agent);
        assert!(
            matches!(got, Err(InstallError::HooksRemoteMismatch)),
            "{got:?}"
        );
        assert!(!host.dir_of(&agent).exists());
        assert!(
            host.hook_leftovers().is_empty(),
            "{:?}",
            host.hook_leftovers()
        );
        assert_eq!(locate_guard(&host), HooksLocated::Missing);

        host.faults.corrupt = false;
        assert!(matches!(
            install_guard(&host).unwrap(),
            HooksInstalled::Installed { .. }
        ));
        assert!(matches!(locate_guard(&host), HooksLocated::Ready { .. }));

        // Mexida no lugar: `Mismatch`, e instalar não toca.
        let dir = host.dir_of(&agent);
        let shim = dir.join("claude");
        chmod(&dir, 0o700);
        chmod(&shim, 0o700);
        std::fs::write(&shim, "#!/bin/sh\nexec claude \"$@\"\n").unwrap();
        chmod(&shim, SEALED);
        chmod(&dir, SEALED);
        let before = snapshot(&dir);
        assert!(matches!(locate_guard(&host), HooksLocated::Mismatch { .. }));
        assert!(matches!(
            install_guard(&host).unwrap(),
            HooksInstalled::Refused(HooksLocated::Mismatch { .. })
        ));
        assert_eq!(snapshot(&dir), before);
    }

    /// Gate do #516 (1): a pasta no lugar pode estar em uso por uma sessão
    /// viva; mexida, é `Mismatch` e nada a troca nem apaga.
    #[test]
    fn pasta_mexida_nunca_e_trocada_no_lugar() {
        let host = Host::new();
        let _unseal = Unseal(host.home.path().to_path_buf());
        host.install_hooks().unwrap();
        let pre_push = host.hooks_dir().join("pre-push");

        let tamper: [&dyn Fn(); 4] = [
            // Conteúdo trocado.
            &|| {
                chmod(&pre_push, 0o700);
                std::fs::write(&pre_push, "#!/bin/sh\nexit 0\n").unwrap();
                chmod(&pre_push, 0o500);
            },
            // Um hook a mais (que o git rodaria).
            &|| {
                std::fs::write(
                    host.hooks_dir().join("reference-transaction"),
                    "#!/bin/sh\n",
                )
                .unwrap()
            },
            // Um script faltando.
            &|| std::fs::remove_file(host.hooks_dir().join("pre-commit")).unwrap(),
            // Só a pasta aberta para escrita do dono (fica 0700 abaixo).
            &|| {},
        ];
        for (i, change) in tamper.iter().enumerate() {
            host.open_hooks();
            change();
            if i < 3 {
                chmod(&host.hooks_dir(), 0o500);
            }
            let before = snapshot(&host.hooks_dir());
            let before_mode = mode(&host.hooks_dir());
            assert!(
                matches!(host.locate_hooks(), HooksLocated::Mismatch { .. }),
                "caso {i}"
            );
            let calls = host.connects.load(Ordering::SeqCst);
            assert!(
                matches!(
                    host.install_hooks().unwrap(),
                    HooksInstalled::Refused(HooksLocated::Mismatch { .. })
                ),
                "caso {i}"
            );
            assert_eq!(host.connects.load(Ordering::SeqCst), calls, "caso {i}");
            assert_eq!(snapshot(&host.hooks_dir()), before, "caso {i}");
            assert_eq!(mode(&host.hooks_dir()), before_mode, "caso {i}");
            // Reparo do dono ("Remover do servidor"): sem a pasta, instala.
            host.open_hooks();
            std::fs::remove_dir_all(host.hooks_dir()).unwrap();
            host.install_hooks().unwrap();
            assert!(matches!(host.locate_hooks(), HooksLocated::Ready { .. }));
        }
    }

    /// Gate do #516 (1): TYBA Dev e release da mesma versão, com hooks
    /// diferentes, não tocam a pasta um do outro.
    #[test]
    fn dois_builds_com_hooks_diferentes_convivem() {
        let host = Host::new();
        let _unseal = Unseal(host.home.path().to_path_buf());
        let (a, b) = (HookSet::current(), other_build());
        host.install_of(&a).unwrap();
        let before = snapshot(&host.dir_of(&a));
        assert_eq!(host.locate_of(&b), HooksLocated::Missing);
        assert!(matches!(
            host.install_of(&b).unwrap(),
            HooksInstalled::Installed { .. }
        ));
        // E de volta (login com "Sempre" em cada um): nada é trocado.
        for set in [&a, &b, &a] {
            assert!(matches!(
                host.install_of(set).unwrap(),
                HooksInstalled::AlreadyReady { .. }
            ));
        }
        assert_eq!(snapshot(&host.dir_of(&a)), before);
        assert!(matches!(host.locate_of(&a), HooksLocated::Ready { .. }));
        assert!(matches!(host.locate_of(&b), HooksLocated::Ready { .. }));
        assert_ne!(host.dir_of(&a), host.dir_of(&b));
        // Cada build aponta o env para a sua.
        let home = host.home.path().to_str().unwrap();
        let env_b = with_hooks_of(Vec::new(), home, &b).unwrap();
        assert!(env_b.contains(&(
            "GIT_CONFIG_VALUE_0".to_string(),
            host.dir_of(&b).display().to_string()
        )));
    }

    /// PATH do "host" com só estas ferramentas (e `sh`).
    fn path_with(tools: &[&str]) -> tempfile::TempDir {
        let bin = tempfile::tempdir().unwrap();
        for tool in tools {
            let found = ["/usr/bin", "/bin", "/usr/local/bin", "/opt/homebrew/bin"]
                .iter()
                .map(|d| Path::new(d).join(tool))
                .find(|p| p.exists())
                .unwrap_or_else(|| panic!("{tool} não achado"));
            std::os::unix::fs::symlink(found, bin.path().join(tool)).unwrap();
        }
        std::os::unix::fs::symlink("/bin/sh", bin.path().join("sh")).unwrap();
        bin
    }

    const BASE_TOOLS: [&str; 9] = [
        "uname", "id", "stat", "ls", "wc", "chmod", "find", "rm", "cat",
    ];

    fn hash_tool() -> &'static str {
        if Path::new("/usr/bin/sha256sum").exists() || Path::new("/bin/sha256sum").exists() {
            "sha256sum"
        } else {
            "shasum"
        }
    }

    /// Gate do #516 (1): o `rename` que falha não deixa o host sem a pasta de
    /// hooks que as sessões usam.
    #[test]
    fn rename_que_falha_nao_deixa_o_host_sem_pasta() {
        let a = HookSet::current();
        let b = other_build();
        // Sem `posix-rename` e sem `mv`: o `rename` da nova falha.
        let mut tools = BASE_TOOLS.to_vec();
        tools.push(hash_tool());
        let bin = path_with(&tools);
        let mut host = Host::with_path(Some(&bin.path().display().to_string()));
        let _unseal = Unseal(host.home.path().to_path_buf());
        host.install_of(&a).unwrap_or_else(|e| panic!("{e}"));
        let before = snapshot(&host.dir_of(&a));
        host.faults.posix_rename = Some(RemoteError::Denied);
        let got = host.install_of(&b);
        assert!(matches!(got, Err(InstallError::Ssh(_))), "{got:?}");
        assert!(!host.dir_of(&b).exists());
        assert!(
            host.hook_leftovers().is_empty(),
            "{:?}",
            host.hook_leftovers()
        );
        assert_eq!(snapshot(&host.dir_of(&a)), before);
        assert!(matches!(host.locate_of(&a), HooksLocated::Ready { .. }));
    }

    #[test]
    fn unsafe_para_sem_tocar() {
        let host = Host::new();
        let _unseal = Unseal(host.home.path().to_path_buf());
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
        let _unseal = Unseal(host.home.path().to_path_buf());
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
        assert!(!host.hooks_dir().exists());
    }

    #[test]
    fn sem_posix_rename_usa_mv() {
        let mut host = Host::new();
        let _unseal = Unseal(host.home.path().to_path_buf());
        host.faults.posix_rename = Some(RemoteError::Sftp {
            code: 8,
            message: "unsupported".into(),
        });
        assert!(matches!(
            host.install_hooks().unwrap(),
            HooksInstalled::Installed { .. }
        ));
        assert!(
            host.hook_leftovers().is_empty(),
            "{:?}",
            host.hook_leftovers()
        );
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

    fn age(dir: &Path, secs: u64) {
        std::fs::File::open(dir)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn conexao_caida_limpa_e_a_varredura_leva_as_velhas() {
        let mut host = Host::new();
        let _unseal = Unseal(host.home.path().to_path_buf());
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

        // Temporária largada por uma instalação que caiu de vez.
        let id = HookSet::current().id();
        let u = "0123456789abcdef0123456789abcdef";
        let stale = host.install_dir().join(format!(".hooks-{id}.{u}.tmp"));
        std::fs::create_dir(&stale).unwrap();
        std::fs::write(stale.join("pre-push"), "x").unwrap();
        age(&stale, 2 * STALE_TMP);
        chmod(&stale, 0o500);
        // Ficam: temporária nova (instalação em curso), de outro conjunto,
        // nome parecido, e a pasta de hooks de outro build (em uso).
        let other = other_build().id();
        let keep = [
            host.install_dir()
                .join(format!(".hooks-{id}.{}.tmp", "f".repeat(32))),
            host.install_dir().join(format!(".hooks-{other}.{u}.tmp")),
            host.install_dir().join(format!(".hooks-{id}.{u}.old")),
            host.install_dir().join(format!("hooks-{other}")),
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
        assert!(!stale.exists());
        for d in &keep {
            assert!(d.is_dir(), "{d:?}");
        }
    }

    #[test]
    fn sem_ferramenta_de_hash() {
        let mut tools = BASE_TOOLS.to_vec();
        tools.push("mv");
        let bin = path_with(&tools);
        let host = Host::with_path(Some(&bin.path().display().to_string()));
        let _unseal = Unseal(host.home.path().to_path_buf());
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
        let _unseal = Unseal(host.home.path().to_path_buf());
        host.install_hooks().unwrap();
        let home = host.home.path().to_str().unwrap().to_string();
        let env = with_remote_hooks(Vec::new(), &home).unwrap();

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
