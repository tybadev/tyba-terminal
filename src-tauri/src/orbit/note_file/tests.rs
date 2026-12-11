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

fn locked(id: &str, title: &str, text: &str) -> Node {
    let mut n = note(id, title, text);
    n.kind = NodeKind::Note {
        markdown: text.into(),
        locked: true,
    };
    n
}

impl Fx {
    fn graph(&self, nodes: Vec<Node>) -> Graph {
        Graph {
            groups: Vec::new(),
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

    fn persist(&self, consented: bool) -> impl FnMut(&Graph) -> Result<(), String> + '_ {
        move |g| {
            self.store
                .save_orbit_graph(g, consented, None)
                .map_err(|e| e.to_string())
        }
    }

    /// O que o `orbit_save_graph` faz.
    fn owner_save(&self, g: Graph, bases: &[(&str, &str)]) -> Graph {
        let bases = bases
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.files
            .owner_save(g, &bases, &mut self.persist(true))
            .unwrap()
    }

    fn core_save(&self, before: &Graph, after: &mut Graph) -> Result<(), String> {
        self.files
            .core_save(Some(before), after, true, &mut self.persist(true))
    }

    fn saved(&self) -> Graph {
        self.store.get_orbit_graph("g").unwrap().unwrap().value
    }

    fn saved_text(&self, node: &str) -> String {
        note_text(&self.saved(), node).unwrap()
    }

    fn take_events(&self) -> Vec<NoteEvent> {
        std::mem::take(&mut *self.events.lock())
    }

    fn rescan(&self) {
        self.files
            .rescan(&std::fs::canonicalize(self.notes()).unwrap());
    }

    fn open(&self) -> Graph {
        let mut stored = self.store.get_orbit_graph("g").unwrap().unwrap();
        self.files
            .open(&mut stored, &mut self.persist(true))
            .unwrap();
        stored.value
    }

    fn refresh(&self) -> Graph {
        let mut stored = self.store.get_orbit_graph("g").unwrap().unwrap();
        self.files
            .refresh(&mut stored, &mut self.persist(true))
            .unwrap();
        stored.value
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

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.notes().join(file), text).unwrap();
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.notes().join(file)).unwrap()
    }
}

fn with_text(g: &Graph, node: &str, text: &str) -> Graph {
    let mut g = g.clone();
    set_text(&mut g, node, text);
    g
}

#[test]
fn slug_is_safe_and_readable() {
    assert_eq!(slug("Plano"), "plano");
    assert_eq!(slug("  Revisão do código! "), "revisao-do-codigo");
    assert_eq!(slug("plano.md"), "plano");
    assert_eq!(slug("../../etc/passwd"), "etc-passwd");
    assert_eq!(slug("???"), "nota");
    assert_eq!(slug(""), "nota");
    // Nomes reservados do Windows ganham sufixo.
    assert_eq!(slug("CON"), "con-nota");
    assert_eq!(slug("nul"), "nul-nota");
    assert_eq!(slug("Com1"), "com1-nota");
    assert_eq!(slug("lpt9.md"), "lpt9-nota");
    assert_eq!(slug("console"), "console");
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
fn title_from_a_moved_file_follows_the_title_rule() {
    let long = format!("{}.md", "a".repeat(300));
    let t = title_from_file(&long);
    assert_eq!(t.chars().count(), crate::orbit::MAX_TITLE_CHARS);
    assert!(crate::orbit::title_problem(&t).is_none());
    let t = title_from_file("linha\u{2028}quebrada\u{85}.md");
    assert!(crate::orbit::title_problem(&t).is_none(), "{t:?}");
    assert_eq!(title_from_file(".md"), "nota");
}

#[test]
fn owner_save_writes_the_md_and_keeps_the_cache() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "# plano\n")]), &[]);
    assert_eq!(f.read("plano.md"), "# plano\n");
    assert_eq!(f.saved_text("n"), "# plano\n");
    assert_eq!(
        f.state("n"),
        NoteStatus::Disk {
            path: ".tyba/notas/plano.md".into()
        }
    );
    // Editar de novo (sem base explícita): a base é a que o core guardou.
    let g2 = with_text(&g, "n", "# plano\n- a\n");
    f.owner_save(g2.clone(), &[]);
    f.owner_save(with_text(&g2, "n", "# plano\n- a\n- b\n"), &[]);
    assert_eq!(f.read("plano.md"), "# plano\n- a\n- b\n");
    // Eco da própria gravação: o watcher não vê mudança.
    f.rescan();
    assert!(f.take_events().is_empty());
}

#[test]
fn created_notes_dir_gets_a_gitignore_that_is_never_overwritten() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "x")]), &[]);
    assert_eq!(f.read(".gitignore"), "*\n");
    // O `.gitignore` do projeto não é tocado.
    assert!(!f.root.join(".gitignore").exists());
    // Pasta que já existia (do dono): nada é criado nela.
    let g = fx();
    std::fs::create_dir_all(g.notes()).unwrap();
    std::fs::write(g.notes().join(".gitignore"), "meu\n").unwrap();
    g.owner_save(g.graph(vec![note("n", "Plano", "x")]), &[]);
    assert_eq!(g.read(".gitignore"), "meu\n");
    let h = fx();
    std::fs::create_dir_all(h.notes()).unwrap();
    h.owner_save(h.graph(vec![note("n", "Plano", "x")]), &[]);
    assert!(!h.notes().join(".gitignore").exists());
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
    f.files
        .core_save(None, &mut g, false, &mut f.persist(false))
        .unwrap();
    assert!(!f.notes().exists(), "importado sem consentimento não grava");
    let mut stored = f.store.get_orbit_graph("g").unwrap().unwrap();
    assert!(!stored.consented);
    f.files.open(&mut stored, &mut f.persist(false)).unwrap();
    assert!(!f.notes().exists());
    assert_eq!(
        f.state("n"),
        NoteStatus::Unconsented,
        "não é o N5: o grafo tem pasta"
    );
}

/// Grafo com pasta lido pela lista (Refresh) antes de ter `.md`: não é N5.
#[test]
fn graph_with_dir_not_yet_linked_is_unlinked_until_open() {
    let f = fx();
    let g = f.graph(vec![note("n", "Plano", "x")]);
    f.store.save_orbit_graph(&g, true, None).unwrap();
    f.refresh();
    assert_eq!(f.state("n"), NoteStatus::Unlinked);
    f.open();
    assert!(matches!(f.state("n"), NoteStatus::Disk { .. }));
}

