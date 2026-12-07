//! Notas no disco com fixtures sintéticas em pasta temporária. Nenhum teste
//! depende do watcher de verdade (tempo real): o `rescan` é chamado direto.

use super::*;
use crate::orbit::{Edge, EdgeKind, Node, Position, Size};
use std::collections::BTreeMap;

struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    store: Arc<Store>,
    files: Arc<NoteFiles>,
    events: Arc<Mutex<Vec<NoteEvent>>>,
    rel: Arc<Mutex<String>>,
}

fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap().join("repo");
    std::fs::create_dir(&root).unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let events = Arc::new(Mutex::new(Vec::new()));
    let rel = Arc::new(Mutex::new(DEFAULT_ORBIT_NOTES_DIR.to_string()));
    let sink = Arc::clone(&events);
    let r = Arc::clone(&rel);
    let files = NoteFiles::new(
        Arc::clone(&store),
        move || r.lock().clone(),
        move |e| sink.lock().push(e),
        |_| {},
    );
    Fx {
        _tmp: tmp,
        root,
        store,
        files,
        events,
        rel,
    }
}

fn note(id: &str, title: &str, text: &str) -> Node {
    Node {
        id: id.into(),
        title: title.into(),
        kind: NodeKind::Note {
            markdown: text.into(),
            locked: false,
        },
        position: Position { x: 0.0, y: 0.0 },
        size: Size { w: 320.0, h: 200.0 },
    }
}

impl Fx {
    fn graph(&self, nodes: Vec<Node>) -> Graph {
        Graph {
            id: "g".into(),
            name: "grafo".into(),
            dir: self.root.to_string_lossy().into_owned(),
            secrets: Default::default(),
            nodes,
            edges: Vec::new(),
            variables: BTreeMap::new(),
        }
    }

    fn notes(&self) -> PathBuf {
        self.root.join(".tyba/notas")
    }

    /// O que o `orbit_save_graph` faz: acerta com o disco e grava no banco.
    fn owner_save(&self, mut g: Graph, bases: &[(&str, &str)]) -> Graph {
        let before = self.store.get_orbit_graph(&g.id).unwrap().map(|s| s.value);
        let bases = bases
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.files
            .owner_save(before.as_ref(), &mut g, &bases)
            .unwrap();
        self.store.save_orbit_graph(&g, true, None).unwrap();
        g
    }

    fn saved_text(&self, node: &str) -> String {
        note_text(
            &self.store.get_orbit_graph("g").unwrap().unwrap().value,
            node,
        )
        .unwrap()
    }

    fn take_events(&self) -> Vec<NoteEvent> {
        std::mem::take(&mut *self.events.lock())
    }

    fn rescan(&self) {
        self.files
            .rescan(&std::fs::canonicalize(self.notes()).unwrap());
    }

    fn state(&self, node: &str) -> NoteStatus {
        let stored = self.store.get_orbit_graph("g").unwrap().unwrap();
        self.files
            .states(&stored)
            .unwrap()
            .into_iter()
            .find(|s| s.node_id == node)
            .unwrap()
            .status
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn slug_is_safe_and_readable() {
    assert_eq!(slug("Plano"), "plano");
    assert_eq!(slug("  Revisão do código! "), "revisao-do-codigo");
    assert_eq!(slug("plano.md"), "plano");
    assert_eq!(slug("../../etc/passwd"), "etc-passwd");
    assert_eq!(slug("???"), "nota");
    assert_eq!(slug(""), "nota");
    assert!(slug(&"x".repeat(500)).len() <= MAX_SLUG_CHARS);
    for t in ["a/b", "..", "C:\\x", "\u{202e}rtl", "nota\n"] {
        assert!(
            super::super::run::safe_component(&format!("{}.md", slug(t))),
            "{t}"
        );
    }
    assert!(fits("plano.md", "Plano"));
    assert!(fits("plano-3.md", "Plano"));
    assert!(!fits("plano-x.md", "Plano"));
    assert!(!fits("roteiro.md", "Plano"));
}

#[test]
fn owner_save_writes_the_md_and_keeps_the_cache() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "# plano\n")]), &[]);
    assert_eq!(read(&f.notes().join("plano.md")), "# plano\n");
    assert_eq!(f.saved_text("n"), "# plano\n");
    assert_eq!(
        f.state("n"),
        NoteStatus::Disk {
            path: ".tyba/notas/plano.md".into()
        }
    );
    // Editar de novo (sem base explícita): a base é a que o core guardou da
    // última gravação do dono.
    let mut g2 = g.clone();
    set_text(&mut g2, "n", "# plano\n- a\n");
    f.owner_save(g2.clone(), &[]);
    set_text(&mut g2, "n", "# plano\n- a\n- b\n");
    f.owner_save(g2, &[]);
    assert_eq!(read(&f.notes().join("plano.md")), "# plano\n- a\n- b\n");
    // Eco da própria gravação: o watcher não vê mudança.
    f.rescan();
    assert!(f.take_events().is_empty());
}

