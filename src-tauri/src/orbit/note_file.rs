//! Nota como `.md` no disco (B5).
//!
//! Cada nó Nota de um grafo com pasta (e consentido) é um arquivo em
//! `<Graph::dir>/<notes_dir>/<nome>.md`, com `notes_dir` do `config.toml`
//! (`[orbit] notes_dir`, padrão `.tyba/notas`). **O disco é a fonte da
//! verdade**: o `markdown` do nó no grafo (SQLite) é o cache do último texto
//! que o TYBA viu no arquivo, e é dele que agente, export, molde e run leem.
//!
//! - O vínculo nó → arquivo mora na tabela `orbit_note_file` ([`Link`]), com o
//!   hash do último conteúdo visto. Escrita do próprio TYBA atualiza o hash, e
//!   o watcher compara com ele: o eco da gravação nunca vira "mudou fora".
//! - Conflito: o dono grava sobre uma versão que não é mais a do disco. Nada
//!   vai para o disco; as duas versões ficam no core ([`Pending`]) até o dono
//!   escolher ([`NoteFiles::resolve`]). A versão que perde não é guardada.
//! - Arquivo apagado fora: o nó fica com o último texto, sem edição e sem
//!   agente ([`NoteFiles::is_missing`]); "Gravar de novo" ([`NoteFiles::rewrite`])
//!   ou "Remover nó" ([`NoteFiles::remove`]). Um `.md` novo na mesma pasta com o
//!   mesmo texto (um `mv`) passa a ser o arquivo do nó.
//! - Grafo sem pasta ou importado sem consentimento: a nota fica só no banco.
//!
//! Segurança: a pasta das notas não pode sair da do grafo (relativa, sem
//! `..`, nenhum componente symlink); o arquivo é lido e gravado por
//! [`crate::config::fsguard`] (symlink só para dentro, teto de tamanho,
//! gravação atômica que não substitui arquivo que mudou depois da leitura).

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
/// Tamanho máximo do nome derivado do título (sem `-N` e `.md`).
const MAX_SLUG_CHARS: usize = 60;

/// Vínculo nó → `.md`, uma linha de `orbit_note_file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub node_id: String,
    /// A pasta das notas (absoluta, canônica) quando o vínculo nasceu: trocar
    /// a pasta do grafo ou o `notes_dir` faz o vínculo não valer mais, e a
    /// nota grava de novo na pasta nova (sem sobrescrever).
    pub dir: String,
    pub file: String,
    /// sha256 do último conteúdo do arquivo que o TYBA viu ou gravou.
    pub hash: String,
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
    /// O dono editava uma versão que não é mais a do disco. Nada foi gravado.
    Conflict {
        graph_id: String,
        node_id: String,
        disk: String,
        mine: String,
    },
    /// O arquivo sumiu: o nó fica com o último texto, sem edição.
    Missing {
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
    /// Só no banco: grafo sem pasta ou ainda não consentido.
    Local,
    Disk {
        path: String,
    },
    Missing {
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
    /// Hash do texto da nota no grafo (o do disco, quando ela está lá): a
    /// base que o front manda ao gravar.
    pub hash: String,
    #[serde(flatten)]
    pub status: NoteStatus,
}

/// As duas versões de um conflito, até o dono escolher.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pending {
    disk: String,
    mine: String,
}

type Key = (String, String);

#[derive(Default)]
struct Inner {
    /// Hash do texto que o front tem de cada nota (o que ele recebeu). Sem
    /// entrada, vale o hash do vínculo.
    front_base: HashMap<Key, String>,
    conflicts: HashMap<Key, Pending>,
    missing: HashSet<Key>,
    errors: HashMap<Key, String>,
}

/// Quem grava: o dono (front, com a base dele), o core (agente, plano,
/// molde, import; base = o cache) ou a abertura do grafo (só lê e migra).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Owner,
    Core,
    Open,
    /// Como `Open`, sem criar pasta nem arquivo (a lista de grafos).
    Refresh,
}