#[test]
fn choosing_the_folder_writes_without_overwriting() {
    let f = fx();
    std::fs::create_dir_all(f.notes()).unwrap();
    f.write("plano.md", "do dono");
    let mut g = f.graph(vec![note("n", "Plano", "nota velha")]);
    g.dir = String::new();
    f.owner_save(g.clone(), &[]);
    // N5: a pasta é escolhida; o `.md` que já existe não é tocado.
    g.dir = f.root.to_string_lossy().into_owned();
    f.owner_save(g, &[]);
    assert_eq!(f.read("plano.md"), "do dono");
    assert_eq!(f.read("plano-2.md"), "nota velha");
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
    f.refresh();
    assert!(!f.notes().exists());
    // Abrir grava.
    f.open();
    assert_eq!(f.read("plano.md"), "antes do B5");
    // Mudou com o app fechado (e com CRLF de editor): abrir traz.
    f.write("plano.md", "novo\r\nfora\r\n");
    let g = f.open();
    assert_eq!(note_text(&g, "n").unwrap(), "novo\nfora\n");
    assert_eq!(f.saved_text("n"), "novo\nfora\n");
}

/// A3 (revisto na rodada 4): a lista registra a base do texto que entrega
/// só se não houver uma — o menu de grafos chama a lista sem levar ao
/// editor. Sem base nenhuma (app recém-aberto), vale o texto entregue.
#[test]
fn refresh_registers_the_base_of_the_text_it_delivers() {
    let f = fx();
    f.store
        .save_orbit_graph(&f.graph(vec![note("n", "Plano", "v1")]), true, None)
        .unwrap();
    f.open();
    // "Reinício": nenhuma base registrada.
    let again = NoteFiles::new(
        Arc::clone(&f.store),
        || DEFAULT_ORBIT_NOTES_DIR.into(),
        |_| {},
        |_| {},
    );
    f.write("plano.md", "v2");
    let mut stored = f.store.get_orbit_graph("g").unwrap().unwrap();
    again.refresh(&mut stored, &mut f.persist(true)).unwrap();
    assert_eq!(note_text(&stored.value, "n").unwrap(), "v2");
    // O dono edita o v2 que recebeu, sem base explícita: grava.
    again
        .owner_save(
            with_text(&stored.value, "n", "v2 editado"),
            &HashMap::new(),
            &mut f.persist(true),
        )
        .unwrap();
    assert_eq!(f.read("plano.md"), "v2 editado");
    // Com base explícita (o contrato do front), também.
    f.write("plano.md", "v3");
    let delivered = f.refresh();
    f.owner_save(
        with_text(&delivered, "n", "v3 editado"),
        &[("n", &hash("v3"))],
    );
    assert_eq!(f.read("plano.md"), "v3 editado");
}

/// Rodada 4, item 1: o menu de grafos (refresh) não troca a base do
/// editor, que segue com v1.
#[test]
fn refresh_does_not_move_the_editor_base() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "de fora");
    f.rescan();
    f.refresh();
    f.take_events();
    f.owner_save(with_text(&g, "n", "v1 editado"), &[]);
    assert_eq!(f.read("plano.md"), "de fora");
    assert!(matches!(
        &f.take_events()[..],
        [NoteEvent::Conflict { disk, mine, .. }] if disk == "de fora" && mine == "v1 editado"
    ));
}

/// Rodada 4, item 2: dois nós com o mesmo texto, `a.md` some e `b.md` vira
/// `w.md` no mesmo intervalo: nenhum dos dois segue (não dá para saber de
/// quem é), e nunca os dois no mesmo arquivo.
#[test]
fn two_twins_never_follow_the_same_moved_file() {
    let f = fx();
    f.owner_save(
        f.graph(vec![note("a", "A", "igual"), note("b", "B", "igual")]),
        &[],
    );
    std::fs::remove_file(f.notes().join("a.md")).unwrap();
    std::fs::rename(f.notes().join("b.md"), f.notes().join("w.md")).unwrap();
    f.rescan();
    let files: Vec<String> = f
        .store
        .orbit_note_files("g")
        .unwrap()
        .into_iter()
        .map(|l| l.file)
        .collect();
    assert_eq!(files.iter().filter(|n| *n == "w.md").count(), 0);
    assert!(f.files.is_missing("g", "a"));
    assert!(f.files.is_missing("g", "b"));
}

/// Vínculo decidido na mesma passada conta como tomado.
#[test]
fn link_decided_in_the_same_pass_is_claimed() {
    let f = fx();
    f.owner_save(f.graph(vec![note("a", "A", "texto a")]), &[]);
    let link = f.store.orbit_note_files("g").unwrap().remove(0);
    let dir = std::fs::canonicalize(f.notes()).unwrap();
    f.write("w.md", "texto a");
    std::fs::remove_file(f.notes().join("a.md")).unwrap();
    let mut other = link.clone();
    other.node_id = "x".into();
    other.file = "w.md".into();
    assert_eq!(
        f.files.moved_to(&dir, &link, &dir, &[]),
        Some("w.md".into())
    );
    assert_eq!(f.files.moved_to(&dir, &link, &dir, &[other]), None);
}

#[test]
fn outside_change_reloads_and_emits_once() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "v2 de fora");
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

/// A4: segredo que entra pelo disco é redigido no banco; o arquivo do dono
/// não muda, e o cache redigido não vira "mudou fora" a cada rescan.
#[test]
fn text_from_disk_is_redacted_in_the_db_only() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    let secret = "chave AKIAIOSFODNN7EXAMPLE".to_string();
    f.write("plano.md", &secret);
    f.rescan();
    let cached = f.saved_text("n");
    assert!(!cached.contains("AKIA"), "{cached}");
    assert_eq!(f.read("plano.md"), secret);
    f.take_events();
    f.rescan();
    assert!(f.take_events().is_empty());
    // Salvar sem mexer não regrava o arquivo do dono.
    f.owner_save(f.saved(), &[]);
    assert_eq!(f.read("plano.md"), secret);
}

#[test]
fn stale_unedited_front_adopts_the_disk() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "v2");
    f.rescan();
    f.take_events();
    // O front ainda tem v1 e só moveu um nó: nada de conflito nem de gravar.
    let saved = f.owner_save(g, &[]);
    assert_eq!(note_text(&saved, "n").unwrap(), "v2");
    assert_eq!(f.read("plano.md"), "v2");
    assert!(f.take_events().is_empty());
}

#[test]
fn editing_a_stale_version_is_a_conflict_and_nothing_is_written() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "do disco");
    let mine = with_text(&g, "n", "a minha");
    // O front editou sobre v1 sem ter visto a mudança.
    let saved = f.owner_save(mine.clone(), &[("n", &hash("v1"))]);
    assert_eq!(f.read("plano.md"), "do disco");
    assert_eq!(
        note_text(&saved, "n").unwrap(),
        "v1",
        "nada entra no banco até o dono escolher"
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
    f.owner_save(with_text(&g, "n", "a minha, mais"), &[("n", &hash("v1"))]);
    assert_eq!(f.read("plano.md"), "do disco");
    assert!(matches!(f.state("n"), NoteStatus::Conflict { mine, .. } if mine == "a minha, mais"));
    // O disco muda de novo: o aviso fica, contra a mais nova.
    f.take_events();
    f.write("plano.md", "do disco 2");
    f.rescan();
    assert!(matches!(
        &f.take_events()[..],
        [NoteEvent::Conflict { disk, .. }] if disk == "do disco 2"
    ));
    assert_eq!(f.saved_text("n"), "v1");
    // Agente não escreve por cima enquanto o dono decide.
    let before = f.saved();
    let mut agent = with_text(&before, "n", "do agente");
    assert!(f.core_save(&before, &mut agent).is_err());
    // Manter a minha.
    assert_eq!(f.files.resolve("g", "n", true).unwrap(), "a minha, mais");
    assert_eq!(f.read("plano.md"), "a minha, mais");
    assert_eq!(f.saved_text("n"), "a minha, mais");
    assert!(matches!(f.state("n"), NoteStatus::Disk { .. }));
    f.rescan();
    assert!(f.take_events().is_empty());
}