#[test]
fn graph_without_dir_or_consent_stays_in_the_db() {
    let f = fx();
    let mut g = f.graph(vec![note("n", "Plano", "x")]);
    g.dir = String::new();
    f.owner_save(g, &[]);
    assert_eq!(f.state("n"), NoteStatus::Local);
    assert!(!f.notes().exists());

    let mut g = f.graph(vec![note("n", "Plano", "x")]);
    f.files.core_save(None, &mut g, false).unwrap();
    assert!(!f.notes().exists(), "importado sem consentimento não grava");
    let mut stored = Stored {
        value: g,
        consented: false,
        imported_hash: None,
    };
    assert!(!f.files.open(&mut stored).unwrap());
    assert!(!f.notes().exists());
}

#[test]
fn choosing_the_folder_writes_without_overwriting() {
    let f = fx();
    std::fs::create_dir_all(f.notes()).unwrap();
    std::fs::write(f.notes().join("plano.md"), "do dono").unwrap();
    let mut g = f.graph(vec![note("n", "Plano", "nota velha")]);
    g.dir = String::new();
    f.owner_save(g.clone(), &[]);
    // N5: a pasta é escolhida; o `.md` que já existe não é tocado.
    g.dir = f.root.to_string_lossy().into_owned();
    f.owner_save(g, &[]);
    assert_eq!(read(&f.notes().join("plano.md")), "do dono");
    assert_eq!(read(&f.notes().join("plano-2.md")), "nota velha");
}

#[test]
fn open_migrates_and_brings_disk_changes() {
    let f = fx();
    f.store
        .save_orbit_graph(
            &f.graph(vec![note("n", "Plano", "antes do B5")]),
            true,
            None,
        )
        .unwrap();
    // A lista só lê: não cria pasta.
    let mut stored = f.store.get_orbit_graph("g").unwrap().unwrap();
    assert!(!f.files.refresh(&mut stored).unwrap());
    assert!(!f.notes().exists());
    // Abrir grava.
    let mut stored = f.store.get_orbit_graph("g").unwrap().unwrap();
    assert!(!f.files.open(&mut stored).unwrap());
    assert_eq!(read(&f.notes().join("plano.md")), "antes do B5");
    // Mudou com o app fechado (e com CRLF de editor): abrir traz.
    std::fs::write(f.notes().join("plano.md"), "novo\r\nfora\r\n").unwrap();
    let mut stored = f.store.get_orbit_graph("g").unwrap().unwrap();
    assert!(f.files.open(&mut stored).unwrap());
    assert_eq!(note_text(&stored.value, "n").unwrap(), "novo\nfora\n");
}

#[test]
fn outside_change_reloads_and_emits_once() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    std::fs::write(f.notes().join("plano.md"), "v2 de fora").unwrap();
    f.rescan();
    assert_eq!(f.saved_text("n"), "v2 de fora");
    let ev = f.take_events();
    assert_eq!(ev.len(), 1);
    match &ev[0] {
        NoteEvent::Changed {
            markdown,
            path,
            hash: h,
            ..
        } => {
            assert_eq!(markdown, "v2 de fora");
            assert_eq!(path, ".tyba/notas/plano.md");
            assert_eq!(h, &hash("v2 de fora"));
        }
        e => panic!("{e:?}"),
    }
    f.rescan();
    assert!(f.take_events().is_empty());
}