type Emit = Box<dyn Fn(NoteEvent) + Send + Sync>;
type OnSaved = Box<dyn Fn(&Graph) + Send + Sync>;
type NotesDir = Box<dyn Fn() -> String + Send + Sync>;

pub struct NoteFiles {
    store: Arc<Store>,
    /// O `[orbit] notes_dir` vigente (lido a cada uso: o `config.toml` muda
    /// ao vivo). Inválido ou vazio: [`DEFAULT_ORBIT_NOTES_DIR`].
    notes_dir: NotesDir,
    emit: Emit,
    /// Grafo regravado pelo watcher: o run aberto fica sabendo. Chamado sem
    /// o lock daqui.
    on_saved: OnSaved,
    inner: Mutex<Inner>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    watched: Mutex<HashSet<PathBuf>>,
}

pub type SharedNoteFiles = Arc<NoteFiles>;

pub fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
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
/// (acento cai), sem `.md` do fim, até [`MAX_SLUG_CHARS`]. Vazio: `nota`. O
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
    } else {
        out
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

/// `<slug>.md`, `<slug>-2.md`… o primeiro que não existe no disco nem está
/// tomado por outro vínculo. Nunca sobrescreve.
fn free_name(dir: &Path, title: &str, taken: &HashSet<String>) -> String {
    let base = slug(title);
    (1..)
        .map(|n| {
            if n == 1 {
                format!("{base}.md")
            } else {
                format!("{base}-{n}.md")
            }
        })
        .find(|name| !taken.contains(name) && !exists(&dir.join(name)))
        .expect("sempre há um nome livre")
}

/// A pasta das notas dentro de `graph_dir`, conferida: cada componente é
/// pasta de verdade (symlink é recusado, nunca seguido), e a final é do
/// usuário e sem escrita de outros. Com `create`, cria o que falta.
/// `Ok(None)`: não existe e não era para criar.
pub fn notes_dir_in(graph_dir: &str, rel: &str, create: bool) -> Result<Option<PathBuf>, String> {
    if graph_dir.is_empty() || !Path::new(graph_dir).is_absolute() {
        return Err("o grafo não tem pasta".into());
    }
    let rel = if is_rel_dir(rel) {
        rel
    } else {
        DEFAULT_ORBIT_NOTES_DIR
    };
    let base = std::fs::canonicalize(graph_dir).map_err(|e| format!("pasta do grafo: {e}"))?;
    let mut cur = base.clone();
    for comp in Path::new(rel).components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(part) => cur.push(part),
            _ => return Err("a pasta das notas tem que ficar dentro da do grafo".into()),
        }
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!(
                    "{}: é um link simbólico; a nota não segue link",
                    cur.display()
                ))
            }
            Ok(m) if !m.is_dir() => return Err(format!("{}: não é uma pasta", cur.display())),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
                fsguard::create_dir_private(&cur)
                    .map_err(|e| format!("{}: não deu para criar: {e}", cur.display()))?;
            }
            Err(e) => return Err(format!("{}: {e}", cur.display())),
        }
    }
    let dir = fsguard::check_root(&cur)?;
    if !dir.starts_with(&base) {
        return Err("a pasta das notas saiu da pasta do grafo".into());
    }
    Ok(Some(dir))
}

/// Lê o `.md` (teto, symlink só para dentro). `\r\n` vira `\n`; outro
/// caractere de controle recusa (o grafo não grava texto com ele).
fn read_note(dir: &Path, file: &str) -> Result<Option<(String, fsguard::FileId)>, String> {
    let Some((text, id)) = fsguard::read_capped_with_id(dir, &dir.join(file), MAX_NOTE_BYTES)?
    else {
        return Ok(None);
    };
    let text = if text.contains('\r') {
        text.replace("\r\n", "\n")
    } else {
        text
    };
    if super::has_control_chars(&text) {
        return Err(format!("{file}: tem caractere de controle; não carreguei"));
    }
    Ok(Some((text, id)))
}