/// D1: o conflito pendente sobrevive ao fechar o app.
#[test]
fn pending_conflict_survives_a_restart_and_is_cleared_on_choice() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "fora");
    f.owner_save(with_text(&g, "n", "minha"), &[("n", &hash("v1"))]);
    // "Reabrir": outro NoteFiles sobre o mesmo banco.
    let again = NoteFiles::new(
        Arc::clone(&f.store),
        || DEFAULT_ORBIT_NOTES_DIR.into(),
        |_| {},
        |_| {},
    );
    let stored = f.store.get_orbit_graph("g").unwrap().unwrap();
    let st = again.states(&stored).unwrap();
    assert!(
        matches!(&st[0].status, NoteStatus::Conflict { disk, mine, .. } if disk == "fora" && mine == "minha")
    );
    let mut stored = f.store.get_orbit_graph("g").unwrap().unwrap();
    again.open(&mut stored, &mut f.persist(true)).unwrap();
    assert_eq!(note_text(&stored.value, "n").unwrap(), "v1");
    assert_eq!(f.read("plano.md"), "fora");
    assert_eq!(again.resolve("g", "n", false).unwrap(), "fora");
    let link = &f.store.orbit_note_files("g").unwrap()[0];
    assert!(link.conflict.is_none(), "a versão do dono sai do banco");
}

#[test]
fn reload_drops_mine_and_keep_mine_checks_the_disk_again() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "fora");
    f.owner_save(with_text(&g, "n", "minha"), &[("n", &hash("v1"))]);
    // Mudou de novo entre o aviso e o clique: "manter" não grava às cegas.
    f.write("plano.md", "fora 2");
    assert!(f.files.resolve("g", "n", true).is_err());
    assert_eq!(f.read("plano.md"), "fora 2");
    // Recarregar: vale o disco, e a minha some (não é guardada).
    assert_eq!(f.files.resolve("g", "n", false).unwrap(), "fora 2");
    assert_eq!(f.saved_text("n"), "fora 2");
    assert!(matches!(f.state("n"), NoteStatus::Disk { .. }));
    assert!(
        f.files.resolve("g", "n", false).is_err(),
        "sem conflito pendente"
    );
}

/// D2: nota com cadeado não aceita mudança de fora sozinha.
#[test]
fn locked_note_turns_outside_change_into_a_conflict() {
    let f = fx();
    f.owner_save(f.graph(vec![locked("n", "Regras", "do dono")]), &[]);
    f.write("regras.md", "trocada por fora");
    f.rescan();
    assert_eq!(f.saved_text("n"), "do dono");
    assert!(matches!(
        &f.take_events()[..],
        [NoteEvent::Conflict { disk, mine, .. }] if disk == "trocada por fora" && mine == "do dono"
    ));
    // Abrir e a lista também não deixam entrar.
    assert_eq!(note_text(&f.open(), "n").unwrap(), "do dono");
    assert_eq!(note_text(&f.refresh(), "n").unwrap(), "do dono");
    assert_eq!(f.files.resolve("g", "n", true).unwrap(), "do dono");
    assert_eq!(f.read("regras.md"), "do dono");
}

/// A1: escrita do core parte do texto que ela leu; nota que ela não mexeu
/// adota o disco e nunca reverte, nem depois de uma falha parcial.
#[test]
fn core_write_never_reverts_an_untouched_note() {
    let f = fx();
    f.owner_save(
        f.graph(vec![note("c", "C", "c0"), note("m", "M", "m0")]),
        &[],
    );
    f.write("c.md", "c de fora");
    f.write("m.md", "m de fora");
    let before = f.saved();
    let mut changed = with_text(&before, "m", "m do agente");
    assert!(f.core_save(&before, &mut changed).is_err());
    assert_eq!(
        changed,
        with_text(&before, "m", "m do agente"),
        "falha devolve o grafo como veio"
    );
    assert_eq!(f.saved_text("c"), "c0", "nada foi gravado no banco");
    assert_eq!(f.read("m.md"), "m de fora");
    f.rescan();
    assert_eq!(f.saved_text("c"), "c de fora");
    let before = f.saved();
    let mut same = before.clone();
    f.core_save(&before, &mut same).unwrap();
    assert_eq!(f.read("c.md"), "c de fora");
    assert_eq!(f.saved_text("c"), "c de fora");
    // Mesmo sem o rescan no meio: o core parte de um grafo velho (c0) e não
    // mexe em C — adota o disco, não grava c0 de volta.
    f.write("c.md", "c de fora 2");
    let stale = f.graph(vec![
        note("c", "C", "c de fora"),
        note("m", "M", "m de fora"),
    ]);
    let mut stale_after = stale.clone();
    f.core_save(&stale, &mut stale_after).unwrap();
    assert_eq!(f.read("c.md"), "c de fora 2");
    assert_eq!(f.saved_text("c"), "c de fora 2");
}

#[test]
fn core_write_goes_to_disk_and_refuses_over_an_unseen_change() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    let before = f.saved();
    let mut agent = with_text(&before, "n", "do agente");
    f.core_save(&before, &mut agent).unwrap();
    assert_eq!(f.read("plano.md"), "do agente");
    f.rescan();
    assert!(
        f.take_events().is_empty(),
        "escrita do agente não é 'mudou fora'"
    );
    // O disco mudou e o watcher ainda não viu: o agente não grava por cima.
    f.write("plano.md", "fora");
    let mut again = with_text(&agent, "n", "do agente 2");
    assert!(f.core_save(&agent, &mut again).is_err());
    assert_eq!(f.read("plano.md"), "fora");
    assert_eq!(f.saved_text("n"), "do agente", "banco não gravou");
    f.rescan();
    assert_eq!(f.saved_text("n"), "fora");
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
            path: ".tyba/notas/plano.md".into(),
            mine: None,
        }
    );
    // O front não edita; se mandar outro texto, fica o último visto e nada
    // é recriado sozinho.
    let saved = f.owner_save(with_text(&g, "n", "outro"), &[]);
    assert_eq!(note_text(&saved, "n").unwrap(), "último");
    assert!(!f.notes().join("plano.md").exists());
    f.rescan();
    assert!(f.take_events().is_empty(), "um aviso só");
    // Agente não escreve nela.
    let before = f.saved();
    let mut agent = with_text(&before, "n", "do agente");
    assert!(f.core_save(&before, &mut agent).is_err());
    // Gravar de novo.
    assert_eq!(f.files.rewrite("g", "n").unwrap(), ".tyba/notas/plano.md");
    assert_eq!(f.read("plano.md"), "último");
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
    assert_eq!(f.saved().nodes[0].title, "roteiro");
}

