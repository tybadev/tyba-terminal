//! Nota como `.md` no disco (B5).
//!
//! Cada nó Nota de um grafo com pasta (e consentido) é um arquivo em
//! `<Graph::dir>/<notes_dir>/<nome>.md`, com `notes_dir` do `config.toml`
//! (`[orbit] notes_dir`, padrão `.tyba/notas`). **O disco é a fonte da
//! verdade**: o `markdown` do nó no grafo (SQLite) é o cache do último texto
//! combinado com o arquivo (redigido, ver [`cache_of`]), e é dele que agente,
//! export, molde e run leem.
//!
//! - O vínculo nó → arquivo mora na tabela `orbit_note_file` ([`Link`]), com o
//!   hash do cache combinado. Vínculo e banco são gravados juntos, sob o mesmo
//!   lock ([`NoteFiles::sync`] chama quem grava o grafo antes de gravar os
//!   vínculos). A decisão de cada nota sai do texto de onde quem chama partiu
//!   (`before`), não só do vínculo: nota que o chamador não mexeu sempre adota
//!   o disco.
//! - Conflito: o dono grava sobre uma versão que não é mais a do disco, ou o
//!   disco muda numa nota com cadeado, ou numa nota com edição do banco ainda
//!   não gravada (pasta fora do ar). Nada vai para o disco e nada do disco
//!   entra no banco: as duas versões ficam no vínculo (sobrevivem ao fechar o
//!   app) até o dono escolher ([`NoteFiles::resolve`]).
//! - Arquivo apagado fora: o nó fica com o último texto, sem edição e sem
//!   agente ([`NoteFiles::is_missing`]); "Gravar de novo" ([`NoteFiles::rewrite`])
//!   ou "Remover nó" ([`NoteFiles::remove`]). Um `.md` novo e único na mesma
//!   pasta com o mesmo texto (um `mv`) passa a ser o arquivo do nó.
//! - Erro de leitura ou de pasta nunca some em silêncio: estado `error` com
//!   evento para o dono, falha para o agente, e o texto do banco fica.
//! - Grafo sem pasta ou importado sem consentimento: a nota fica só no banco.
//!
//! Segurança: a pasta das notas não pode sair da do grafo (relativa, sem
//! `..`, nenhum componente symlink); o arquivo é lido e gravado por
//! [`crate::config::fsguard`] (symlink só para dentro, teto de tamanho,
//! gravação atômica que não substitui arquivo que mudou depois da leitura).
//! A pasta criada pelo TYBA nasce com `.gitignore` (`*`): as notas moram na
//! árvore de trabalho e ficam fora do git por padrão.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Instant;

use parking_lot::Mutex;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{Graph, NodeKind, Stored};
use crate::config::fsguard::{self, Expect};
use crate::config::schema::{is_rel_dir, DEFAULT_ORBIT_NOTES_DIR};
use crate::session::store::Store;

/// Teto do `.md` de uma nota. Maior que isso não é lido (fica o cache).
pub const MAX_NOTE_BYTES: u64 = 1024 * 1024;
/// Payload: [`NoteEvent::Changed`].
pub const EVENT_CHANGED: &str = "orbit://note-changed";
/// Payload: [`NoteEvent::Conflict`].
pub const EVENT_CONFLICT: &str = "orbit://note-conflict";
/// Payload: [`NoteEvent::Missing`].
pub const EVENT_MISSING: &str = "orbit://note-missing";
/// Payload: [`NoteEvent::Error`].
pub const EVENT_ERROR: &str = "orbit://note-error";
/// Payload: [`NoteEvent::Sensitive`].
pub const EVENT_SENSITIVE: &str = "orbit://note-sensitive";
/// Tamanho máximo do nome derivado do título (sem `-N` e `.md`).
const MAX_SLUG_CHARS: usize = 60;
/// Nomes que o Windows reserva (com qualquer extensão).
const RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// As duas versões de um conflito, até o dono escolher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub disk: String,
    pub mine: String,
}

/// Vínculo nó → `.md`, uma linha de `orbit_note_file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub node_id: String,
    /// A pasta das notas (absoluta, canônica) quando o vínculo nasceu: trocar
    /// a pasta do grafo ou o `notes_dir` faz o vínculo não valer mais, e a
    /// nota grava de novo na pasta nova (sem sobrescrever).
    pub dir: String,
    pub file: String,
    /// sha256 do conteúdo do arquivo (cru) combinado com o banco.
    pub hash: String,
    /// sha256 do texto do banco combinado com o arquivo. Difere de `hash`
    /// quando a redação pegou algo no arquivo: a nota é sensível e só
    /// leitura no TYBA. Não depende dos literais da redação (que mudam a
    /// cada processo): é o que foi gravado.
    pub cache_hash: String,
    /// Conflito pendente: só enquanto o dono não escolhe.
    pub conflict: Option<Pending>,
}

/// O que o core avisa ao front. `path` é sempre relativo à pasta do grafo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum NoteEvent {
    /// O arquivo mudou fora (ou foi movido) e ninguém editava: o texto novo.
    Changed {
        graph_id: String,
        node_id: String,
        title: String,
        markdown: String,
        path: String,
        /// A base que o front manda de volta ao gravar ([`NoteFiles::owner_save`]).
        hash: String,
    },
    /// Disco e TYBA divergem e o dono escolhe. Nada foi gravado.
    Conflict {
        graph_id: String,
        node_id: String,
        disk: String,
        mine: String,
    },
    /// O arquivo sumiu: o nó fica com o último texto, sem edição. Com
    /// conflito pendente, `mine` é a versão do dono (o que "Gravar de novo"
    /// grava); sem, `None`.
    Missing {
        graph_id: String,
        node_id: String,
        path: String,
        mine: Option<String>,
    },
    /// A pasta ou o arquivo foi recusado (link para fora, grande demais,
    /// sem permissão…). O texto do banco fica.
    Error {
        graph_id: String,
        node_id: String,
        message: String,
    },
    /// O dono tentou editar uma nota cujo arquivo tem dado sensível: nada
    /// foi gravado; a edição é no editor.
    Sensitive {
        graph_id: String,
        node_id: String,
        path: String,
    },
}

impl NoteEvent {
    pub fn name(&self) -> &'static str {
        match self {
            NoteEvent::Changed { .. } => EVENT_CHANGED,
            NoteEvent::Conflict { .. } => EVENT_CONFLICT,
            NoteEvent::Missing { .. } => EVENT_MISSING,
            NoteEvent::Error { .. } => EVENT_ERROR,
            NoteEvent::Sensitive { .. } => EVENT_SENSITIVE,
        }
    }
}

/// Estado de cada nota para a tela ([`NoteFiles::states`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum NoteStatus {
    /// Só no banco: grafo sem pasta.
    Local,
    /// Grafo importado ainda não consentido: a nota fica no banco até o
    /// dono confirmar (ou gravar o grafo).
    Unconsented,
    /// Grafo com pasta, nota ainda sem arquivo nela (grafo de antes do B5,
    /// pasta das notas trocada): o `.md` nasce no próximo abrir ou gravar.
    Unlinked,
    Disk {
        path: String,
    },
    /// Sem arquivo. `mine`: a versão do dono de um conflito pendente.
    Missing {
        path: String,
        mine: Option<String>,
    },
    /// O arquivo tem dado que a redação pega: o banco guarda a versão
    /// redigida e a nota é só leitura no TYBA (edita-se no editor).
    Sensitive {
        path: String,
    },
    Conflict {
        path: String,
        disk: String,
        mine: String,
    },
    /// A pasta ou o arquivo foi recusado (link para fora, grande demais…).
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteState {
    pub node_id: String,
    /// Hash do texto da nota no grafo: a base que o front manda ao gravar.
    pub hash: String,
    #[serde(flatten)]
    pub status: NoteStatus,
}

type Key = (String, String);

#[derive(Default)]
struct Inner {
    /// Hash do texto que o front tem de cada nota (o que ele recebeu). Sem
    /// entrada, vale o hash do vínculo.
    front_base: HashMap<Key, String>,
    missing: HashSet<Key>,
    errors: HashMap<Key, String>,
    /// Hash da última edição recusada por nota sensível: o aviso sai uma
    /// vez por edição, não a cada save.
    sensitive_tried: HashMap<Key, String>,
}

/// Quem grava.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// O front, com a base dele.
    Owner,
    /// Agente, plano, molde, import, "Manter": base = o texto de onde partiu.
    Core,
    /// Abrir o grafo: lê e migra.
    Open,
    /// A lista de grafos: lê, sem criar pasta nem arquivo.
    Refresh,
    /// O watcher: lê, sem criar; segue `mv`.
    Watch,
}

impl Origin {
    fn reads_only(self) -> bool {
        matches!(self, Origin::Refresh | Origin::Watch)
    }
}

type Emit = Box<dyn Fn(NoteEvent) + Send + Sync>;
type OnSaved = Box<dyn Fn(&Graph) + Send + Sync>;
type NotesDir = Box<dyn Fn() -> String + Send + Sync>;
type Persist<'a> = &'a mut dyn FnMut(&Graph) -> Result<(), String>;