fn write_note(dir: &Path, file: &str, text: &str, expect: Expect) -> Result<(), String> {
    if text.len() as u64 > MAX_NOTE_BYTES {
        return Err(format!(
            "a nota passa de {} KiB; não gravei",
            MAX_NOTE_BYTES / 1024
        ));
    }
    fsguard::write_inside(dir, &dir.join(file), text, expect)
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
        })
    }

    fn rel(&self) -> String {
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

    // ------------------------------------------------------------ entradas

    /// O dono salvou o grafo (front). Ajusta o texto das notas ao disco antes
    /// de gravar no banco: grava o que ele editou sobre a versão atual, adota
    /// o disco no que ele não mexeu, e abre conflito no resto.
    ///
    /// `bases`: nó → hash do texto do disco sobre o qual o front editou (o
    /// `hash` que ele recebeu em [`NoteState`] ou [`NoteEvent::Changed`]).
    /// Nota sem base usa a última que o core entregou ou, sem ela, a do
    /// vínculo — aí, por segurança, texto adotado fora conta como não visto
    /// (conflito em vez de gravar por cima).
    pub fn owner_save(
        &self,
        before: Option<&Graph>,
        graph: &mut Graph,
        bases: &HashMap<String, String>,
    ) -> Result<(), String> {
        self.sync(before, graph, true, Origin::Owner, bases)
    }

    /// Escrita do próprio core (agente pela memória, plano, molde, import,
    /// "Manter"): base é o cache. Se o disco mudou e o core também mudou a
    /// mesma nota, erro — quem chama não grava.
    pub fn core_save(
        &self,
        before: Option<&Graph>,
        graph: &mut Graph,
        consented: bool,
    ) -> Result<(), String> {
        self.sync(before, graph, consented, Origin::Core, &HashMap::new())
    }

    /// Abrir o grafo: o texto que mudou no disco com o app fechado entra, e a
    /// nota ainda sem arquivo (de antes do B5) vai para o disco. Devolve se o
    /// grafo mudou (quem chama grava no banco).
    pub fn open(&self, stored: &mut Stored<Graph>) -> Result<bool, String> {
        self.read_in(stored, Origin::Open)
    }

    /// Como [`Self::open`], só lendo: a lista de grafos traz o texto novo
    /// do disco, mas não cria `.tyba/notas` em toda pasta de grafo.
    pub fn refresh(&self, stored: &mut Stored<Graph>) -> Result<bool, String> {
        self.read_in(stored, Origin::Refresh)
    }

    fn read_in(&self, stored: &mut Stored<Graph>, origin: Origin) -> Result<bool, String> {
        let before = stored.value.clone();
        self.sync(
            Some(&before),
            &mut stored.value,
            stored.consented,
            origin,
            &HashMap::new(),
        )?;
        Ok(stored.value != before)
    }

    fn sync(
        &self,
        before: Option<&Graph>,
        graph: &mut Graph,
        consented: bool,
        origin: Origin,
        bases: &HashMap<String, String>,
    ) -> Result<(), String> {
        let mut inner = self.inner.lock();
        let mut links = self.links(&graph.id)?;
        // Nota que saiu do grafo: o vínculo vai junto; o arquivo fica (é do
        // dono, e o B2 mostra `.md` sem nó).
        let notes: HashSet<String> = graph
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Note { .. }))
            .map(|n| n.id.clone())
            .collect();
        for gone in links
            .keys()
            .filter(|id| !notes.contains(*id))
            .cloned()
            .collect::<Vec<_>>()
        {
            links.remove(&gone);
            let key = (graph.id.clone(), gone.clone());
            inner.conflicts.remove(&key);
            inner.missing.remove(&key);
            inner.errors.remove(&key);
            inner.front_base.remove(&key);
            self.store
                .delete_orbit_note_file(&graph.id, &gone)
                .map_err(|e| e.to_string())?;
        }
        if graph.dir.is_empty() || !consented || notes.is_empty() {
            return Ok(());
        }
        let dir = match self.dir_of(graph, origin != Origin::Refresh) {
            Ok(Some(dir)) => dir,
            Ok(None) => return Ok(()),
            Err(e) => {
                for id in &notes {
                    inner
                        .errors
                        .insert((graph.id.clone(), id.clone()), e.clone());
                }
                return Ok(());
            }
        };
        let dir_s = dir.to_string_lossy().into_owned();
        let mut taken: HashSet<String> = links
            .values()
            .filter(|l| l.dir == dir_s)
            .map(|l| l.file.clone())
            .collect();
        let ids: Vec<String> = graph
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Note { .. }))
            .map(|n| n.id.clone())
            .collect();
        let mut failure: Option<String> = None;
        for id in ids {
            let key = (graph.id.clone(), id.clone());
            inner.errors.remove(&key);
            let node = graph
                .nodes
                .iter()
                .find(|n| n.id == id)
                .expect("nota do grafo");
            let title = node.title.clone();
            let text = note_text(graph, &id).unwrap_or_default();
            let cached = before.and_then(|b| note_text(b, &id));
            let link = links.get(&id).filter(|l| l.dir == dir_s).cloned();
            let Some(mut link) = link else {
                if origin == Origin::Refresh {
                    continue;
                }
                // Nota sem arquivo nesta pasta: nova, de antes do B5, ou a
                // pasta mudou. Nome livre, nunca por cima de outro.
                let file = free_name(&dir, &title, &taken);
                match write_note(&dir, &file, &text, Expect::Absent) {
                    Ok(()) => {
                        let link = Link {
                            node_id: id.clone(),
                            dir: dir_s.clone(),
                            file: file.clone(),
                            hash: hash(&text),
                        };
                        self.save_link(&graph.id, &link)?;
                        taken.insert(file);
                        inner.front_base.insert(key.clone(), link.hash.clone());
                        inner.missing.remove(&key);
                        links.insert(id.clone(), link);
                    }
                    Err(e) => {
                        inner.errors.insert(key, e);
                    }
                }
                continue;
            };
            let read = read_note(&dir, &link.file);
            // Renomear o nó renomeia o arquivo, na mesma pasta e sem
            // sobrescrever (link duro + apagar o velho: o novo nome só nasce
            // se estiver livre). Com o arquivo lido e são.
            if matches!(origin, Origin::Owner | Origin::Core)
                && !fits(&link.file, &title)
                && matches!(read, Ok(Some(_)))
                && !inner.conflicts.contains_key(&key)
            {
                taken.remove(&link.file);
                let new = free_name(&dir, &title, &taken);
                let moved = std::fs::hard_link(dir.join(&link.file), dir.join(&new))
                    .and_then(|()| std::fs::remove_file(dir.join(&link.file)));
                match moved {
                    Ok(()) => link.file = new,
                    Err(e) => eprintln!("[orbit] renomear o .md da nota {id}: {e}"),
                }
                taken.insert(link.file.clone());
                self.save_link(&graph.id, &link)?;
            }
            match read {
                Ok(None) => {
                    // Sumiu: fica o último texto visto, sem edição.
                    if let Some(cached) = &cached {
                        set_text(graph, &id, cached);
                    }
                    inner.conflicts.remove(&key);
                    if inner.missing.insert(key.clone()) {
                        (self.emit)(NoteEvent::Missing {
                            graph_id: graph.id.clone(),
                            node_id: id.clone(),
                            path: self.shown(graph, &dir, &link.file),
                        });
                    }
                }
                Err(e) => {
                    if let Some(cached) = &cached {
                        set_text(graph, &id, cached);
                    }
                    inner.errors.insert(key, e);
                }
                Ok(Some((disk, file_id))) => {
                    inner.missing.remove(&key);
                    let disk_hash = hash(&disk);
                    if inner.conflicts.contains_key(&key)
                        && origin == Origin::Core
                        && text != disk
                        && cached.as_deref() != Some(text.as_str())
                    {
                        failure.get_or_insert(format!(
                            "a nota \"{title}\" espera o dono escolher entre a versão do \
                             disco e a dele; não escrevi"
                        ));
                        continue;
                    }
                    if let Some(pending) = inner.conflicts.get_mut(&key) {
                        // Enquanto o dono não escolhe, nada vai para o disco.
                        if origin == Origin::Owner {
                            if text == disk {
                                inner.conflicts.remove(&key);
                                inner.front_base.insert(key.clone(), disk_hash.clone());
                            } else {
                                pending.mine = text.clone();
                                pending.disk = disk.clone();
                            }
                        }
                        set_text(graph, &id, &disk);
                    } else if text == disk {
                        if origin != Origin::Core {
                            inner.front_base.insert(key.clone(), disk_hash.clone());
                        }
                    } else if origin == Origin::Open {
                        set_text(graph, &id, &disk);
                        inner.front_base.insert(key.clone(), disk_hash.clone());
                    } else if origin == Origin::Refresh {
                        set_text(graph, &id, &disk);
                    } else {
                        let base = match origin {
                            Origin::Owner => bases
                                .get(&id)
                                .or_else(|| inner.front_base.get(&key))
                                .cloned()
                                .unwrap_or_else(|| link.hash.clone()),
                            _ => link.hash.clone(),
                        };
                        if hash(&text) == base {
                            // Não mexeu nesta nota: vale o disco.
                            set_text(graph, &id, &disk);
                        } else if base == disk_hash {
                            match write_note(&dir, &link.file, &text, Expect::Same(file_id)) {
                                Ok(()) => {
                                    link.hash = hash(&text);
                                    if origin == Origin::Owner {
                                        inner.front_base.insert(key.clone(), link.hash.clone());
                                    }
                                    self.save_link(&graph.id, &link)?;
                                    links.insert(id.clone(), link);
                                    continue;
                                }
                                Err(e) if origin == Origin::Core => {
                                    // Quem chama não grava: o vínculo fica
                                    // como estava, e o watcher ainda recarrega.
                                    failure.get_or_insert(e);
                                    continue;
                                }
                                Err(e) => {
                                    set_text(graph, &id, &disk);
                                    inner.errors.insert(key.clone(), e);
                                }
                            }
                        } else if origin == Origin::Owner {
                            inner.conflicts.insert(
                                key.clone(),
                                Pending {
                                    disk: disk.clone(),
                                    mine: text.clone(),
                                },
                            );
                            (self.emit)(NoteEvent::Conflict {
                                graph_id: graph.id.clone(),
                                node_id: id.clone(),
                                disk: disk.clone(),
                                mine: text.clone(),
                            });
                            set_text(graph, &id, &disk);
                        } else {
                            failure.get_or_insert(format!(
                                "a nota \"{title}\" mudou no disco: leia de novo antes de escrever"
                            ));
                            continue;
                        }
                    }
                    if link.hash != disk_hash {
                        // O front ainda tem o texto de antes (até receber o
                        // novo): a base dele continua a velha.
                        inner
                            .front_base
                            .entry(key.clone())
                            .or_insert_with(|| link.hash.clone());
                        link.hash = disk_hash;
                        self.save_link(&graph.id, &link)?;
                    }
                    links.insert(id.clone(), link);
                }
            }
        }
        drop(inner);
        self.watch(&dir);
        match failure {
            Some(e) => Err(e),
            None => Ok(()),
        }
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
                        if let Some(p) = inner.conflicts.get(&key) {
                            NoteStatus::Conflict {
                                path,
                                disk: p.disk.clone(),
                                mine: p.mine.clone(),
                            }
                        } else if inner.missing.contains(&key) || !exists(&d.join(&l.file)) {
                            NoteStatus::Missing { path }
                        } else {
                            NoteStatus::Disk { path }
                        }
                    }
                    _ => NoteStatus::Local,
                };
                NoteState {
                    node_id: n.id.clone(),
                    hash: hash(&note_text(g, &n.id).unwrap_or_default()),
                    status,
                }
            })
            .collect())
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

    /// A nota perdeu o arquivo (apagado ou movido fora): agente não lê nem
    /// escreve nela até "Gravar de novo".
    pub fn is_missing(&self, graph_id: &str, node: &str) -> bool {
        self.inner
            .lock()
            .missing
            .contains(&(graph_id.to_string(), node.to_string()))
    }

    // ------------------------------------------------------------ decisões

    /// "Recarregar" (`keep_mine = false`): vale o disco. "Manter a minha":
    /// grava a versão do dono por cima — só se o disco ainda for o que o
    /// aviso mostrou; senão o aviso passa a mostrar a mais nova. Devolve o
    /// texto que a nota fica tendo.
    pub fn resolve(&self, graph_id: &str, node: &str, keep_mine: bool) -> Result<String, String> {
        let stored = self
            .store
            .get_orbit_graph(graph_id)
            .map_err(|e| e.to_string())?
            .ok_or("grafo não encontrado")?;
        let mut graph = stored.value;
        let key = (graph_id.to_string(), node.to_string());
        let mut inner = self.inner.lock();
        let pending = inner
            .conflicts
            .get(&key)
            .cloned()
            .ok_or("esta nota não tem conflito pendente")?;
        let dir = self
            .dir_of(&graph, false)?
            .ok_or("a pasta das notas sumiu")?;
        let mut link = self
            .links(graph_id)?
            .remove(node)
            .ok_or("a nota não tem arquivo")?;
        let (disk, file_id) = read_note(&dir, &link.file)?.ok_or("o arquivo da nota sumiu")?;
        if disk != pending.disk {
            let mine = pending.mine.clone();
            inner.conflicts.insert(
                key,
                Pending {
                    disk: disk.clone(),
                    mine: mine.clone(),
                },
            );
            (self.emit)(NoteEvent::Conflict {
                graph_id: graph_id.into(),
                node_id: node.into(),
                disk,
                mine,
            });
            return Err("o arquivo mudou de novo: confira a diferença antes de escolher".into());
        }
        let text = if keep_mine {
            write_note(&dir, &link.file, &pending.mine, Expect::Same(file_id))?;
            pending.mine
        } else {
            disk
        };
        link.hash = hash(&text);
        self.save_link(graph_id, &link)?;
        inner.conflicts.remove(&key);
        inner.front_base.insert(key, link.hash.clone());
        drop(inner);
        set_text(&mut graph, node, &text);
        self.store
            .save_orbit_graph(&graph, stored.consented, None)
            .map_err(|e| e.to_string())?;
        (self.on_saved)(&graph);
        Ok(text)
    }

    /// "Gravar de novo": recria o `.md` da nota sem arquivo com o último
    /// texto visto, num nome livre. Devolve o caminho (relativo).
    pub fn rewrite(&self, graph_id: &str, node: &str) -> Result<String, String> {
        let stored = self
            .store
            .get_orbit_graph(graph_id)
            .map_err(|e| e.to_string())?
            .ok_or("grafo não encontrado")?;
        if !stored.consented {
            return Err("confirme o grafo importado antes".into());
        }
        let graph = stored.value;
        let n = graph
            .nodes
            .iter()
            .find(|n| n.id == node && matches!(n.kind, NodeKind::Note { .. }))
            .ok_or("nota não encontrada")?;
        let text = note_text(&graph, node).unwrap_or_default();
        let mut inner = self.inner.lock();
        let dir = self.dir_of(&graph, true)?.expect("create = true");
        let links = self.links(graph_id)?;
        let dir_s = dir.to_string_lossy().into_owned();
        let taken: HashSet<String> = links
            .values()
            .filter(|l| l.dir == dir_s && l.node_id != node)
            .map(|l| l.file.clone())
            .collect();
        let file = free_name(&dir, &n.title, &taken);
        write_note(&dir, &file, &text, Expect::Absent)?;
        let link = Link {
            node_id: node.into(),
            dir: dir_s,
            file: file.clone(),
            hash: hash(&text),
        };
        self.save_link(graph_id, &link)?;
        let key = (graph_id.to_string(), node.to_string());
        inner.missing.remove(&key);
        inner.errors.remove(&key);
        inner.front_base.insert(key, link.hash);
        drop(inner);
        self.watch(&dir);
        Ok(self.shown(&graph, &dir, &file))
    }

    /// "Remover nó": a nota (e as ligações dela) sai do grafo; o vínculo
    /// também. Devolve o grafo gravado, para o front adotar.
    pub fn remove(&self, graph_id: &str, node: &str) -> Result<Graph, String> {
        let stored = self
            .store
            .get_orbit_graph(graph_id)
            .map_err(|e| e.to_string())?
            .ok_or("grafo não encontrado")?;
        let mut graph = stored.value;
        if !graph
            .nodes
            .iter()
            .any(|n| n.id == node && matches!(n.kind, NodeKind::Note { .. }))
        {
            return Err("nota não encontrada".into());
        }
        graph.nodes.retain(|n| n.id != node);
        graph.edges.retain(|e| e.from != node && e.to != node);
        self.store
            .save_orbit_graph(&graph, stored.consented, None)
            .map_err(|e| e.to_string())?;
        self.store
            .delete_orbit_note_file(graph_id, node)
            .map_err(|e| e.to_string())?;
        let key = (graph_id.to_string(), node.to_string());
        let mut inner = self.inner.lock();
        inner.missing.remove(&key);
        inner.conflicts.remove(&key);
        inner.errors.remove(&key);
        inner.front_base.remove(&key);
        drop(inner);
        (self.on_saved)(&graph);
        Ok(graph)
    }

    // ------------------------------------------------------------ watcher

    /// O watcher viu mudança em `dir`: relê as notas de todo grafo cuja pasta
    /// de notas é ela. Eco da própria gravação tem o hash do vínculo e não
    /// muda nada.
    pub fn rescan(&self, dir: &Path) {
        let graphs = match self.store.list_orbit_graphs() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("[orbit] notas: listar grafos: {e}");
                return;
            }
        };
        let mut saved: Vec<Graph> = Vec::new();
        for g in graphs.iter().filter(|g| !g.dir.is_empty()) {
            if self.dir_of(g, false).ok().flatten().as_deref() != Some(dir) {
                continue;
            }
            match self.rescan_graph(&g.id, dir, &graphs) {
                Ok(Some(graph)) => saved.push(graph),
                Ok(None) => {}
                Err(e) => eprintln!("[orbit] notas do grafo {}: {e}", g.id),
            }
        }
        for g in &saved {
            (self.on_saved)(g);
        }
    }

    fn rescan_graph(
        &self,
        graph_id: &str,
        dir: &Path,
        all: &[Graph],
    ) -> Result<Option<Graph>, String> {
        let mut inner = self.inner.lock();
        let Some(stored) = self
            .store
            .get_orbit_graph(graph_id)
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        if !stored.consented {
            return Ok(None);
        }
        let mut graph = stored.value;
        let dir_s = dir.to_string_lossy().into_owned();
        let links = self.links(graph_id)?;
        let mut changed = false;
        for mut link in links.into_values().filter(|l| l.dir == dir_s) {
            let id = link.node_id.clone();
            let key = (graph_id.to_string(), id.clone());
            if !graph
                .nodes
                .iter()
                .any(|n| n.id == id && matches!(n.kind, NodeKind::Note { .. }))
            {
                continue;
            }
            match read_note(dir, &link.file) {
                Ok(Some((disk, _))) => {
                    inner.missing.remove(&key);
                    inner.errors.remove(&key);
                    let h = hash(&disk);
                    if h == link.hash {
                        continue;
                    }
                    inner
                        .front_base
                        .entry(key.clone())
                        .or_insert_with(|| link.hash.clone());
                    link.hash = h;
                    self.save_link(graph_id, &link)?;
                    set_text(&mut graph, &id, &disk);
                    changed = true;
                    if let Some(p) = inner.conflicts.get_mut(&key) {
                        // O aviso fica, contra a versão mais nova.
                        p.disk = disk.clone();
                        let mine = p.mine.clone();
                        (self.emit)(NoteEvent::Conflict {
                            graph_id: graph_id.into(),
                            node_id: id.clone(),
                            disk,
                            mine,
                        });
                    } else {
                        (self.emit)(self.changed_event(&graph, &id, dir, &link.file));
                    }
                }
                Ok(None) => {
                    if let Some(moved) = self.moved_to(dir, &link, all) {
                        link.file = moved.clone();
                        self.save_link(graph_id, &link)?;
                        if let Some(n) = graph.nodes.iter_mut().find(|n| n.id == id) {
                            n.title = moved.trim_end_matches(".md").to_string();
                        }
                        inner.missing.remove(&key);
                        changed = true;
                        (self.emit)(self.changed_event(&graph, &id, dir, &link.file));
                    } else if inner.missing.insert(key.clone()) {
                        inner.conflicts.remove(&key);
                        (self.emit)(NoteEvent::Missing {
                            graph_id: graph_id.into(),
                            node_id: id.clone(),
                            path: self.shown(&graph, dir, &link.file),
                        });
                    }
                }
                Err(e) => {
                    inner.errors.insert(key, e);
                }
            }
        }
        drop(inner);
        if !changed {
            return Ok(None);
        }
        self.store
            .save_orbit_graph(&graph, stored.consented, None)
            .map_err(|e| e.to_string())?;
        Ok(Some(graph))
    }

    fn changed_event(&self, graph: &Graph, id: &str, dir: &Path, file: &str) -> NoteEvent {
        let node = graph.nodes.iter().find(|n| n.id == id);
        NoteEvent::Changed {
            graph_id: graph.id.clone(),
            node_id: id.into(),
            title: node.map(|n| n.title.clone()).unwrap_or_default(),
            markdown: note_text(graph, id).unwrap_or_default(),
            path: self.shown(graph, dir, file),
            hash: hash(&note_text(graph, id).unwrap_or_default()),
        }
    }

    /// Um `mv` fora: um `.md` da mesma pasta, sem vínculo de nenhum grafo,
    /// com o mesmo texto que o arquivo sumido tinha.
    fn moved_to(&self, dir: &Path, link: &Link, all: &[Graph]) -> Option<String> {
        let mut claimed: HashSet<String> = HashSet::new();
        for g in all {
            for l in self.store.orbit_note_files(&g.id).ok()? {
                if l.dir == link.dir {
                    claimed.insert(l.file);
                }
            }
        }
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.ends_with(".md") && !claimed.contains(n))
            .collect();
        names.sort();
        names.into_iter().find(|n| {
            super::run::safe_component(n)
                && matches!(read_note(dir, n), Ok(Some((text, _))) if hash(&text) == link.hash)
        })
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
        let events = tx.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            for p in &event.paths {
                let is_md = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".md"));
                if let (true, Some(dir)) = (is_md, p.parent()) {
                    let _ = events.send(dir.to_path_buf());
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
        drop(tx);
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

#[cfg(test)]
mod tests;