/// A7: nota vazia ou texto que casa com mais de um arquivo não é seguida.
#[test]
fn ambiguous_or_empty_move_is_not_followed() {
    let f = fx();
    f.owner_save(
        f.graph(vec![note("v", "Vazia", ""), note("n", "Plano", "igual")]),
        &[],
    );
    std::fs::remove_file(f.notes().join("vazia.md")).unwrap();
    f.write("qualquer.md", "");
    std::fs::remove_file(f.notes().join("plano.md")).unwrap();
    f.write("a.md", "igual");
    f.write("b.md", "igual");
    f.rescan();
    assert!(f.files.is_missing("g", "v"));
    assert!(f.files.is_missing("g", "n"));
    assert_eq!(f.saved().nodes[1].title, "Plano");
}

/// A8: o nó que volta (⌘Z) reaproveita o `.md` que ele deixou.
#[test]
fn node_restored_with_undo_reuses_its_own_file() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "texto")]), &[]);
    let mut without = g.clone();
    without.nodes.clear();
    f.owner_save(without, &[]);
    assert!(f.notes().join("plano.md").exists());
    f.owner_save(g, &[]);
    assert!(!f.notes().join("plano-2.md").exists());
    assert_eq!(f.store.orbit_note_files("g").unwrap()[0].file, "plano.md");
    // Conteúdo diferente não é dele: nome novo, sem tocar no arquivo.
    let other = fx();
    std::fs::create_dir_all(other.notes()).unwrap();
    other.write("plano.md", "de outra coisa");
    other.owner_save(other.graph(vec![note("n", "Plano", "texto")]), &[]);
    assert_eq!(other.read("plano.md"), "de outra coisa");
    assert_eq!(other.read("plano-2.md"), "texto");
}

#[test]
fn renaming_the_node_renames_the_file_without_overwriting() {
    let f = fx();
    let mut g = f.owner_save(f.graph(vec![note("n", "Plano", "p")]), &[]);
    f.write("roteiro.md", "de outro");
    g.nodes[0].title = "Roteiro".into();
    f.owner_save(g.clone(), &[]);
    assert!(!f.notes().join("plano.md").exists(), "sem órfão");
    assert_eq!(f.read("roteiro.md"), "de outro");
    assert_eq!(f.read("roteiro-2.md"), "p");
    f.owner_save(g, &[]);
    assert!(f.notes().join("roteiro-2.md").exists());
    f.rescan();
    assert!(f.take_events().is_empty());
}

#[test]
fn rename_without_hard_link_never_overwrites() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.md");
    let b = tmp.path().join("b.md");
    std::fs::write(&a, "a").unwrap();
    std::fs::write(&b, "b").unwrap();
    assert!(rename_no_clobber(&a, &b).is_err());
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "b");
    let c = tmp.path().join("c.md");
    rename_no_clobber(&a, &c).unwrap();
    assert!(!a.exists());
    assert_eq!(std::fs::read_to_string(&c).unwrap(), "a");
}

#[test]
fn removed_note_unlinks_but_keeps_the_file() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("a", "A", "a"), note("b", "B", "b")]), &[]);
    let mut without = g;
    without.nodes.retain(|n| n.id != "a");
    f.owner_save(without, &[]);
    assert_eq!(f.store.orbit_note_files("g").unwrap().len(), 1);
    assert!(f.notes().join("a.md").exists());
}

#[test]
fn notes_dir_comes_from_config_and_never_leaves_the_graph() {
    let f = fx();
    *f.rel.lock() = "docs/notas".into();
    f.owner_save(f.graph(vec![note("n", "Plano", "x")]), &[]);
    assert_eq!(
        std::fs::read_to_string(f.root.join("docs/notas/plano.md")).unwrap(),
        "x"
    );
    *f.rel.lock() = "../fora".into();
    f.owner_save(f.saved(), &[]);
    assert_eq!(f.read("plano.md"), "x");
    assert!(!f.root.parent().unwrap().join("fora").exists());
}

/// A2 e A6: pasta recusada vira estado `error` com evento e caminho
/// relativo; o texto do dono não volta; o agente recebe falha.
#[cfg(unix)]
#[test]
fn symlinked_notes_dir_is_refused_visibly_and_nothing_is_written_outside() {
    let f = fx();
    let outside = f.root.parent().unwrap().join("fora");
    std::fs::create_dir(&outside).unwrap();
    std::fs::create_dir(f.root.join(".tyba")).unwrap();
    std::os::unix::fs::symlink(&outside, f.notes()).unwrap();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "segredo")]), &[]);
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    let NoteStatus::Error { message } = f.state("n") else {
        panic!("{:?}", f.state("n"))
    };
    assert!(
        message.starts_with('{'),
        "a tela recebe o código: {message}"
    );
    assert!(plain(&message).starts_with(".tyba/notas:"), "{message}");
    assert!(!message.contains(&*f.root.to_string_lossy()), "{message}");
    assert!(matches!(&f.take_events()[..], [NoteEvent::Error { .. }]));
    let saved = f.owner_save(with_text(&g, "n", "editado"), &[]);
    assert_eq!(note_text(&saved, "n").unwrap(), "editado");
    assert!(f.take_events().is_empty(), "mesmo erro, um aviso só");
    let before = f.saved();
    let mut agent = with_text(&before, "n", "do agente");
    assert!(f.core_save(&before, &mut agent).is_err());
}

/// A2: erro de leitura não reverte o texto do dono; quando o arquivo volta
/// a ser legível, o que divergiu vira conflito, não adoção do disco.
#[test]
fn read_error_keeps_owner_text_and_becomes_a_conflict_on_return() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "binário \u{1}");
    let saved = f.owner_save(with_text(&g, "n", "editado no erro"), &[]);
    assert_eq!(note_text(&saved, "n").unwrap(), "editado no erro");
    assert!(matches!(f.state("n"), NoteStatus::Error { .. }));
    let ev = f.take_events();
    assert!(matches!(&ev[..], [NoteEvent::Error { message, .. }] if message.contains("plano.md")));
    // Agente que tenta escrever recebe falha.
    let before = f.saved();
    let mut agent = with_text(&before, "n", "do agente");
    assert!(f.core_save(&before, &mut agent).is_err());
    // O arquivo volta legível com outro texto: conflito, nada se perde.
    f.write("plano.md", "consertado fora");
    f.rescan();
    assert_eq!(f.saved_text("n"), "editado no erro");
    assert!(matches!(
        f.state("n"),
        NoteStatus::Conflict { disk, mine, .. } if disk == "consertado fora" && mine == "editado no erro"
    ));
}