pub struct NoteFiles {
    store: Arc<Store>,
    /// O `[orbit] notes_dir` vigente (lido a cada uso: o `config.toml` muda
    /// ao vivo). Inválido ou vazio: [`DEFAULT_ORBIT_NOTES_DIR`].
    notes_dir: NotesDir,
    emit: Emit,
    /// Grafo regravado aqui (watcher, conflito resolvido, nó removido): o
    /// run aberto fica sabendo. Chamado sem o lock daqui.
    on_saved: OnSaved,
    inner: Mutex<Inner>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    watched: Mutex<HashSet<PathBuf>>,
    /// Teste: roda entre a fase 1 e a fase 2 do [`Self::sync`].
    #[cfg(test)]
    pub(crate) before_commit: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

pub type SharedNoteFiles = Arc<NoteFiles>;

pub fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// O texto do disco como entra no banco: redigido como a escrita de agente
/// (`talk::note_text`). O arquivo do dono não muda.
pub fn cache_of(disk: &str) -> String {
    crate::session::redact::redact(disk).into_owned()
}

fn fold(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        'ñ' => 'n',
        c => c,
    }
}

/// Nome de arquivo a partir do título: minúsculas ASCII, números e `-`
/// (acento cai), sem `.md` do fim, até [`MAX_SLUG_CHARS`]. Vazio: `nota`.
/// Nome reservado do Windows (`con`, `nul`, `com1`…) ganha `-nota`. O
/// resultado sempre passa em `run::safe_component`.
pub fn slug(title: &str) -> String {
    let t = title.trim();
    let t = t
        .strip_suffix(".md")
        .or_else(|| t.strip_suffix(".MD"))
        .unwrap_or(t);
    let mut out = String::new();
    for c in t.chars().flat_map(char::to_lowercase).map(fold) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut out: String = out.chars().take(MAX_SLUG_CHARS).collect();
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "nota".into()
    } else if RESERVED.contains(&out.as_str()) {
        format!("{out}-nota")
    } else {
        out
    }
}

/// O título que vem do nome de um arquivo (`mv` fora): a régua do título do
/// nó ([`super::title_problem`]): uma linha, até [`super::MAX_TITLE_CHARS`].
fn title_from_file(file: &str) -> String {
    let stem = file.strip_suffix(".md").unwrap_or(file);
    let clean: String = stem
        .chars()
        .map(|c| if super::breaks_line(c) { ' ' } else { c })
        .take(super::MAX_TITLE_CHARS)
        .collect();
    let clean = clean.trim().to_string();
    if clean.is_empty() {
        "nota".into()
    } else {
        clean
    }
}

/// O arquivo ainda corresponde ao título? `plano.md` e `plano-3.md` servem
/// para "Plano".
fn fits(file: &str, title: &str) -> bool {
    let want = slug(title);
    let Some(stem) = file.strip_suffix(".md") else {
        return false;
    };
    stem == want
        || stem
            .strip_prefix(&want)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn names(title: &str) -> impl Iterator<Item = String> {
    let base = slug(title);
    (1..).map(move |n| {
        if n == 1 {
            format!("{base}.md")
        } else {
            format!("{base}-{n}.md")
        }
    })
}

/// Chave de comparação de nome de arquivo: sem caixa e sem acento (o NFC
/// e o NFD de um nome latino dão a mesma chave). APFS e NTFS não distinguem
/// caixa (e o APFS, normalização): dois nomes com a mesma chave podem ser o
/// mesmo arquivo físico, e dois nós nunca ficam no mesmo arquivo.
fn name_key(name: &str) -> String {
    name.chars()
        .flat_map(char::to_lowercase)
        .map(fold)
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .collect()
}

/// `<slug>.md`, `<slug>-2.md`… o primeiro que não existe no disco nem está
/// tomado por outro vínculo (`taken` guarda [`name_key`]). Nunca sobrescreve.
fn free_name(dir: &Path, title: &str, taken: &HashSet<String>) -> String {
    names(title)
        .find(|name| !taken.contains(&name_key(name)) && !exists(&dir.join(name)))
        .expect("sempre há um nome livre")
}

/// Erro com caminho absoluto vira relativo à pasta do grafo (a tela nunca
/// mostra caminho absoluto), e a frase do `fsguard` pensada para `~/.tyba`
/// diz a pasta certa.
fn rel_err(e: String, base: &Path) -> String {
    rel_err_in(e, base, NOTES_WORDS)
}

fn rel_err_in(e: String, base: &Path, words: DirWords) -> String {
    let b = base.to_string_lossy();
    e.replace(&format!("{b}/"), "")
        .replace(&format!("{b}\\"), "")
        .replace(b.as_ref(), ".")
        .replace(
            "aponta para fora de ~/.tyba/",
            &format!("aponta para fora {}", words.of_folder),
        )
}

/// Como as recusas de uma pasta privada do grafo falam dela: a das notas
/// (B5) ou a de recortes do Design Mode (B7).
#[derive(Debug, Clone, Copy)]
pub struct DirWords {
    /// "a pasta das notas".
    pub folder: &'static str,
    /// "da pasta das notas".
    pub of_folder: &'static str,
    /// "a nota".
    pub item: &'static str,
}

const NOTES_WORDS: DirWords = DirWords {
    folder: "a pasta das notas",
    of_folder: "da pasta das notas",
    item: "a nota",
};

/// A pasta das notas dentro de `graph_dir`, conferida: cada componente é
/// pasta de verdade (symlink é recusado, nunca seguido), e a final é do
/// usuário e sem escrita de outros. Com `create`, cria o que falta; a pasta
/// final criada aqui ganha um `.gitignore` com `*` (nunca por cima de um que
/// exista). `Ok(None)`: não existe e não era para criar. Erros com caminho
/// relativo à pasta do grafo.
pub fn notes_dir_in(graph_dir: &str, rel: &str, create: bool) -> Result<Option<PathBuf>, String> {
    let rel = if is_rel_dir(rel) {
        rel
    } else {
        DEFAULT_ORBIT_NOTES_DIR
    };
    let (dir, created) = match private_dir_in(graph_dir, rel, create, NOTES_WORDS)? {
        Some(found) => found,
        None => return Ok(None),
    };
    if created {
        // As notas moram na árvore de trabalho: fora do git por padrão.
        let _ = fsguard::write_inside(&dir, &dir.join(".gitignore"), "*\n", Expect::Absent);
    }
    Ok(Some(dir))
}

/// Uma pasta privada dentro de `graph_dir` (`rel`, relativa), conferida
/// como a das notas: cada componente é pasta de verdade (symlink é recusado,
/// nunca seguido), e a final é do usuário e sem escrita de outros. Com
/// `create`, cria o que falta. Devolve a pasta e se a final foi criada
/// agora; `Ok(None)`: não existe e não era para criar. As recusas falam da
/// pasta com `words`, com caminho relativo à pasta do grafo.
pub fn private_dir_in(
    graph_dir: &str,
    rel: &str,
    create: bool,
    words: DirWords,
) -> Result<Option<(PathBuf, bool)>, String> {
    if graph_dir.is_empty() || !Path::new(graph_dir).is_absolute() {
        return Err("o grafo não tem pasta".into());
    }
    let base = std::fs::canonicalize(graph_dir).map_err(|e| format!("pasta do grafo: {e}"))?;
    let shown = |p: &Path| {
        p.strip_prefix(&base)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| rel.to_string())
    };
    let mut cur = base.clone();
    let mut created = false;
    for comp in Path::new(rel).components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(part) => cur.push(part),
            _ => return Err(format!("{} tem que ficar dentro da do grafo", words.folder)),
        }
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!(
                    "{}: é um link simbólico; {} não segue link",
                    shown(&cur),
                    words.item
                ))
            }
            Ok(m) if !m.is_dir() => return Err(format!("{}: não é uma pasta", shown(&cur))),
            Ok(_) => created = false,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
                fsguard::create_dir_private(&cur)
                    .map_err(|e| format!("{}: não deu para criar: {e}", shown(&cur)))?;
                created = true;
            }
            Err(e) => return Err(format!("{}: {e}", shown(&cur))),
        }
    }
    let dir = fsguard::check_root(&cur).map_err(|e| rel_err_in(e, &base, words))?;
    if !dir.starts_with(&base) {
        return Err(format!("{} saiu da pasta do grafo", words.folder));
    }
    Ok(Some((dir, created)))
}

/// Lê o `.md` (teto, symlink só para dentro). `\r\n` vira `\n`; outro
/// caractere de controle recusa (o grafo não grava texto com ele).
fn read_note(
    dir: &Path,
    file: &str,
    base: &Path,
) -> Result<Option<(String, fsguard::FileId)>, String> {
    let Some((text, id)) = fsguard::read_capped_with_id(dir, &dir.join(file), MAX_NOTE_BYTES)
        .map_err(|e| rel_err(e, base))?
    else {
        return Ok(None);
    };
    let text = if text.contains('\r') {
        text.replace("\r\n", "\n")
    } else {
        text
    };
    if super::has_control_chars(&text) {
        return Err(ui_err(
            "control_char",
            format!("{file}: tem caractere de controle; não carreguei"),
            &[("file", file)],
        ));
    }
    Ok(Some((text, id)))
}

/// Erro de nota que chega à tela: `AppError` em JSON (código
/// `orbit_note.<code>`, traduzido no front por `translateError`), com a frase
/// em pt-BR em `text` — [`plain`] a devolve a quem não é tela (o agente, o
/// log).
fn ui_err(code: &str, text: String, params: &[(&str, &str)]) -> String {
    let mut e = crate::error::AppError::new(&format!("orbit_note.{code}")).with("text", text);
    for (k, v) in params {
        e = e.with(k, *v);
    }
    e.json()
}