#[test]
fn stale_unedited_front_adopts_the_disk() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    std::fs::write(f.notes().join("plano.md"), "v2").unwrap();
    f.rescan();
    f.take_events();
    // O front ainda tem v1 e só moveu um nó: nada de conflito nem de gravar.
    let saved = f.owner_save(g, &[]);
    assert_eq!(note_text(&saved, "n").unwrap(), "v2");
    assert_eq!(read(&f.notes().join("plano.md")), "v2");
    assert!(f.take_events().is_empty());
}

#[test]
fn editing_a_stale_version_is_a_conflict_and_nothing_is_written() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    std::fs::write(f.notes().join("plano.md"), "do disco").unwrap();
    f.rescan();
    f.take_events();
    let mut mine = g.clone();
    set_text(&mut mine, "n", "a minha");
    let saved = f.owner_save(mine.clone(), &[("n", &hash("v1"))]);
    assert_eq!(read(&f.notes().join("plano.md")), "do disco");
    assert_eq!(
        note_text(&saved, "n").unwrap(),
        "do disco",
        "o banco segue o disco"
    );
    assert_eq!(
        f.take_events(),
        vec![NoteEvent::Conflict {
            graph_id: "g".into(),
            node_id: "n".into(),
            disk: "do disco".into(),
            mine: "a minha".into(),
        }]
    );
    // Segue digitando com o aviso aberto: nada grava, a "minha" acompanha.
    set_text(&mut mine, "n", "a minha, mais");
    f.owner_save(mine, &[("n", &hash("v1"))]);
    assert_eq!(read(&f.notes().join("plano.md")), "do disco");
    assert!(matches!(f.state("n"), NoteStatus::Conflict { mine, .. } if mine == "a minha, mais"));
    // O disco muda de novo: o aviso fica, contra a mais nova.
    std::fs::write(f.notes().join("plano.md"), "do disco 2").unwrap();
    f.rescan();
    assert!(matches!(
        &f.take_events()[..],
        [NoteEvent::Conflict { disk, .. }] if disk == "do disco 2"
    ));
    // Agente não escreve por cima enquanto o dono decide.
    let before = f.store.get_orbit_graph("g").unwrap().unwrap().value;
    let mut agent = before.clone();
    set_text(&mut agent, "n", "do agente");
    assert!(f.files.core_save(Some(&before), &mut agent, true).is_err());
    // Manter a minha.
    assert_eq!(f.files.resolve("g", "n", true).unwrap(), "a minha, mais");
    assert_eq!(read(&f.notes().join("plano.md")), "a minha, mais");
    assert_eq!(f.saved_text("n"), "a minha, mais");
    assert!(matches!(f.state("n"), NoteStatus::Disk { .. }));
    f.rescan();
    assert!(f.take_events().is_empty());
}

#[test]
fn reload_drops_mine_and_keep_mine_checks_the_disk_again() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    std::fs::write(f.notes().join("plano.md"), "fora").unwrap();
    let mut mine = g;
    set_text(&mut mine, "n", "minha");
    f.owner_save(mine, &[("n", &hash("v1"))]);
    // Mudou de novo entre o aviso e o clique: "manter" não grava às cegas.
    std::fs::write(f.notes().join("plano.md"), "fora 2").unwrap();
    assert!(f.files.resolve("g", "n", true).is_err());
    assert_eq!(read(&f.notes().join("plano.md")), "fora 2");
    // Recarregar: vale o disco, e a minha some (não é guardada).
    assert_eq!(f.files.resolve("g", "n", false).unwrap(), "fora 2");
    assert_eq!(f.saved_text("n"), "fora 2");
    assert!(matches!(f.state("n"), NoteStatus::Disk { .. }));
    assert!(
        f.files.resolve("g", "n", false).is_err(),
        "sem conflito pendente"
    );
}