#[test]
fn huge_file_is_not_loaded() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "pequena")]), &[]);
    let big = "x".repeat(MAX_NOTE_BYTES as usize + 1);
    f.write("plano.md", &big);
    f.rescan();
    assert_eq!(f.saved_text("n"), "pequena");
    let NoteStatus::Error { message } = f.state("n") else {
        panic!()
    };
    assert!(!message.contains(&*f.root.to_string_lossy()), "{message}");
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
    let NoteStatus::Error { message } = f.state("n") else {
        panic!()
    };
    assert!(message.contains("fora da pasta das notas"), "{message}");
    f.owner_save(with_text(&f.saved(), "n", "v2"), &[("n", &hash("v1"))]);
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "de fora da pasta",
        "não grava pelo link"
    );
}

#[test]
fn template_or_import_note_gets_its_own_file() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "a")]), &[]);
    let before = f.saved();
    let mut after = before.clone();
    after.nodes.push(note("m", "Plano", "do molde"));
    after.edges.push(Edge {
        id: "e".into(),
        from: "n".into(),
        to: "m".into(),
        kind: EdgeKind::Context,
    });
    f.core_save(&before, &mut after).unwrap();
    assert_eq!(f.read("plano.md"), "a");
    assert_eq!(f.read("plano-2.md"), "do molde");
    assert_eq!(
        f.files.path("g", &after.dir, "m"),
        Some(f.notes().join("plano-2.md"))
    );
}

/// Rodada 2, item 1: arquivo com dado sensível é só leitura no TYBA. O
/// texto redigido nunca vai para o arquivo.
#[test]
fn sensitive_note_is_read_only_and_never_gets_redacted_text() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    let secret = "url postgres://app:hunter2senha@db/x\nchave AKIAIOSFODNN7EXAMPLE\n";
    f.write("plano.md", secret);
    f.rescan();
    f.take_events();
    let cached = f.saved_text("n");
    assert!(!cached.contains("AKIA"), "{cached}");
    assert!(!cached.contains("hunter2senha"), "{cached}");
    assert!(matches!(f.state("n"), NoteStatus::Sensitive { .. }));
    // O dono edita o texto redigido que recebeu: nada vai para o disco.
    let saved = f.owner_save(
        with_text(&f.saved(), "n", &format!("{cached}mais")),
        &[("n", &hash(&cached))],
    );
    assert_eq!(f.read("plano.md"), secret);
    assert_eq!(note_text(&saved, "n").unwrap(), cached);
    assert!(matches!(
        &f.take_events()[..],
        [NoteEvent::Sensitive { path, .. }] if path == ".tyba/notas/plano.md"
    ));
    // O agente (anexa ao texto redigido) recebe falha clara.
    let before = f.saved();
    let mut agent = with_text(&before, "n", &format!("{cached}do agente"));
    let err = f.core_save(&before, &mut agent).unwrap_err();
    assert!(err.contains("sensível"), "{err}");
    assert_eq!(f.read("plano.md"), secret);
    // Gravar de novo não recria com o texto redigido.
    std::fs::remove_file(f.notes().join("plano.md")).unwrap();
    f.rescan();
    assert!(f.files.rewrite("g", "n").is_err());
    assert!(!f.notes().join("plano.md").exists());
}

#[test]
fn sensitive_locked_conflict_cannot_keep_the_redacted_version() {
    let f = fx();
    f.owner_save(f.graph(vec![locked("n", "Regras", "v1")]), &[]);
    // Cadeado: o texto sensível de fora não entra; vira conflito.
    f.write("regras.md", "chave AKIAIOSFODNN7EXAMPLE");
    f.rescan();
    assert!(matches!(f.state("n"), NoteStatus::Conflict { .. }));
    assert!(f.files.resolve("g", "n", true).is_err());
    assert_eq!(f.read("regras.md"), "chave AKIAIOSFODNN7EXAMPLE");
    let text = f.files.resolve("g", "n", false).unwrap();
    assert!(!text.contains("AKIA"));
    assert!(matches!(f.state("n"), NoteStatus::Sensitive { .. }));
}

/// O que torna a nota sensível é o que foi gravado, não os literais da
/// redação deste processo: depois de "reiniciar" (literal esquecido), o
/// arquivo igual não vira mudança nem conflito.
#[test]
fn sensitive_state_does_not_depend_on_process_literals() {
    let f = fx();
    let slot = "teste:note_file:literal";
    let literal = "fixture-literal-da-nota-Qx81";
    f.owner_save(f.graph(vec![locked("n", "Regras", "r1")]), &[]);
    crate::session::redact::set_literal(slot, literal);
    f.write("regras.md", &format!("valor {literal}"));
    f.rescan();
    f.files.resolve("g", "n", false).unwrap();
    crate::session::redact::forget_literal(slot);
    f.take_events();
    let again = NoteFiles::new(
        Arc::clone(&f.store),
        || DEFAULT_ORBIT_NOTES_DIR.into(),
        |e| panic!("sem evento: {e:?}"),
        |_| {},
    );
    again.rescan(&std::fs::canonicalize(f.notes()).unwrap());
    let mut stored = f.store.get_orbit_graph("g").unwrap().unwrap();
    again.open(&mut stored, &mut f.persist(true)).unwrap();
    assert!(!note_text(&stored.value, "n").unwrap().contains(literal));
    assert!(matches!(f.state("n"), NoteStatus::Sensitive { .. }));
}

/// Rodada 2, item 2: o grafo de onde o agente partiu é mais velho que o
/// vínculo (o watcher adotou a mudança no meio): C fica com o disco.
#[test]
fn core_write_from_an_older_read_keeps_what_the_watcher_adopted() {
    let f = fx();
    f.owner_save(
        f.graph(vec![note("c", "C", "c0"), note("m", "M", "m0")]),
        &[],
    );
    let before = f.saved();
    f.write("c.md", "c de fora");
    f.rescan();
    f.take_events();
    let mut after = with_text(&before, "m", "m do agente");
    f.core_save(&before, &mut after).unwrap();
    assert_eq!(f.saved_text("c"), "c de fora");
    assert_eq!(f.read("c.md"), "c de fora");
    assert_eq!(f.read("m.md"), "m do agente");
    assert!(matches!(f.state("c"), NoteStatus::Disk { .. }));
    assert!(f.take_events().is_empty());
    // Open lido antes do lock também não volta C.
    let mut stale = f.store.get_orbit_graph("g").unwrap().unwrap();
    set_text(&mut stale.value, "c", "c0");
    f.files.open(&mut stale, &mut f.persist(true)).unwrap();
    assert_eq!(note_text(&stale.value, "c").unwrap(), "c de fora");
}

/// Rodada 2, item 3: depois de reabrir, salvar sem editar a nota (arrastar
/// um nó) não troca a versão do dono pelo texto do banco.
#[test]
fn saving_without_editing_keeps_the_pending_mine() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "fora");
    f.owner_save(with_text(&g, "n", "minha"), &[("n", &hash("v1"))]);
    let again = NoteFiles::new(
        Arc::clone(&f.store),
        || DEFAULT_ORBIT_NOTES_DIR.into(),
        |_| {},
        |_| {},
    );
    let mut moved = f.saved();
    moved.nodes[0].position.x = 99.0;
    again
        .owner_save(moved, &HashMap::new(), &mut f.persist(true))
        .unwrap();
    let link = &f.store.orbit_note_files("g").unwrap()[0];
    assert_eq!(link.conflict.as_ref().unwrap().mine, "minha");
    assert_eq!(f.saved_text("n"), "v1");
}