/// A frase em pt-BR de um erro de nota ([`ui_err`]); texto solto passa igual.
pub fn plain(e: &str) -> String {
    serde_json::from_str::<serde_json::Value>(e)
        .ok()
        .and_then(|v| v["params"]["text"].as_str().map(str::to_string))
        .unwrap_or_else(|| e.to_string())
}

/// O erro para a tela: o de [`ui_err`] fica; texto solto (do sistema de
/// arquivos, da pasta) vai como `orbit_note.detail`, sem tradução do detalhe.
fn to_ui(e: String) -> String {
    if serde_json::from_str::<serde_json::Value>(&e).is_ok_and(|v| v["code"].is_string()) {
        return e;
    }
    ui_err("detail", e.clone(), &[("detail", &e)])
}

fn write_note(
    dir: &Path,
    file: &str,
    text: &str,
    expect: Expect,
    base: &Path,
) -> Result<(), String> {
    if text.len() as u64 > MAX_NOTE_BYTES {
        return Err(too_big());
    }
    fsguard::write_inside(dir, &dir.join(file), text, expect).map_err(|e| rel_err(e, base))
}

fn too_big() -> String {
    let kib = (MAX_NOTE_BYTES / 1024).to_string();
    ui_err(
        "too_big",
        format!("a nota passa de {kib} KiB; não gravei"),
        &[("kib", &kib)],
    )
}

/// A fase 1 do [`write_note`] no [`NoteFiles::sync`]: as mesmas conferências
/// e a temp já gravada ao lado do `.md`; o `.md` só muda no commit.
fn prepare_note(
    dir: &Path,
    file: &str,
    text: &str,
    expect: Expect,
    base: &Path,
) -> Result<fsguard::Prepared, String> {
    if text.len() as u64 > MAX_NOTE_BYTES {
        return Err(too_big());
    }
    fsguard::prepare_inside(dir, &dir.join(file), text, expect).map_err(|e| rel_err(e, base))
}

/// O que o [`NoteFiles::sync`] faz no disco na fase 2, depois que todas as
/// notas decidiram sem falha: gravações preparadas (a temp já existe) e
/// renomeações de nó, de uma nota (`node`). Largar sem fazer apaga só as
/// temps.
enum DiskOp {
    Write {
        node: String,
        prepared: fsguard::Prepared,
        /// A pasta do grafo (o erro sai com o caminho relativo).
        base: PathBuf,
        /// O texto que a nota fica no banco se a troca falhar: o do dono
        /// (vira conflito quando o arquivo voltar), ou o do banco na escrita
        /// do core (o arquivo não mudou).
        keep: String,
    },
    Rename {
        node: String,
        dir: PathBuf,
        from: String,
        to: String,
    },
}

impl DiskOp {
    fn node(&self) -> &str {
        match self {
            DiskOp::Write { node, .. } | DiskOp::Rename { node, .. } => node,
        }
    }
}

/// Uma nota cuja fase 2 falhou ([`commit_disk`]).
struct DiskFail {
    node: String,
    error: String,
    /// A gravação falhou: o disco dela ficou como estava, e o texto do banco
    /// passa a `keep`. `None`: gravou (ou não tinha o que gravar) e só o
    /// `mv` falhou: o arquivo segue no nome antigo.
    keep: Option<String>,
    /// O nome antigo, quando o `mv` falhou.
    from: Option<String>,
}