#[test]
fn deleted_file_keeps_last_text_and_can_be_rewritten_or_removed() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "último")]), &[]);
    std::fs::remove_file(f.notes().join("plano.md")).unwrap();
    f.rescan();
    assert!(
        matches!(&f.take_events()[..], [NoteEvent::Missing { path, .. }] if path == ".tyba/notas/plano.md")
    );
    assert!(f.files.is_missing("g", "n"));
    assert_eq!(
        f.state("n"),
        NoteStatus::Missing {
            path: ".tyba/notas/plano.md".into()
        }
    );
    // O front não edita; se mandar outro texto, fica o último visto e nada
    // é recriado sozinho.
    let mut edited = g.clone();
    set_text(&mut edited, "n", "outro");
    let saved = f.owner_save(edited, &[]);
    assert_eq!(note_text(&saved, "n").unwrap(), "último");
    assert!(!f.notes().join("plano.md").exists());
    f.rescan();
    assert!(f.take_events().is_empty(), "um aviso só");
    // Gravar de novo.
    assert_eq!(f.files.rewrite("g", "n").unwrap(), ".tyba/notas/plano.md");
    assert_eq!(read(&f.notes().join("plano.md")), "último");
    assert!(!f.files.is_missing("g", "n"));
    // Remover nó: sai do grafo; o arquivo é do dono e fica.
    let after = f.files.remove("g", "n").unwrap();
    assert!(after.nodes.is_empty());
    assert!(f.store.orbit_note_files("g").unwrap().is_empty());
    assert!(f.notes().join("plano.md").exists());
}

#[test]
fn moved_file_with_same_text_is_followed() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "mesmo texto")]), &[]);
    std::fs::rename(f.notes().join("plano.md"), f.notes().join("roteiro.md")).unwrap();
    f.rescan();
    let ev = f.take_events();
    assert!(
        matches!(&ev[..], [NoteEvent::Changed { title, path, .. }] if title == "roteiro" && path == ".tyba/notas/roteiro.md"),
        "{ev:?}"
    );
    assert!(!f.files.is_missing("g", "n"));
    assert_eq!(
        f.store.get_orbit_graph("g").unwrap().unwrap().value.nodes[0].title,
        "roteiro"
    );
}

#[test]
fn renaming_the_node_renames_the_file_without_overwriting() {
    let f = fx();
    let mut g = f.owner_save(f.graph(vec![note("n", "Plano", "p")]), &[]);
    std::fs::write(f.notes().join("roteiro.md"), "de outro").unwrap();
    g.nodes[0].title = "Roteiro".into();
    f.owner_save(g.clone(), &[]);
    assert!(!f.notes().join("plano.md").exists(), "sem órfão");
    assert_eq!(read(&f.notes().join("roteiro.md")), "de outro");
    assert_eq!(read(&f.notes().join("roteiro-2.md")), "p");
    // Salvar de novo com o mesmo título não renomeia outra vez.
    f.owner_save(g, &[]);
    assert!(f.notes().join("roteiro-2.md").exists());
    f.rescan();
    assert!(f.take_events().is_empty());
}

#[test]
fn removed_note_unlinks_but_keeps_the_file() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("a", "A", "a"), note("b", "B", "b")]), &[]);
    let mut without = g;
    without.nodes.retain(|n| n.id != "a");
    f.owner_save(without, &[]);
    let links = f.store.orbit_note_files("g").unwrap();
    assert_eq!(links.len(), 1);
    assert!(f.notes().join("a.md").exists());
}

#[test]
fn notes_dir_comes_from_config_and_never_leaves_the_graph() {
    let f = fx();
    *f.rel.lock() = "docs/notas".into();
    f.owner_save(f.graph(vec![note("n", "Plano", "x")]), &[]);
    assert_eq!(read(&f.root.join("docs/notas/plano.md")), "x");
    // Valor inválido (absoluto, ..) cai no padrão; o vínculo velho não vale
    // mais e a nota grava na pasta nova.
    *f.rel.lock() = "../fora".into();
    let g = f.store.get_orbit_graph("g").unwrap().unwrap().value;
    f.owner_save(g, &[]);
    assert_eq!(read(&f.notes().join("plano.md")), "x");
    assert!(!f.root.parent().unwrap().join("fora").exists());
}