/// Rodada 2, item 4: arquivo ilegível com conflito pendente — o texto
/// novo do dono vai para a versão dele.
#[test]
fn edit_during_read_error_with_pending_conflict_goes_to_mine() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "fora");
    f.owner_save(with_text(&g, "n", "minha"), &[("n", &hash("v1"))]);
    f.write("plano.md", "quebrado \u{1}");
    f.owner_save(with_text(&g, "n", "minha, depois"), &[("n", &hash("v1"))]);
    let link = &f.store.orbit_note_files("g").unwrap()[0];
    assert_eq!(link.conflict.as_ref().unwrap().mine, "minha, depois");
    assert_eq!(f.saved_text("n"), "v1");
}

/// Rodada 2, item 5: trocar a pasta das notas com conflito pendente leva o
/// texto do dono para a pasta nova.
#[test]
fn changing_notes_dir_with_pending_conflict_keeps_mine() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "fora");
    f.owner_save(with_text(&g, "n", "minha"), &[("n", &hash("v1"))]);
    *f.rel.lock() = "docs/notas".into();
    f.owner_save(f.saved(), &[]);
    assert_eq!(
        std::fs::read_to_string(f.root.join("docs/notas/plano.md")).unwrap(),
        "minha"
    );
    assert_eq!(f.saved_text("n"), "minha");
    assert_eq!(f.read("plano.md"), "fora");
}

/// Rodada 3, item 1: o agente parte de v1; o dono salva v2 no meio. A
/// escrita do agente (v1 + anexo) falha e o disco fica com v2.
#[test]
fn core_edit_from_an_older_read_fails_after_owner_saved() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    let before = f.saved();
    f.owner_save(with_text(&g, "n", "v2 do dono"), &[]);
    assert_eq!(f.read("plano.md"), "v2 do dono");
    let mut agent = with_text(&before, "n", "v1\nanexo");
    let err = f.core_save(&before, &mut agent).unwrap_err();
    assert!(err.contains("mudou no disco"), "{err}");
    assert_eq!(f.read("plano.md"), "v2 do dono");
    assert_eq!(f.saved_text("n"), "v2 do dono");
}

/// Rodada 3, item 1: o agente parte de v1; o watcher adota "de fora" no
/// meio. A escrita do agente falha e o disco fica intacto.
#[test]
fn core_edit_from_an_older_read_fails_after_rescan_adopted() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    let before = f.saved();
    f.write("plano.md", "de fora");
    f.rescan();
    let mut agent = with_text(&before, "n", "v1\nanexo");
    assert!(f.core_save(&before, &mut agent).is_err());
    assert_eq!(f.read("plano.md"), "de fora");
    assert_eq!(f.saved_text("n"), "de fora");
}

/// Rodada 3, item 2: ⌘Z de nota sensível reaproveita o próprio arquivo
/// (vinculado como sensível) e nunca cria `.md` com texto redigido.
#[test]
fn undo_of_a_sensitive_note_reuses_its_file() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    let secret = "chave AKIAIOSFODNN7EXAMPLE";
    f.write("plano.md", secret);
    f.rescan();
    let g = f.saved();
    let mut without = g.clone();
    without.nodes.clear();
    f.owner_save(without, &[]);
    f.owner_save(g, &[]);
    assert!(!f.notes().join("plano-2.md").exists());
    assert_eq!(f.read("plano.md"), secret);
    assert!(matches!(f.state("n"), NoteStatus::Sensitive { .. }));
    // Sem o arquivo dele: nada é criado a partir do texto redigido.
    let h = fx();
    let red = h.graph(vec![note(
        "n",
        "Plano",
        &format!("x {}", crate::session::redact::REDACTION_MARK),
    )]);
    h.owner_save(red, &[]);
    assert!(!h.notes().join("plano.md").exists());
    assert!(matches!(h.state("n"), NoteStatus::Error { .. }));
    let before = h.saved();
    let mut agent = with_text(&before, "n", "y [REDACTED]");
    assert!(h.core_save(&before, &mut agent).is_err());
}

/// Rodada 3, item 3: pasta recusada com conflito pendente — a edição do
/// dono vai para a versão dele.
#[cfg(unix)]
#[test]
fn edit_during_folder_error_with_pending_conflict_goes_to_mine() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "fora");
    f.owner_save(with_text(&g, "n", "minha"), &[("n", &hash("v1"))]);
    // A pasta vira link simbólico: erro de pasta.
    let moved = f.root.join("notas-reais");
    std::fs::rename(f.notes(), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, f.notes()).unwrap();
    f.owner_save(with_text(&g, "n", "minha, depois"), &[("n", &hash("v1"))]);
    let link = &f.store.orbit_note_files("g").unwrap()[0];
    assert_eq!(link.conflict.as_ref().unwrap().mine, "minha, depois");
    assert_eq!(f.saved_text("n"), "v1");
}

/// Rodada 3, item 4: nome já vinculado com outra caixa ou outra forma
/// Unicode não é seguido como `mv` de outro nó.
#[test]
fn names_are_compared_without_case_or_normalization() {
    assert_eq!(name_key("Plano.md"), name_key("plano.MD"));
    assert_eq!(name_key("Revis\u{e3}o.md"), name_key("Revisa\u{303}o.md"));
    let f = fx();
    f.owner_save(
        f.graph(vec![
            note("a", "Plano", "igual"),
            note("b", "Outra", "igual"),
        ]),
        &[],
    );
    // `b` some; o único `.md` com o mesmo texto é o de `a` (outra caixa no
    // vínculo seria o mesmo arquivo num disco sem caixa).
    std::fs::remove_file(f.notes().join("outra.md")).unwrap();
    let mut links = f.store.orbit_note_files("g").unwrap();
    let a = links.iter_mut().find(|l| l.node_id == "a").unwrap();
    a.file = "PLANO.md".into();
    f.store.set_orbit_note_file("g", a).unwrap();
    f.rescan();
    assert!(f.files.is_missing("g", "b"));
}

/// Rodada 3, item 5: o aviso de nota sensível sai uma vez por edição, não
/// a cada save sem edição.
#[test]
fn sensitive_warning_only_when_the_owner_edits() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "chave AKIAIOSFODNN7EXAMPLE");
    f.rescan();
    f.take_events();
    // Salvar sem mexer na nota (front com o texto do banco, sem base).
    f.owner_save(f.saved(), &[]);
    f.owner_save(f.saved(), &[]);
    assert!(f.take_events().is_empty());
    let edited = with_text(&f.saved(), "n", "editado");
    f.owner_save(edited.clone(), &[]);
    assert_eq!(f.take_events().len(), 1);
    // O front segue com a mesma edição recusada: sem novo aviso.
    f.owner_save(edited, &[]);
    assert!(f.take_events().is_empty());
}