/// Renomeia sem sobrescrever: link duro + apagar o velho; sem link duro no
/// sistema de arquivos, `rename` só se o destino estiver livre.
fn rename_no_clobber(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(from, to) {
        Ok(()) => std::fs::remove_file(from),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e),
        Err(_) => {
            if exists(to) {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
    }
}

/// A fase 2 do [`NoteFiles::sync`], nota a nota: a gravação, depois o
/// `mv` (a gravação de uma nota renomeada vai ao nome antigo). A falha de
/// uma nota para só ela (a temp que sobrou sai) e volta em [`DiskFail`]; as
/// outras seguem.
fn commit_disk(ops: Vec<DiskOp>) -> Vec<DiskFail> {
    let mut by_node: Vec<(String, Vec<DiskOp>)> = Vec::new();
    for op in ops {
        match by_node.iter_mut().find(|(n, _)| n == op.node()) {
            Some((_, list)) => list.push(op),
            None => by_node.push((op.node().to_string(), vec![op])),
        }
    }
    let mut failed = Vec::new();
    for (node, mut list) in by_node {
        list.sort_by_key(|op| matches!(op, DiskOp::Rename { .. }));
        for op in list {
            let fail = match op {
                DiskOp::Write {
                    prepared,
                    base,
                    keep,
                    ..
                } => prepared.commit().err().map(|e| DiskFail {
                    node: node.clone(),
                    error: rel_err(e, &base),
                    keep: Some(keep),
                    from: None,
                }),
                DiskOp::Rename { dir, from, to, .. } => {
                    rename_no_clobber(&dir.join(&from), &dir.join(&to))
                        .err()
                        .map(|e| DiskFail {
                            node: node.clone(),
                            error: ui_err(
                                "rename_failed",
                                format!("não deu para renomear {from} para {to}: {e}"),
                                &[("from", &from), ("to", &to), ("detail", &e.to_string())],
                            ),
                            keep: None,
                            from: Some(from),
                        })
                }
            };
            if let Some(f) = fail {
                failed.push(f);
                break;
            }
        }
    }
    failed
}

fn note_text(graph: &Graph, node: &str) -> Option<String> {
    graph
        .nodes
        .iter()
        .find(|n| n.id == node)
        .and_then(|n| match &n.kind {
            NodeKind::Note { markdown, .. } => Some(markdown.clone()),
            _ => None,
        })
}

fn set_text(graph: &mut Graph, node: &str, text: &str) {
    if let Some(NodeKind::Note { markdown, .. }) = graph
        .nodes
        .iter_mut()
        .find(|n| n.id == node)
        .map(|n| &mut n.kind)
    {
        if markdown != text {
            *markdown = text.to_string();
        }
    }
}

/// O texto da nota no banco agora (sob o lock); sem ele, o de onde quem
/// chama partiu; sem os dois (nota nova), o que chegou.
fn db_text(current: Option<&Graph>, before: Option<&Graph>, id: &str, text: &str) -> String {
    current
        .and_then(|c| note_text(c, id))
        .or_else(|| before.and_then(|b| note_text(b, id)))
        .unwrap_or_else(|| text.to_string())
}

/// O que uma passada de [`NoteFiles::sync`] decidiu e só vale se o banco
/// gravar: vínculos, estados e eventos.
#[derive(Default)]
struct Plan {
    links: Vec<Link>,
    events: Vec<NoteEvent>,
    front_base: Vec<(Key, String)>,
    /// Bases que só entram se ainda não houver (o front tem o texto velho).
    front_base_old: Vec<(Key, String)>,
    sensitive_tried: Vec<(Key, String)>,
    /// A fase 2: o disco, só se nenhuma nota falhou.
    disk: Vec<DiskOp>,
}

impl NoteFiles {
    pub fn new(
        store: Arc<Store>,
        notes_dir: impl Fn() -> String + Send + Sync + 'static,
        emit: impl Fn(NoteEvent) + Send + Sync + 'static,
        on_saved: impl Fn(&Graph) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            notes_dir: Box::new(notes_dir),
            emit: Box::new(emit),
            on_saved: Box::new(on_saved),
            inner: Mutex::new(Inner::default()),
            watcher: Mutex::new(None),
            watched: Mutex::new(HashSet::new()),
            #[cfg(test)]
            before_commit: Mutex::new(None),
        })
    }

    pub(crate) fn rel(&self) -> String {
        (self.notes_dir)()
    }

    fn dir_of(&self, graph: &Graph, create: bool) -> Result<Option<PathBuf>, String> {
        notes_dir_in(&graph.dir, &self.rel(), create)
    }

    /// Caminho relativo à pasta do grafo, para a tela (nunca o absoluto).
    fn shown(&self, graph: &Graph, dir: &Path, file: &str) -> String {
        let full = dir.join(file);
        std::fs::canonicalize(&graph.dir)
            .ok()
            .and_then(|base| full.strip_prefix(base).ok().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from(file))
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn links(&self, graph_id: &str) -> Result<HashMap<String, Link>, String> {
        Ok(self
            .store
            .orbit_note_files(graph_id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|l| (l.node_id.clone(), l))
            .collect())
    }

    fn save_link(&self, graph_id: &str, link: &Link) -> Result<(), String> {
        self.store
            .set_orbit_note_file(graph_id, link)
            .map_err(|e| e.to_string())
    }

    fn save_graph(&self, graph: &Graph, consented: bool) -> Result<(), String> {
        self.store
            .save_orbit_graph(graph, consented, None)
            .map_err(|e| e.to_string())
    }

    // ------------------------------------------------------------ entradas

    /// O dono salvou o grafo (front). Sob o lock: lê o grafo de antes, acerta
    /// o texto das notas com o disco (grava o que ele editou sobre a versão
    /// atual, adota o disco no que ele não mexeu, abre conflito no resto) e
    /// chama `persist` para o banco. Devolve o grafo gravado.
    ///
    /// `bases`: nó → hash do texto sobre o qual o front editou (o `hash` de
    /// [`NoteState`] ou [`NoteEvent::Changed`]). Nota sem base usa a última
    /// que o core entregou ou, sem ela, a do vínculo — aí, por segurança,
    /// texto adotado fora conta como não visto (conflito, não gravação).
    pub fn owner_save(
        &self,
        mut graph: Graph,
        bases: &HashMap<String, String>,
        persist: Persist,
    ) -> Result<Graph, String> {
        let mut inner = self.inner.lock();
        let before = self
            .store
            .get_orbit_graph(&graph.id)
            .map_err(|e| e.to_string())?
            .map(|s| s.value);
        self.sync(
            &mut inner,
            before.as_ref(),
            &mut graph,
            true,
            Origin::Owner,
            bases,
            persist,
        )?;
        drop(inner);
        Ok(graph)
    }

    /// Escrita do próprio core (agente pela memória, plano, molde, import,
    /// "Manter"). `before` é o grafo de onde quem chama partiu: nota que ele
    /// não mexeu adota o disco; nota que ele mudou grava só se o disco ainda
    /// é aquele texto, senão erro e nada é gravado (nem banco, nem vínculo).
    /// Exceção: o arquivo que muda entre preparar e trocar (fase 2) deixa só
    /// aquela nota no texto do banco, com evento de erro; as outras gravam.
    pub fn core_save(
        &self,
        before: Option<&Graph>,
        graph: &mut Graph,
        consented: bool,
        persist: Persist,
    ) -> Result<(), String> {
        let mut inner = self.inner.lock();
        self.sync(
            &mut inner,
            before,
            graph,
            consented,
            Origin::Core,
            &HashMap::new(),
            persist,
        )
    }

    /// Abrir o grafo: o texto que mudou no disco com o app fechado entra, e a
    /// nota ainda sem arquivo (de antes do B5) vai para o disco. Grava pelo
    /// `persist` se mudou.
    pub fn open(&self, stored: &mut Stored<Graph>, persist: Persist) -> Result<(), String> {
        self.read_in(stored, Origin::Open, persist)
    }

    /// Como [`Self::open`], só lendo: a lista de grafos traz o texto novo
    /// do disco, mas não cria `.tyba/notas` em toda pasta de grafo.
    pub fn refresh(&self, stored: &mut Stored<Graph>, persist: Persist) -> Result<(), String> {
        self.read_in(stored, Origin::Refresh, persist)
    }

    fn read_in(
        &self,
        stored: &mut Stored<Graph>,
        origin: Origin,
        persist: Persist,
    ) -> Result<(), String> {
        let mut inner = self.inner.lock();
        // O que foi lido antes do lock pode estar velho.
        if let Some(fresh) = self
            .store
            .get_orbit_graph(&stored.value.id)
            .map_err(|e| e.to_string())?
        {
            *stored = fresh;
        }
        let before = stored.value.clone();
        self.sync(
            &mut inner,
            Some(&before),
            &mut stored.value,
            stored.consented,
            origin,
            &HashMap::new(),
            persist,
        )
    }

    /// O coração: decide nota a nota, grava os `.md` que precisa, chama
    /// `persist` (o banco) e só depois grava vínculos, estados e eventos.
    /// Com falha do core, nada disso acontece.
    #[allow(clippy::too_many_arguments)]
    fn sync(
        &self,
        inner: &mut Inner,
        before: Option<&Graph>,
        graph: &mut Graph,
        consented: bool,
        origin: Origin,
        bases: &HashMap<String, String>,
        persist: Persist,
    ) -> Result<(), String> {
        let input = graph.clone();
        let links = self.links(&graph.id)?;
        // O banco agora, sob o lock: é com ele que o vínculo foi combinado.
        let current = self
            .store
            .get_orbit_graph(&graph.id)
            .map_err(|e| e.to_string())?
            .map(|s| s.value);
        let current = current.as_ref();
        let mut plan = Plan::default();
        let mut gone: Vec<String> = Vec::new();
        let notes: HashSet<String> = graph
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Note { .. }))
            .map(|n| n.id.clone())
            .collect();
        if !origin.reads_only() {
            // Nota que saiu do grafo: o vínculo vai junto; o arquivo fica
            // (é do dono, e o B2 mostra `.md` sem nó).
            gone = links
                .keys()
                .filter(|id| !notes.contains(*id))
                .cloned()
                .collect();
        }
        let mut failure: Option<String> = None;
        let mut errors: Vec<(Key, Option<String>)> = Vec::new();
        let mut missing: Vec<(Key, bool)> = Vec::new();
        let mut watch_dir: Option<PathBuf> = None;
        if !(graph.dir.is_empty() || !consented || notes.is_empty()) {
            let base = std::fs::canonicalize(&graph.dir).unwrap_or_default();
            let dir = self.dir_of(graph, !origin.reads_only());
            let ids: Vec<String> = graph
                .nodes
                .iter()
                .filter(|n| matches!(n.kind, NodeKind::Note { .. }))
                .map(|n| n.id.clone())
                .collect();
            match dir {
                Ok(None) => {}
                Err(e) => {
                    for id in &ids {
                        let key = (graph.id.clone(), id.clone());
                        let text = note_text(graph, id).unwrap_or_default();
                        let db = db_text(current, before, id, &text);
                        let edited = self.edited(
                            inner,
                            origin,
                            bases,
                            &key,
                            &text,
                            before,
                            links.get(id),
                            &db,
                        );
                        if origin == Origin::Core && edited {
                            failure.get_or_insert(format!("a nota não foi gravada: {e}"));
                        }
                        // Conflito pendente: a edição do dono vai para a
                        // versão dele; o banco fica no combinado.
                        if let Some(mut link) =
                            links.get(id).filter(|l| l.conflict.is_some()).cloned()
                        {
                            let p = link.conflict.as_mut().expect("filtrado");
                            if origin == Origin::Owner && edited && p.mine != text {
                                p.mine = text.clone();
                                self.conflict_event(&mut plan, graph, id, &link);
                                plan.links.push(link);
                            }
                            set_text(graph, id, &db);
                        } else if !edited {
                            set_text(graph, id, &db);
                        }
                        errors.push((key, Some(e.clone())));
                    }
                }
                Ok(Some(dir)) => {
                    watch_dir = Some(dir.clone());
                    let dir_s = dir.to_string_lossy().into_owned();
                    let mut taken: HashSet<String> = links
                        .values()
                        .filter(|l| l.dir == dir_s)
                        .map(|l| name_key(&l.file))
                        .collect();
                    for id in ids {
                        let r = self.decide(
                            inner, before, current, graph, origin, bases, &links, &dir, &dir_s,
                            &base, &mut taken, &id, &mut plan,
                        );
                        let key = (graph.id.clone(), id.clone());
                        match r {
                            Decision::Ok { missing: m } => {
                                errors.push((key.clone(), None));
                                missing.push((key, m));
                            }
                            Decision::Error(e) => errors.push((key, Some(e))),
                            Decision::Fail(e) => {
                                failure.get_or_insert(e);
                            }
                        }
                    }
                }
            }
        }
        if let Some(e) = failure {
            // Fase 1 falhou: as temps saem com o `plan`; o disco fica igual.
            // A recusa vai a quem escreveu (o agente): a frase, não o JSON.
            *graph = input;
            return Err(plain(&e));
        }
        // Fase 2: todas as notas prepararam. Nota a nota, troca a temp e
        // faz o `mv`. A que falha aqui (o arquivo mudou no meio) vira erro
        // só dela, como na fase 1 do dono: o vínculo dela fica o do banco
        // (ou, com só o `mv` falhando, no nome antigo) e o texto, o `keep`.
        // As que trocaram gravam o vínculo normalmente.
        #[cfg(test)]
        if let Some(hook) = self.before_commit.lock().take() {
            hook();
        }
        for f in commit_disk(std::mem::take(&mut plan.disk)) {
            let key = (graph.id.clone(), f.node.clone());
            match (f.keep, f.from) {
                (Some(keep), _) => {
                    plan.links.retain(|l| l.node_id != f.node);
                    plan.front_base.retain(|(k, _)| k != &key);
                    plan.front_base_old.retain(|(k, _)| k != &key);
                    set_text(graph, &f.node, &keep);
                }
                (None, Some(from)) => {
                    if let Some(l) = plan.links.iter_mut().find(|l| l.node_id == f.node) {
                        l.file = from;
                    }
                }
                (None, None) => {}
            }
            match errors.iter_mut().find(|(k, _)| k == &key) {
                Some(e) => e.1 = Some(f.error),
                None => errors.push((key, Some(f.error))),
            }
        }
        let must_save = matches!(origin, Origin::Owner | Origin::Core) || *graph != input;
        if must_save {
            persist(graph)?;
        }
        for link in &plan.links {
            self.save_link(&graph.id, link)?;
        }
        for id in &gone {
            self.store
                .delete_orbit_note_file(&graph.id, id)
                .map_err(|e| e.to_string())?;
            let key = (graph.id.clone(), id.clone());
            inner.missing.remove(&key);
            inner.errors.remove(&key);
            inner.front_base.remove(&key);
        }
        for (key, h) in plan.front_base {
            inner.front_base.insert(key, h);
        }
        for (key, h) in plan.front_base_old {
            inner.front_base.entry(key).or_insert(h);
        }
        for (key, h) in plan.sensitive_tried {
            inner.sensitive_tried.insert(key, h);
        }
        for (key, m) in missing {
            if m {
                if inner.missing.insert(key.clone()) {
                    if let Some(ev) = plan.events.iter().find(
                        |e| matches!(e, NoteEvent::Missing { node_id, .. } if *node_id == key.1),
                    ) {
                        (self.emit)(ev.clone());
                    }
                }
            } else if inner.missing.remove(&key) {
                // O `.md` voltou: sem outro evento (voltou igual), a tela
                // sairia do "sem arquivo" só ao reler; o changed a tira já.
                let told = plan.events.iter().any(|e| match e {
                    NoteEvent::Changed { node_id, .. } | NoteEvent::Conflict { node_id, .. } => {
                        *node_id == key.1
                    }
                    _ => false,
                });
                let file = plan
                    .links
                    .iter()
                    .find(|l| l.node_id == key.1)
                    .or_else(|| links.get(&key.1))
                    .map(|l| l.file.clone());
                if let (false, Some(dir), Some(file)) = (told, watch_dir.as_ref(), file) {
                    (self.emit)(self.changed_event(graph, &key.1, dir, &file));
                }
            }
        }
        for (key, e) in errors {
            match e {
                Some(e) => {
                    let e = to_ui(e);
                    if inner.errors.get(&key) != Some(&e) {
                        (self.emit)(NoteEvent::Error {
                            graph_id: key.0.clone(),
                            node_id: key.1.clone(),
                            message: e.clone(),
                        });
                        inner.errors.insert(key, e);
                    }
                }
                None => {
                    inner.errors.remove(&key);
                }
            }
        }
        for ev in plan.events {
            if !matches!(ev, NoteEvent::Missing { .. }) {
                (self.emit)(ev);
            }
        }
        if let Some(dir) = watch_dir {
            self.watch(&dir);
        }
        Ok(())
    }

    /// O dono ou o core mexeu no texto desta nota? Dono: o texto não é o da
    /// base que ele tinha (a mandada, a última entregue, ou a do vínculo).
    /// Core: o texto não é o de onde ele partiu. Leitura: nunca.
    #[allow(clippy::too_many_arguments)]
    fn edited(
        &self,
        inner: &Inner,
        origin: Origin,
        bases: &HashMap<String, String>,
        key: &Key,
        text: &str,
        before: Option<&Graph>,
        link: Option<&Link>,
        db: &str,
    ) -> bool {
        match origin {
            // Texto igual ao do banco agora não é edição, qualquer que seja
            // a base.
            Origin::Owner => {
                text != db && hash(text) != self.owner_base(inner, bases, key, link, db)
            }
            Origin::Core => before.and_then(|b| note_text(b, &key.1)).as_deref() != Some(text),
            Origin::Open | Origin::Refresh | Origin::Watch => false,
        }
    }

    fn owner_base(
        &self,
        inner: &Inner,
        bases: &HashMap<String, String>,
        key: &Key,
        link: Option<&Link>,
        db: &str,
    ) -> String {
        bases
            .get(&key.1)
            .or_else(|| inner.front_base.get(key))
            .cloned()
            .or_else(|| link.map(|l| l.cache_hash.clone()))
            .unwrap_or_else(|| hash(db))
    }

    /// Uma nota. Escreve no disco o que precisa; o resto vai para `plan`.
    #[allow(clippy::too_many_arguments)]
    fn decide(
        &self,
        inner: &Inner,
        before: Option<&Graph>,
        current: Option<&Graph>,
        graph: &mut Graph,
        origin: Origin,
        bases: &HashMap<String, String>,
        links: &HashMap<String, Link>,
        dir: &Path,
        dir_s: &str,
        base: &Path,
        taken: &mut HashSet<String>,
        id: &str,
        plan: &mut Plan,
    ) -> Decision {
        let key = (graph.id.clone(), id.to_string());
        let node = graph
            .nodes
            .iter()
            .find(|n| n.id == id)
            .expect("nota do grafo");
        let title = node.title.clone();
        let locked = matches!(node.kind, NodeKind::Note { locked: true, .. });
        let text = note_text(graph, id).unwrap_or_default();
        let db = db_text(current, before, id, &text);
        let db_title = current
            .and_then(|c| c.nodes.iter().find(|n| n.id == id))
            .map(|n| n.title.clone());
        let edited = self.edited(
            inner,
            origin,
            bases,
            &key,
            &text,
            before,
            links.get(id),
            &db,
        );
        let core_edit = origin == Origin::Core && edited;
        let fail_or = |e: String| {
            if core_edit {
                Decision::Fail(e)
            } else {
                Decision::Error(e)
            }
        };
        let Some(link) = links.get(id).filter(|l| l.dir == dir_s) else {
            if origin.reads_only() {
                return Decision::Ok { missing: false };
            }
            // Nota sem arquivo nesta pasta: nova, de antes do B5, a pasta
            // mudou, ou o nó voltou (⌘Z) e o `.md` que ele deixou está lá
            // com o mesmo texto: esse é reaproveitado.
            let old = links.get(id);
            if old.is_some_and(|o| o.hash != o.cache_hash) {
                // O banco só tem a versão redigida: nunca vai para um arquivo.
                return fail_or(ui_err(
                    "sensitive_old_file",
                    "a nota tem dado sensível no arquivo antigo: o TYBA não grava a versão \
                     redigida na pasta nova; copie o arquivo no editor"
                        .into(),
                    &[],
                ));
            }
            // Conflito pendente na pasta antiga: o texto do dono não se perde,
            // é o que vai para a pasta nova.
            let text = match old.and_then(|o| o.conflict.as_ref()) {
                Some(p) => p.mine.clone(),
                None if edited => text,
                None => db,
            };
            let claimed = self.claimed(dir_s);
            let reuse = names(&title)
                .take_while(|n| exists(&dir.join(n)))
                .filter(|n| !taken.contains(&name_key(n)) && !claimed.contains(&name_key(n)))
                .find_map(|n| match read_note(dir, &n, base) {
                    // O próprio arquivo, inclusive o sensível (o banco tem a
                    // versão redigida dele).
                    Ok(Some((d, _))) if d == text || cache_of(&d) == text => Some((n, d)),
                    _ => None,
                });
            let (file, raw) = match reuse {
                Some(found) => found,
                None => {
                    if text.contains(crate::session::redact::REDACTION_MARK) {
                        // Nunca um `.md` novo a partir de texto redigido.
                        return fail_or(ui_err(
                            "redacted_new_file",
                            "a nota tem texto redigido: o TYBA não cria arquivo com ele; \
                             recrie a nota no editor"
                                .into(),
                            &[],
                        ));
                    }
                    let file = free_name(dir, &title, taken);
                    match prepare_note(dir, &file, &text, Expect::Absent, base) {
                        Ok(w) => plan.disk.push(DiskOp::Write {
                            node: id.into(),
                            prepared: w,
                            base: base.to_path_buf(),
                            // Nota sem arquivo: o texto fica no banco e
                            // a próxima gravação tenta o `.md` de novo.
                            keep: text.clone(),
                        }),
                        Err(e) => return fail_or(e),
                    }
                    (file, text.clone())
                }
            };
            taken.insert(name_key(&file));
            let cache = cache_of(&raw);
            set_text(graph, id, &cache);
            if origin == Origin::Open {
                plan.front_base_old.push((key, hash(&cache)));
            } else {
                plan.front_base.push((key, hash(&cache)));
            }
            plan.links.push(Link {
                node_id: id.into(),
                dir: dir_s.into(),
                file,
                hash: hash(&raw),
                cache_hash: hash(&cache),
                conflict: None,
            });
            return Decision::Ok { missing: false };
        };
        let core_base = before.and_then(|b| note_text(b, id)).map(|t| hash(&t));
        let mut link = link.clone();
        let r = self.decide_linked(
            &mut link,
            core_base,
            graph,
            origin,
            bases,
            inner,
            &key,
            dir,
            base,
            taken,
            &title,
            &text,
            &db,
            db_title.as_deref(),
            locked,
            edited,
            plan,
        );
        if Some(&link) != links.get(id) {
            plan.links.push(link);
        }
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn decide_linked(
        &self,
        link: &mut Link,
        core_base: Option<String>,
        graph: &mut Graph,
        origin: Origin,
        bases: &HashMap<String, String>,
        inner: &Inner,
        key: &Key,
        dir: &Path,
        base: &Path,
        taken: &mut HashSet<String>,
        title: &str,
        text: &str,
        db: &str,
        db_title: Option<&str>,
        locked: bool,
        edited: bool,
        plan: &mut Plan,
    ) -> Decision {
        let id = key.1.as_str();
        let core_edit = origin == Origin::Core && edited;
        let fail_or = |e: String| {
            if core_edit {
                Decision::Fail(e)
            } else {
                Decision::Error(e)
            }
        };
        // Conflito pendente: o banco fica no último texto combinado; o que o
        // dono de fato editar vai para a versão dele (mesmo com o arquivo
        // ilegível agora), e o agente espera.
        let mut mine_changed = false;
        if let Some(p) = link.conflict.as_mut() {
            if core_edit {
                return Decision::Fail(format!(
                    "a nota \"{title}\" espera o dono escolher entre a versão do disco e a \
                     dele; não escrevi"
                ));
            }
            if origin == Origin::Owner && edited && p.mine != text {
                p.mine = text.to_string();
                mine_changed = true;
            }
            set_text(graph, id, db);
        }
        let read = read_note(dir, &link.file, base);
        // Renomear o nó (no TYBA) renomeia o arquivo, na mesma pasta e sem
        // sobrescrever. Nome escolhido fora (um `mv`) fica como está. O
        // `mv` é da fase 2 (depois da gravação, que vai ao nome de agora,
        // `on_disk`): com outra nota falhando, nada muda no disco.
        let on_disk = link.file.clone();
        if matches!(origin, Origin::Owner | Origin::Core)
            && db_title.is_some_and(|t| t != title)
            && !fits(&link.file, title)
            && matches!(read, Ok(Some(_)))
            && link.conflict.is_none()
        {
            taken.remove(&name_key(&link.file));
            let new = free_name(dir, title, taken);
            plan.disk.push(DiskOp::Rename {
                node: id.into(),
                dir: dir.to_path_buf(),
                from: link.file.clone(),
                to: new.clone(),
            });
            link.file = new;
            taken.insert(name_key(&link.file));
        }
        let (disk, file_id) = match read {
            Err(e) => {
                // O texto do dono fica no banco (ou na versão dele, com
                // conflito); quando o arquivo voltar, o que divergir vira
                // conflito. Quem não editou fica com o banco.
                if !edited {
                    set_text(graph, id, db);
                }
                if mine_changed {
                    self.conflict_event(plan, graph, id, link);
                }
                return fail_or(e);
            }
            Ok(None) => {
                set_text(graph, id, db);
                if origin == Origin::Watch {
                    if let Some(moved) = self.moved_to(dir, link, base, &plan.links) {
                        link.file = moved.clone();
                        if let Some(n) = graph.nodes.iter_mut().find(|n| n.id == id) {
                            n.title = title_from_file(&moved);
                        }
                        plan.events
                            .push(self.changed_event(graph, id, dir, &link.file));
                        return Decision::Ok { missing: false };
                    }
                }
                if core_edit {
                    return Decision::Fail(format!(
                        "a nota \"{title}\" não está mais no disco: espere o dono gravar de novo"
                    ));
                }
                plan.events.push(NoteEvent::Missing {
                    graph_id: graph.id.clone(),
                    node_id: id.into(),
                    path: self.shown(graph, dir, &link.file),
                    mine: link.conflict.as_ref().map(|p| p.mine.clone()),
                });
                return Decision::Ok { missing: true };
            }
            Ok(Some(read)) => read,
        };
        let disk_hash = hash(&disk);
        let disk_same = disk_hash == link.hash;
        // Sensível: com o arquivo igual ao combinado, vale o que foi gravado
        // (não depende dos literais da redação deste processo).
        let sensitive = if disk_same {
            link.hash != link.cache_hash
        } else {
            cache_of(&disk) != disk
        };
        let shown = if sensitive {
            cache_of(&disk)
        } else {
            disk.clone()
        };
        let db_agreed = hash(db) == link.cache_hash;

        if let Some(p) = link.conflict.as_mut() {
            // O dono chegou ao texto do disco digitando (não um texto que a
            // tela recebeu do core, com a base dele): acabou o conflito.
            if origin == Origin::Owner && edited && !sensitive && text == disk {
                link.conflict = None;
                link.hash = disk_hash.clone();
                link.cache_hash = disk_hash.clone();
                set_text(graph, id, &disk);
                plan.front_base.push((key.clone(), disk_hash));
                return Decision::Ok { missing: false };
            }
            let disk_changed = !disk_same && p.disk != shown;
            if disk_changed {
                p.disk = shown;
            }
            if (disk_changed || mine_changed) && origin != Origin::Refresh {
                self.conflict_event(plan, graph, id, link);
            }
            return Decision::Ok { missing: false };
        }

        if !sensitive && text == disk {
            set_text(graph, id, &disk);
            link.hash = disk_hash.clone();
            link.cache_hash = disk_hash.clone();
            match origin {
                Origin::Owner => plan.front_base.push((key.clone(), disk_hash)),
                Origin::Open | Origin::Refresh => {
                    plan.front_base_old.push((key.clone(), disk_hash))
                }
                _ => {}
            }
            return Decision::Ok { missing: false };
        }

        if !edited {
            if disk_same && db_agreed {
                set_text(graph, id, db);
                return Decision::Ok { missing: false };
            }
            // O disco mudou: entra, se o banco estava combinado com o
            // arquivo e a nota não tem cadeado; senão é conflito (banco ×
            // disco). Banco editado sem chegar ao disco (erro) também.
            if !disk_same && db_agreed && !locked {
                let cache = cache_of(&disk);
                set_text(graph, id, &cache);
                // A lista e o abrir nem sempre chegam ao editor (o menu de
                // grafos chama a lista): a base só entra se não houver uma,
                // como no watcher. Sem nenhuma, vale o texto entregue.
                let delivered = match origin {
                    Origin::Open | Origin::Refresh => hash(&cache),
                    _ => link.cache_hash.clone(),
                };
                plan.front_base_old.push((key.clone(), delivered));
                link.hash = disk_hash;
                link.cache_hash = hash(&cache);
                if origin == Origin::Watch {
                    plan.events
                        .push(self.changed_event(graph, id, dir, &link.file));
                }
                return Decision::Ok { missing: false };
            }
            self.open_conflict(plan, graph, id, link, shown, db.to_string(), db);
            return Decision::Ok { missing: false };
        }

        // Editou.
        if sensitive {
            set_text(graph, id, db);
            if origin == Origin::Owner {
                let tried = hash(text);
                if inner.sensitive_tried.get(key) != Some(&tried) {
                    plan.events.push(NoteEvent::Sensitive {
                        graph_id: graph.id.clone(),
                        node_id: id.into(),
                        path: self.shown(graph, dir, &link.file),
                    });
                    plan.sensitive_tried.push((key.clone(), tried));
                }
                return Decision::Ok { missing: false };
            }
            return Decision::Fail(format!(
                "a nota \"{title}\" tem dado sensível no arquivo: o TYBA não grava nela; \
                 o dono edita no editor"
            ));
        }
        // Grava se a base de quem editou é o que o arquivo tem agora. Core:
        // a base é o texto de onde ele partiu (o `before`), não o banco de
        // agora — senão grava por cima do que o dono salvou ou do que o
        // watcher adotou no meio.
        let base_is_disk = disk_same
            && match origin {
                Origin::Owner => {
                    self.owner_base(inner, bases, key, Some(link), db) == link.cache_hash
                }
                _ => db_agreed && core_base.as_deref() == Some(link.cache_hash.as_str()),
            };
        if base_is_disk {
            match prepare_note(dir, &on_disk, text, Expect::Same(file_id), base) {
                Ok(w) => plan.disk.push(DiskOp::Write {
                    node: id.into(),
                    prepared: w,
                    base: base.to_path_buf(),
                    keep: if origin == Origin::Core { db } else { text }.to_string(),
                }),
                // Dono: o texto dele fica no banco; o arquivo volta → conflito.
                Err(e) => return fail_or(e),
            }
            let cache = cache_of(text);
            set_text(graph, id, &cache);
            link.hash = hash(text);
            link.cache_hash = hash(&cache);
            if origin == Origin::Owner {
                plan.front_base.push((key.clone(), link.cache_hash.clone()));
            }
            return Decision::Ok { missing: false };
        }
        if origin == Origin::Owner {
            self.open_conflict(plan, graph, id, link, shown, text.to_string(), db);
            return Decision::Ok { missing: false };
        }
        Decision::Fail(format!(
            "a nota \"{title}\" mudou no disco: leia de novo antes de escrever"
        ))
    }

    /// Abre conflito: o banco fica em `db`, as duas versões no vínculo.
    #[allow(clippy::too_many_arguments)]
    fn open_conflict(
        &self,
        plan: &mut Plan,
        graph: &mut Graph,
        id: &str,
        link: &mut Link,
        disk: String,
        mine: String,
        db: &str,
    ) {
        set_text(graph, id, db);
        link.conflict = Some(Pending { disk, mine });
        self.conflict_event(plan, graph, id, link);
    }

    fn conflict_event(&self, plan: &mut Plan, graph: &Graph, id: &str, link: &Link) {
        if let Some(p) = &link.conflict {
            plan.events.push(NoteEvent::Conflict {
                graph_id: graph.id.clone(),
                node_id: id.into(),
                disk: p.disk.clone(),
                mine: p.mine.clone(),
            });
        }
    }

    /// Os arquivos com vínculo de qualquer grafo nesta pasta ([`name_key`]).
    fn claimed(&self, dir_s: &str) -> HashSet<String> {
        let mut out = HashSet::new();
        for g in self.store.list_orbit_graphs().unwrap_or_default() {
            for l in self.store.orbit_note_files(&g.id).unwrap_or_default() {
                if l.dir == dir_s {
                    out.insert(name_key(&l.file));
                }
            }
        }
        out
    }

    // ------------------------------------------------------------ consultas

    pub fn states(&self, graph: &Stored<Graph>) -> Result<Vec<NoteState>, String> {
        let g = &graph.value;
        let inner = self.inner.lock();
        let links = self.links(&g.id)?;
        let dir = if g.dir.is_empty() || !graph.consented {
            None
        } else {
            self.dir_of(g, false).ok().flatten()
        };
        let dir_s = dir.as_ref().map(|d| d.to_string_lossy().into_owned());
        Ok(g.nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Note { .. }))
            .map(|n| {
                let key = (g.id.clone(), n.id.clone());
                let link = links.get(&n.id).filter(|l| Some(&l.dir) == dir_s.as_ref());
                let status = match (inner.errors.get(&key), link, &dir) {
                    (Some(e), _, _) => NoteStatus::Error { message: e.clone() },
                    (None, Some(l), Some(d)) => {
                        let path = self.shown(g, d, &l.file);
                        // Sem arquivo vem antes do conflito: não há disco
                        // para recarregar, e a versão do dono vai junto.
                        if inner.missing.contains(&key) || !exists(&d.join(&l.file)) {
                            NoteStatus::Missing {
                                path,
                                mine: l.conflict.as_ref().map(|p| p.mine.clone()),
                            }
                        } else if let Some(p) = &l.conflict {
                            NoteStatus::Conflict {
                                path,
                                disk: p.disk.clone(),
                                mine: p.mine.clone(),
                            }
                        } else if l.hash != l.cache_hash {
                            NoteStatus::Sensitive { path }
                        } else {
                            NoteStatus::Disk { path }
                        }
                    }
                    _ if g.dir.is_empty() => NoteStatus::Local,
                    _ if !graph.consented => NoteStatus::Unconsented,
                    _ => NoteStatus::Unlinked,
                };
                NoteState {
                    node_id: n.id.clone(),
                    hash: hash(&note_text(g, &n.id).unwrap_or_default()),
                    status,
                }
            })
            .collect())
    }

    /// Os `.md` da pasta das notas que nenhum nó Nota do grafo tem (criados
    /// fora do TYBA, ou de nó apagado): caminhos relativos à pasta do grafo,
    /// em ordem. O grupo Notas do compositor os mostra "sem nó no canvas".
    /// Link simbólico não entra (a nota não segue link).
    pub fn orphans(&self, graph: &Stored<Graph>) -> Vec<String> {
        let g = &graph.value;
        if g.dir.is_empty() || !graph.consented {
            return Vec::new();
        }
        let Some(dir) = self.dir_of(g, false).ok().flatten() else {
            return Vec::new();
        };
        let dir_s = dir.to_string_lossy();
        let linked: HashSet<String> = self
            .links(&g.id)
            .unwrap_or_default()
            .into_values()
            .filter(|l| l.dir == dir_s && g.nodes.iter().any(|n| n.id == l.node_id))
            .map(|l| l.file)
            .collect();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.ends_with(".md") && !linked.contains(name))
            .map(|name| self.shown(g, &dir, &name))
            .collect();
        out.sort();
        out
    }

    /// Caminho absoluto do `.md` da nota, se ela está no disco agora.
    pub fn path(&self, graph_id: &str, graph_dir: &str, node: &str) -> Option<PathBuf> {
        let dir = notes_dir_in(graph_dir, &self.rel(), false).ok().flatten()?;
        let dir_s = dir.to_string_lossy();
        let link = self
            .links(graph_id)
            .ok()?
            .remove(node)
            .filter(|l| l.dir == dir_s)?;
        let path = dir.join(&link.file);
        exists(&path).then_some(path)
    }

    /// O `.md` da nota para "Mostrar no Finder": só o arquivo de verdade
    /// dentro da pasta do grafo (link que sai dela é recusado, como na
    /// leitura). Sem arquivo agora, erro.
    pub fn reveal_path(
        &self,
        graph_id: &str,
        graph_dir: &str,
        node: &str,
    ) -> Result<PathBuf, String> {
        let path = self.path(graph_id, graph_dir, node).ok_or_else(|| {
            ui_err(
                "no_file_on_disk",
                "a nota não tem arquivo no disco".into(),
                &[],
            )
        })?;
        let real = std::fs::canonicalize(&path).map_err(|e| e.to_string())?;
        let base = std::fs::canonicalize(graph_dir).map_err(|e| e.to_string())?;
        if !real.starts_with(&base) || !real.is_file() {
            return Err(ui_err(
                "outside_graph",
                "o arquivo da nota está fora da pasta do grafo".into(),
                &[],
            ));
        }
        Ok(real)
    }

    /// A nota perdeu o arquivo (apagado ou movido fora): agente não lê nem
    /// escreve nela até "Gravar de novo".
    pub fn is_missing(&self, graph_id: &str, node: &str) -> bool {
        self.inner
            .lock()
            .missing
            .contains(&(graph_id.to_string(), node.to_string()))
    }

    // ------------------------------------------------------------ decisões

    fn stored(&self, graph_id: &str) -> Result<Stored<Graph>, String> {
        self.store
            .get_orbit_graph(graph_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| ui_err("graph_not_found", "grafo não encontrado".into(), &[]))
    }

    /// "Recarregar" (`keep_mine = false`): vale o disco. "Manter a minha":
    /// grava a versão do dono por cima — só se o disco ainda for o que o
    /// aviso mostrou; senão o aviso passa a mostrar a mais nova. Devolve o
    /// texto que a nota fica tendo (o do banco).
    pub fn resolve(&self, graph_id: &str, node: &str, keep_mine: bool) -> Result<String, String> {
        let mut inner = self.inner.lock();
        let stored = self.stored(graph_id)?;
        let mut graph = stored.value;
        let key = (graph_id.to_string(), node.to_string());
        let mut link = self
            .links(graph_id)?
            .remove(node)
            .ok_or_else(|| ui_err("no_file", "a nota não tem arquivo".into(), &[]))?;
        let pending = link.conflict.clone().ok_or_else(|| {
            ui_err(
                "no_conflict",
                "esta nota não tem conflito pendente".into(),
                &[],
            )
        })?;
        let base = std::fs::canonicalize(&graph.dir).unwrap_or_default();
        let dir = self
            .dir_of(&graph, false)?
            .ok_or_else(|| ui_err("folder_gone", "a pasta das notas sumiu".into(), &[]))?;
        let (disk, file_id) = read_note(&dir, &link.file, &base)?
            .ok_or_else(|| ui_err("file_gone", "o arquivo da nota sumiu".into(), &[]))?;
        let disk_cache = cache_of(&disk);
        if pending.disk != disk && pending.disk != disk_cache {
            link.conflict = Some(Pending {
                disk: disk_cache.clone(),
                mine: pending.mine.clone(),
            });
            self.save_link(graph_id, &link)?;
            (self.emit)(NoteEvent::Conflict {
                graph_id: graph_id.into(),
                node_id: node.into(),
                disk: disk_cache,
                mine: pending.mine,
            });
            return Err(ui_err(
                "changed_again",
                "o arquivo mudou de novo: confira a diferença antes de escolher".into(),
                &[],
            ));
        }
        // Nunca grava texto redigido: arquivo com dado sensível (agora ou
        // quando o banco combinou com ele) só muda no editor.
        if keep_mine && (disk_cache != disk || link.hash != link.cache_hash) {
            return Err(ui_err(
                "sensitive_keep",
                "a nota tem dado sensível no arquivo: o TYBA não grava por cima; edite no editor"
                    .into(),
                &[],
            ));
        }
        let raw = if keep_mine {
            pending.mine.clone()
        } else {
            disk.clone()
        };
        let text = if keep_mine {
            write_note(
                &dir,
                &link.file,
                &pending.mine,
                Expect::Same(file_id),
                &base,
            )?;
            cache_of(&pending.mine)
        } else {
            disk_cache
        };
        set_text(&mut graph, node, &text);
        self.save_graph(&graph, stored.consented)?;
        link.hash = hash(&raw);
        link.cache_hash = hash(&text);
        link.conflict = None;
        self.save_link(graph_id, &link)?;
        inner.front_base.insert(key, link.hash.clone());
        drop(inner);
        (self.on_saved)(&graph);
        Ok(text)
    }

    /// "Gravar de novo": recria o `.md` da nota sem arquivo com o último
    /// texto visto, num nome livre. Devolve o caminho (relativo).
    pub fn rewrite(&self, graph_id: &str, node: &str) -> Result<String, String> {
        let mut inner = self.inner.lock();
        let stored = self.stored(graph_id)?;
        if !stored.consented {
            return Err(ui_err(
                "confirm_import",
                "confirme o grafo importado antes".into(),
                &[],
            ));
        }
        let mut graph = stored.value;
        let title = graph
            .nodes
            .iter()
            .find(|n| n.id == node && matches!(n.kind, NodeKind::Note { .. }))
            .ok_or_else(|| ui_err("not_found", "nota não encontrada".into(), &[]))?
            .title
            .clone();
        let base = std::fs::canonicalize(&graph.dir).unwrap_or_default();
        let dir = self.dir_of(&graph, true)?.expect("create = true");
        let links = self.links(graph_id)?;
        // Conflito pendente com o arquivo sumido: vale a versão do dono (o
        // "Manter a minha" sem disco para comparar); sem conflito, o último
        // texto visto.
        let mine = links
            .get(node)
            .and_then(|l| l.conflict.as_ref())
            .map(|p| p.mine.clone());
        let text = mine
            .clone()
            .unwrap_or_else(|| note_text(&graph, node).unwrap_or_default());
        if links.get(node).is_some_and(|l| l.hash != l.cache_hash) {
            return Err(ui_err(
                "sensitive_rewrite",
                "a nota tinha dado sensível: o TYBA só tem a versão redigida e não a grava; \
                 recrie o arquivo no editor"
                    .into(),
                &[],
            ));
        }
        if text.contains(crate::session::redact::REDACTION_MARK) {
            return Err(ui_err(
                "redacted_rewrite",
                "a nota tem texto redigido: o TYBA não cria arquivo com ele; recrie no editor"
                    .into(),
                &[],
            ));
        }
        let dir_s = dir.to_string_lossy().into_owned();
        let taken: HashSet<String> = links
            .values()
            .filter(|l| l.dir == dir_s && l.node_id != node)
            .map(|l| name_key(&l.file))
            .collect();
        let file = free_name(&dir, &title, &taken);
        write_note(&dir, &file, &text, Expect::Absent, &base)?;
        let cache = cache_of(&text);
        if mine.is_some() {
            set_text(&mut graph, node, &cache);
            self.save_graph(&graph, stored.consented)?;
        }
        let link = Link {
            node_id: node.into(),
            dir: dir_s,
            file: file.clone(),
            hash: hash(&text),
            cache_hash: hash(&cache),
            conflict: None,
        };
        self.save_link(graph_id, &link)?;
        let key = (graph_id.to_string(), node.to_string());
        inner.missing.remove(&key);
        inner.errors.remove(&key);
        inner.front_base.insert(key, link.cache_hash);
        drop(inner);
        self.watch(&dir);
        if mine.is_some() {
            (self.on_saved)(&graph);
        }
        Ok(self.shown(&graph, &dir, &file))
    }

    /// "Remover nó": a nota (e as ligações dela) sai do grafo; o vínculo
    /// também. Devolve o grafo gravado, para o front adotar.
    pub fn remove(&self, graph_id: &str, node: &str) -> Result<Graph, String> {
        let mut inner = self.inner.lock();
        let stored = self.stored(graph_id)?;
        let mut graph = stored.value;
        if !graph
            .nodes
            .iter()
            .any(|n| n.id == node && matches!(n.kind, NodeKind::Note { .. }))
        {
            return Err(ui_err("not_found", "nota não encontrada".into(), &[]));
        }
        graph.nodes.retain(|n| n.id != node);
        graph.edges.retain(|e| e.from != node && e.to != node);
        self.save_graph(&graph, stored.consented)?;
        self.store
            .delete_orbit_note_file(graph_id, node)
            .map_err(|e| e.to_string())?;
        let key = (graph_id.to_string(), node.to_string());
        inner.missing.remove(&key);
        inner.errors.remove(&key);
        inner.front_base.remove(&key);
        drop(inner);
        (self.on_saved)(&graph);
        Ok(graph)
    }

    // ------------------------------------------------------------ watcher

    /// O watcher viu mudança em `dir`: relê as notas de todo grafo cuja pasta
    /// de notas é ela. Eco da própria gravação já está no banco e não muda
    /// nada. Banco e vínculo gravam sob o lock.
    pub fn rescan(&self, dir: &Path) {
        let mut saved: Vec<Graph> = Vec::new();
        {
            let mut inner = self.inner.lock();
            let graphs = match self.store.list_orbit_graphs() {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("[orbit] notas: listar grafos: {e}");
                    return;
                }
            };
            for g in graphs.iter().filter(|g| !g.dir.is_empty()) {
                if self.dir_of(g, false).ok().flatten().as_deref() != Some(dir) {
                    continue;
                }
                let Ok(Some(mut stored)) = self.store.get_orbit_graph(&g.id) else {
                    continue;
                };
                let before = stored.value.clone();
                let consented = stored.consented;
                let mut wrote = false;
                let r = self.sync(
                    &mut inner,
                    Some(&before),
                    &mut stored.value,
                    consented,
                    Origin::Watch,
                    &HashMap::new(),
                    &mut |graph| {
                        wrote = true;
                        self.save_graph(graph, consented)
                    },
                );
                match r {
                    Ok(()) if wrote => saved.push(stored.value),
                    Ok(()) => {}
                    Err(e) => eprintln!("[orbit] notas do grafo {}: {e}", g.id),
                }
            }
        }
        for g in &saved {
            (self.on_saved)(g);
        }
    }

    fn changed_event(&self, graph: &Graph, id: &str, dir: &Path, file: &str) -> NoteEvent {
        let node = graph.nodes.iter().find(|n| n.id == id);
        let markdown = note_text(graph, id).unwrap_or_default();
        NoteEvent::Changed {
            graph_id: graph.id.clone(),
            node_id: id.into(),
            title: node.map(|n| n.title.clone()).unwrap_or_default(),
            hash: hash(&markdown),
            markdown,
            path: self.shown(graph, dir, file),
        }
    }

    /// Um `mv` fora: o único `.md` da mesma pasta, sem vínculo de nenhum
    /// grafo, com o mesmo texto que o arquivo sumido tinha. Nota vazia (texto
    /// que qualquer arquivo novo tem) ou mais de um candidato: não segue.
    fn moved_to(&self, dir: &Path, link: &Link, base: &Path, decided: &[Link]) -> Option<String> {
        if link.hash == hash("") {
            return None;
        }
        // Outro nó com o mesmo texto também perdeu o arquivo: não dá para
        // saber de quem é o `.md` novo.
        let twin_lost = self
            .store
            .list_orbit_graphs()
            .unwrap_or_default()
            .iter()
            .flat_map(|g| self.store.orbit_note_files(&g.id).unwrap_or_default())
            .any(|l| {
                l.dir == link.dir
                    && l.node_id != link.node_id
                    && l.hash == link.hash
                    && !exists(&dir.join(&l.file))
            });
        if twin_lost {
            return None;
        }
        // Inclui os vínculos decididos nesta mesma passada (ainda não estão
        // no banco): dois nós nunca seguem o mesmo arquivo.
        let mut claimed = self.claimed(&link.dir);
        claimed.extend(
            decided
                .iter()
                .filter(|l| l.dir == link.dir && l.node_id != link.node_id)
                .map(|l| name_key(&l.file)),
        );
        let found: Vec<String> = std::fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.ends_with(".md") && !claimed.contains(&name_key(n)))
            // Nome escolhido fora (com espaço, maiúscula…) vale; só não
            // oculto, sem separador e sem caractere de controle.
            .filter(|n| {
                !n.starts_with('.')
                    && !n.contains(['/', '\\'])
                    && !n.chars().any(|c| c.is_control() || super::breaks_line(c))
            })
            .filter(|n| {
                matches!(read_note(dir, n, base), Ok(Some((text, _))) if hash(&text) == link.hash)
            })
            .collect();
        match &found[..] {
            [one] => Some(one.clone()),
            _ => None,
        }
    }

    /// Passa a vigiar `dir` (sem efeito se o watcher não subiu ou já vigia).
    fn watch(&self, dir: &Path) {
        let mut watcher = self.watcher.lock();
        let Some(w) = watcher.as_mut() else { return };
        if !self.watched.lock().insert(dir.to_path_buf()) {
            return;
        }
        use notify::Watcher;
        if let Err(e) = w.watch(dir, notify::RecursiveMode::NonRecursive) {
            self.watched.lock().remove(dir);
            eprintln!("[orbit] notas: não deu para vigiar {}: {e}", dir.display());
        }
    }

    /// Sobe o watcher das pastas de notas, no jeito do `config/watch.rs`:
    /// vigia a pasta (salvar por rename troca o inode) e junta a rajada de
    /// eventos num rescan por pasta, depois do silêncio.
    pub fn start_watcher(self: &Arc<Self>) {
        let (tx, rx) = mpsc::channel::<PathBuf>();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            for p in &event.paths {
                let is_md = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".md"));
                if let (true, Some(dir)) = (is_md, p.parent()) {
                    let _ = tx.send(dir.to_path_buf());
                }
            }
        });
        let watcher = match watcher {
            Ok(w) => w,
            Err(e) => {
                eprintln!("[orbit] notas: watcher indisponível: {e}");
                return;
            }
        };
        *self.watcher.lock() = Some(watcher);
        let me = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("orbit-notes-watch".into())
            .spawn(move || {
                use crate::config::watch::{Coalescer, QUIET};
                let mut c = Coalescer::new(QUIET);
                let mut dirty: HashSet<PathBuf> = HashSet::new();
                loop {
                    let got = match c.wait(Instant::now()) {
                        None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                        Some(d) => rx.recv_timeout(d),
                    };
                    match got {
                        Ok(dir) => {
                            dirty.insert(dir);
                            c.touch(Instant::now());
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    if c.fire(Instant::now()) {
                        let Some(me) = me.upgrade() else { break };
                        for dir in dirty.drain() {
                            // O evento traz o caminho como o SO deu; o
                            // vínculo guarda o canônico.
                            let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
                            me.rescan(&dir);
                        }
                    }
                }
            });
    }
}

/// O que [`NoteFiles::decide`] concluiu de uma nota.
enum Decision {
    /// `missing`: o arquivo sumiu.
    Ok { missing: bool },
    /// Fica o texto do banco; estado `error` com evento.
    Error(String),
    /// Escrita do core recusada: nada é gravado.
    Fail(String),
}

#[cfg(test)]
mod tests;