#[cfg(unix)]
#[test]
fn symlinked_notes_dir_is_refused_and_nothing_is_written_outside() {
    let f = fx();
    let outside = f.root.parent().unwrap().join("fora");
    std::fs::create_dir(&outside).unwrap();
    std::fs::create_dir(f.root.join(".tyba")).unwrap();
    std::os::unix::fs::symlink(&outside, f.notes()).unwrap();
    f.owner_save(f.graph(vec![note("n", "Plano", "segredo")]), &[]);
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    assert!(matches!(f.state("n"), NoteStatus::Error { .. }));
    assert_eq!(f.saved_text("n"), "segredo", "fica no banco");
}

#[cfg(unix)]
#[test]
fn symlinked_note_file_pointing_outside_is_not_followed() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    let outside = f.root.parent().unwrap().join("alvo.md");
    std::fs::write(&outside, "de fora da pasta").unwrap();
    std::fs::remove_file(f.notes().join("plano.md")).unwrap();
    std::os::unix::fs::symlink(&outside, f.notes().join("plano.md")).unwrap();
    f.rescan();
    assert_eq!(f.saved_text("n"), "v1", "não lê pelo link");
    let mut g = f.store.get_orbit_graph("g").unwrap().unwrap().value;
    set_text(&mut g, "n", "v2");
    f.owner_save(g, &[("n", &hash("v1"))]);
    assert_eq!(read(&outside), "de fora da pasta", "não grava pelo link");
}

#[test]
fn huge_file_is_not_loaded() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "pequena")]), &[]);
    let big = "x".repeat(MAX_NOTE_BYTES as usize + 1);
    std::fs::write(f.notes().join("plano.md"), &big).unwrap();
    f.rescan();
    assert_eq!(f.saved_text("n"), "pequena");
    assert!(matches!(f.state("n"), NoteStatus::Error { .. }));
}

#[test]
fn core_write_goes_to_disk_and_refuses_over_an_unseen_change() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    let before = f.store.get_orbit_graph("g").unwrap().unwrap().value;
    let mut agent = before.clone();
    set_text(&mut agent, "n", "do agente");
    f.files.core_save(Some(&before), &mut agent, true).unwrap();
    assert_eq!(read(&f.notes().join("plano.md")), "do agente");
    f.store.save_orbit_graph(&agent, true, None).unwrap();
    f.rescan();
    assert!(
        f.take_events().is_empty(),
        "escrita do agente não é 'mudou fora'"
    );
    // O disco mudou e o watcher ainda não viu: o agente não grava por cima.
    std::fs::write(f.notes().join("plano.md"), "fora").unwrap();
    let mut again = agent.clone();
    set_text(&mut again, "n", "do agente 2");
    assert!(f.files.core_save(Some(&agent), &mut again, true).is_err());
    assert_eq!(read(&f.notes().join("plano.md")), "fora");
    f.rescan();
    assert_eq!(f.saved_text("n"), "fora");
}

#[test]
fn template_or_import_note_gets_its_own_file() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "a")]), &[]);
    let before = f.store.get_orbit_graph("g").unwrap().unwrap().value;
    let mut after = before.clone();
    after.nodes.push(note("m", "Plano", "do molde"));
    after.edges.push(Edge {
        id: "e".into(),
        from: "n".into(),
        to: "m".into(),
        kind: EdgeKind::Context,
    });
    f.files.core_save(Some(&before), &mut after, true).unwrap();
    assert_eq!(read(&f.notes().join("plano.md")), "a");
    assert_eq!(read(&f.notes().join("plano-2.md")), "do molde");
    assert_eq!(
        f.files.path("g", &after.dir, "m"),
        Some(f.notes().join("plano-2.md"))
    );
}