/// Rodada 2, item 6: nome escolhido fora (um `mv`) não é "corrigido".
#[test]
fn file_renamed_outside_keeps_its_name() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "texto")]), &[]);
    std::fs::rename(f.notes().join("plano.md"), f.notes().join("Plano Q3.md")).unwrap();
    f.rescan();
    assert_eq!(f.saved().nodes[0].title, "Plano Q3");
    f.owner_save(f.saved(), &[]);
    assert!(f.notes().join("Plano Q3.md").exists());
    assert!(!f.notes().join("plano-q3.md").exists());
    // Renomear pelo TYBA renomeia.
    let mut g = f.saved();
    g.nodes[0].title = "Roteiro".into();
    f.owner_save(g, &[]);
    assert!(f.notes().join("roteiro.md").exists());
}

/// B2: o grupo Notas do compositor mostra o `.md` sem nó no canvas.
#[test]
fn orphans_are_the_md_files_without_a_note_node() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("a", "A", "a"), note("b", "B", "b")]), &[]);
    f.write("solta.md", "criada fora");
    f.write("nao-e-nota.txt", "x");
    std::fs::create_dir(f.notes().join("pasta.md")).unwrap();
    let stored = || f.store.get_orbit_graph("g").unwrap().unwrap();
    assert_eq!(f.files.orphans(&stored()), vec![".tyba/notas/solta.md"]);
    // Apagar o nó deixa o `.md`, que passa a aparecer sem nó no canvas.
    let mut without = g;
    without.nodes.retain(|n| n.id != "a");
    f.owner_save(without, &[]);
    assert_eq!(
        f.files.orphans(&stored()),
        vec![".tyba/notas/a.md", ".tyba/notas/solta.md"]
    );
}

#[test]
fn orphans_need_a_consented_graph_with_a_folder() {
    let f = fx();
    f.store
        .save_orbit_graph(&f.graph(vec![]), false, None)
        .unwrap();
    std::fs::create_dir_all(f.notes()).unwrap();
    f.write("solta.md", "x");
    let stored = f.store.get_orbit_graph("g").unwrap().unwrap();
    assert!(f.files.orphans(&stored).is_empty());
}

/// "Mostrar no Finder": só o `.md` de verdade dentro da pasta do grafo.
#[cfg(unix)]
#[test]
fn reveal_path_only_inside_the_graph_dir() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    let dir = f.root.to_string_lossy().into_owned();
    assert_eq!(
        f.files.reveal_path("g", &dir, "n").unwrap(),
        f.notes().join("plano.md")
    );
    assert!(f.files.reveal_path("g", &dir, "outro").is_err());
    // Link para fora da pasta do grafo: recusado.
    let outside = f.root.parent().unwrap().join("alvo.md");
    std::fs::write(&outside, "de fora").unwrap();
    std::fs::remove_file(f.notes().join("plano.md")).unwrap();
    std::os::unix::fs::symlink(&outside, f.notes().join("plano.md")).unwrap();
    assert!(f.files.reveal_path("g", &dir, "n").is_err());
    // Sem arquivo: erro.
    std::fs::remove_file(f.notes().join("plano.md")).unwrap();
    assert!(f.files.reveal_path("g", &dir, "n").is_err());
}

/// Gate da tela, item 1: o texto que a tela recebeu do core (com a base
/// dele) não encerra o conflito; só o dono digitando até o disco encerra.
#[test]
fn delivered_disk_text_does_not_close_a_pending_conflict() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "do disco");
    f.owner_save(with_text(&g, "n", "a minha"), &[("n", &hash("v1"))]);
    assert!(matches!(f.state("n"), NoteStatus::Conflict { .. }));
    // Um salvar atrasado com o texto do disco e a base do disco: fica o conflito.
    f.owner_save(with_text(&g, "n", "do disco"), &[("n", &hash("do disco"))]);
    assert!(
        matches!(f.state("n"), NoteStatus::Conflict { mine, .. } if mine == "a minha"),
        "a versão do dono não se perde"
    );
    // O dono digitando até o texto do disco: acabou.
    f.owner_save(with_text(&g, "n", "do disco"), &[("n", &hash("v1"))]);
    assert!(matches!(f.state("n"), NoteStatus::Disk { .. }));
}

/// Gate da tela, item 3: arquivo apagado com conflito pendente. O estado é
/// "sem arquivo" com a versão do dono, e "Gravar de novo" grava a dele.
#[test]
fn missing_file_with_pending_conflict_keeps_mine_and_rewrites_it() {
    let f = fx();
    let g = f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    f.write("plano.md", "do disco");
    f.owner_save(with_text(&g, "n", "a minha"), &[("n", &hash("v1"))]);
    f.take_events();
    std::fs::remove_file(f.notes().join("plano.md")).unwrap();
    f.rescan();
    assert!(matches!(
        &f.take_events()[..],
        [NoteEvent::Missing { mine: Some(m), .. }] if m == "a minha"
    ));
    assert_eq!(
        f.state("n"),
        NoteStatus::Missing {
            path: ".tyba/notas/plano.md".into(),
            mine: Some("a minha".into()),
        }
    );
    assert_eq!(f.saved_text("n"), "v1", "o banco fica no combinado");
    assert!(
        f.files.resolve("g", "n", false).is_err(),
        "sem disco para recarregar"
    );
    assert_eq!(f.files.rewrite("g", "n").unwrap(), ".tyba/notas/plano.md");
    assert_eq!(f.read("plano.md"), "a minha");
    assert_eq!(f.saved_text("n"), "a minha");
    assert!(matches!(f.state("n"), NoteStatus::Disk { .. }));
    f.rescan();
    assert!(f.take_events().is_empty());
}

fn temps(f: &Fx) -> Vec<String> {
    std::fs::read_dir(f.notes())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect()
}

/// Duas fases: a escrita do core que falha numa nota não deixa no disco o
/// que outra nota da mesma passada gravaria (texto, `.md` novo ou `mv`), e
/// só as temps saem.
#[test]
fn a_failing_note_leaves_no_other_note_written_on_disk() {
    let f = fx();
    f.owner_save(
        f.graph(vec![note("a", "Alfa", "a1"), note("b", "Beta", "b1")]),
        &[],
    );
    let before = f.saved();
    // O disco de Beta mudou e o watcher ainda não viu: Beta falha.
    f.write("beta.md", "fora");
    let mut agent = with_text(&with_text(&before, "a", "a2"), "b", "b2");
    agent.nodes[0].title = "Alfa Nova".into();
    agent.nodes.insert(1, note("c", "Gama", "c1"));
    assert!(f.core_save(&before, &mut agent).is_err());
    assert_eq!(f.read("alfa.md"), "a1", "texto de outra nota não gravado");
    assert!(!f.notes().join("alfa-nova.md").exists(), "sem mv");
    assert!(!f.notes().join("gama.md").exists(), "sem .md novo órfão");
    assert_eq!(f.read("beta.md"), "fora", "o disco do dono vence");
    assert!(temps(&f).is_empty(), "temps apagadas");
    assert_eq!(f.saved_text("a"), "a1", "banco não gravou");

    // Sem falha, tudo entra: gravação antes do mv, `.md` novo, banco.
    let before = f.saved();
    let mut agent = with_text(&before, "a", "a2");
    agent.nodes[0].title = "Alfa Nova".into();
    agent.nodes.push(note("c", "Gama", "c1"));
    f.core_save(&before, &mut agent).unwrap();
    assert!(!f.notes().join("alfa.md").exists());
    assert_eq!(f.read("alfa-nova.md"), "a2");
    assert_eq!(f.read("gama.md"), "c1");
    assert!(temps(&f).is_empty());
    assert_eq!(f.saved_text("a"), "a2");
}

fn link_of(f: &Fx, node: &str) -> Link {
    f.store
        .orbit_note_files("g")
        .unwrap()
        .into_iter()
        .find(|l| l.node_id == node)
        .unwrap()
}

/// Troca o arquivo por outro (inode novo), como um editor que grava por
/// temp + rename.
fn replace_outside(f: &Fx, file: &str, text: &str) {
    let tmp = f.notes().join(".fora");
    std::fs::write(&tmp, text).unwrap();
    std::fs::rename(&tmp, f.notes().join(file)).unwrap();
}

/// Fase 2 nota a nota: a troca de uma nota que falha (o arquivo mudou entre
/// preparar e trocar) vira erro só dela; a que trocou fica gravada e
/// vinculada, e o grafo do dono é salvo.
#[test]
fn a_swap_failing_in_phase_two_only_fails_its_own_note() {
    let f = Arc::new(fx());
    let g = f.owner_save(
        f.graph(vec![note("a", "Alfa", "a1"), note("b", "Beta", "b1")]),
        &[],
    );
    let f2 = Arc::clone(&f);
    *f.files.before_commit.lock() = Some(Box::new(move || replace_outside(&f2, "beta.md", "fora")));
    let saved = f.owner_save(with_text(&with_text(&g, "a", "a2"), "b", "b2"), &[]);
    assert_eq!(f.read("alfa.md"), "a2");
    assert_eq!(link_of(&f, "a").hash, hash("a2"), "a 1ª ficou vinculada");
    assert_eq!(note_text(&saved, "a").unwrap(), "a2");
    assert_eq!(f.read("beta.md"), "fora", "o disco do dono vence");
    assert_eq!(
        link_of(&f, "b").hash,
        hash("b1"),
        "vínculo da 2ª é o de antes"
    );
    assert_eq!(f.saved_text("b"), "b2", "o texto do dono fica no banco");
    assert!(matches!(f.state("b"), NoteStatus::Error { .. }));
    assert!(temps(&f).is_empty());
    f.take_events();
    f.rescan();
    assert!(
        matches!(f.state("b"), NoteStatus::Conflict { .. }),
        "o arquivo voltou: conflito"
    );
    assert_eq!(f.read("alfa.md"), "a2");
}

/// Idem para o `mv`: o 2º falha (o nome novo apareceu no meio) depois do 1º
/// feito; o 1º fica vinculado no nome novo, o 2º no antigo.
#[test]
fn a_rename_failing_in_phase_two_keeps_the_done_one_linked() {
    let f = Arc::new(fx());
    let mut g = f.owner_save(
        f.graph(vec![note("a", "Alfa", "a1"), note("b", "Beta", "b1")]),
        &[],
    );
    g.nodes[0].title = "Alfa Nova".into();
    g.nodes[1].title = "Beta Nova".into();
    let f2 = Arc::clone(&f);
    *f.files.before_commit.lock() = Some(Box::new(move || f2.write("beta-nova.md", "de outro")));
    f.owner_save(g, &[]);
    assert_eq!(f.read("alfa-nova.md"), "a1");
    assert!(!f.notes().join("alfa.md").exists());
    assert_eq!(link_of(&f, "a").file, "alfa-nova.md");
    assert_eq!(f.read("beta.md"), "b1");
    assert_eq!(f.read("beta-nova.md"), "de outro", "não sobrescreveu");
    assert_eq!(link_of(&f, "b").file, "beta.md");
    assert!(matches!(f.state("b"), NoteStatus::Error { .. }));
    assert_eq!(f.saved().nodes[1].title, "Beta Nova", "o grafo salvou");
    assert!(temps(&f).is_empty());
}

/// O `.md` que some e volta igual avisa a tela (changed), que sai do "sem
/// arquivo" sem esperar reler.
#[test]
fn a_file_that_comes_back_unchanged_emits_changed() {
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "igual")]), &[]);
    std::fs::remove_file(f.notes().join("plano.md")).unwrap();
    f.rescan();
    assert!(matches!(&f.take_events()[..], [NoteEvent::Missing { .. }]));
    f.write("plano.md", "igual");
    f.rescan();
    assert!(
        matches!(&f.take_events()[..], [NoteEvent::Changed { node_id, markdown, .. }] if node_id == "n" && markdown == "igual")
    );
    assert!(!f.files.is_missing("g", "n"));
    f.rescan();
    assert!(f.take_events().is_empty(), "um aviso só");
}

/// Erro de nota que chega à tela é `AppError` em JSON (o front traduz pelo
/// código); quem não é tela (o agente) recebe a frase em pt-BR.
#[test]
fn note_errors_reach_the_screen_as_codes_and_the_agent_as_text() {
    let e = ui_err("too_big", "a nota passa de 1 KiB".into(), &[("kib", "1")]);
    let v: serde_json::Value = serde_json::from_str(&e).unwrap();
    assert_eq!(v["code"], "orbit_note.too_big");
    assert_eq!(v["params"]["kib"], "1");
    assert_eq!(plain(&e), "a nota passa de 1 KiB");
    assert_eq!(plain("texto solto"), "texto solto");
    let d: serde_json::Value = serde_json::from_str(&to_ui("de fora".into())).unwrap();
    assert_eq!(d["code"], "orbit_note.detail");
    assert_eq!(to_ui(e.clone()), e);

    // A recusa ao agente é frase, não JSON.
    let f = fx();
    f.owner_save(f.graph(vec![note("n", "Plano", "v1")]), &[]);
    let before = f.saved();
    f.write("plano.md", "fora");
    let mut agent = with_text(&before, "n", "do agente");
    let err = f.core_save(&before, &mut agent).unwrap_err();
    assert!(!err.starts_with('{'), "{err}");
}

/// Todo código de erro de nota tem tradução em pt-BR e em inglês.
#[test]
fn every_note_error_code_is_translated() {
    let src = include_str!("../note_file.rs");
    let i18n = include_str!("../../../../src/i18n/index.ts");
    let codes: Vec<&str> = src
        .split("ui_err(")
        .skip(1)
        .filter_map(|rest| rest.trim_start().strip_prefix('"'))
        .filter_map(|rest| rest.split('"').next())
        .collect();
    assert!(codes.len() > 15, "{codes:?}");
    for code in codes {
        let key = format!("\"error.orbit_note.{code}\"");
        assert_eq!(i18n.matches(&key).count(), 2, "{key} em pt-BR e en");
    }
}
