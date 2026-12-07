//! Moldes (partituras): uma seleção de nós guardada para reaplicar em
//! qualquer grafo desta máquina.
//!
//! O molde leva os nós como estão (nota com o texto, cadeado, prompt,
//! comando) e as ligações entre eles; a ligação para fora da seleção cai.
//! Nenhum caminho absoluto entra: a pasta de cada nó vira relativa à pasta do
//! grafo de origem (`Graph::dir`) e, ao aplicar, volta a ser absoluta sob a
//! pasta do grafo de destino. Nó com pasta fora da do grafo é recusado — o
//! molde nunca leva um agente para um lugar que o dono não escolheu.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use super::{file_outside_dir, title_problem, Edge, Graph, Node, Position};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TemplateError {
    #[error("molde sem nome")]
    EmptyName,
    #[error("nome do molde: {0}")]
    InvalidName(String),
    #[error("selecione ao menos um nó para o molde")]
    EmptySelection,
    #[error("nó selecionado não existe no grafo: {0}")]
    UnknownNode(String),
    #[error("o grafo ainda não foi confirmado: confirme a importação antes de guardar um molde")]
    NotConsented,
    #[error("o grafo não tem pasta padrão: escolha uma antes de usar molde")]
    NoGraphDir,
    #[error("nó \"{0}\": a pasta fica fora da pasta do grafo e o molde não leva caminho absoluto")]
    DirOutsideGraph(String),
}

/// O molde guardado: nós com pasta relativa e posição relativa ao canto de
/// cima à esquerda da seleção, e as ligações entre eles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub edges: Vec<Edge>,
}

/// Nome do molde: uma linha só, mesmo teto do título do nó.
pub fn validate_name(name: &str) -> Result<(), TemplateError> {
    if name.trim().is_empty() {
        return Err(TemplateError::EmptyName);
    }
    match title_problem(name) {
        Some(reason) => Err(TemplateError::InvalidName(reason)),
        None => Ok(()),
    }
}

fn title_or_id(node: &Node) -> String {
    if node.title.trim().is_empty() {
        node.id.clone()
    } else {
        node.title.trim().to_string()
    }
}

/// `dir` relativo a `base`, com `/` como separador; `""` é a própria `base`.
/// Fora de `base` (ou com `..`) é `None`.
fn relative_dir(base: &str, dir: &str) -> Option<String> {
    let rel = Path::new(dir).strip_prefix(Path::new(base)).ok()?;
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(p) => parts.push(p.to_str()?.to_string()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

/// Monta o molde a partir dos nós `ids` do grafo. Só a pasta muda (fica
/// relativa); ligação com uma ponta fora da seleção cai.
pub fn from_selection(
    graph: &Graph,
    ids: &[String],
    id: String,
    name: &str,
) -> Result<Template, TemplateError> {
    validate_name(name)?;
    if ids.is_empty() {
        return Err(TemplateError::EmptySelection);
    }
    let selected: HashSet<&str> = ids.iter().map(String::as_str).collect();
    for id in &selected {
        if !graph.nodes.iter().any(|n| n.id == *id) {
            return Err(TemplateError::UnknownNode(id.to_string()));
        }
    }
    let mut sub = graph.clone();
    sub.nodes.retain(|n| selected.contains(n.id.as_str()));
    super::export::pin_dirs(&mut sub);

    let min_x = sub
        .nodes
        .iter()
        .map(|n| n.position.x)
        .fold(f64::INFINITY, f64::min);
    let min_y = sub
        .nodes
        .iter()
        .map(|n| n.position.y)
        .fold(f64::INFINITY, f64::min);
    for node in sub.nodes.iter_mut() {
        node.position.x -= min_x;
        node.position.y -= min_y;
        let title = title_or_id(node);
        if let Some(dir) = node.kind.dir_mut() {
            if graph.dir.trim().is_empty() {
                return Err(TemplateError::NoGraphDir);
            }
            *dir = relative_dir(&graph.dir, dir).ok_or(TemplateError::DirOutsideGraph(title))?;
        }
    }
    let edges = graph
        .edges
        .iter()
        .filter(|e| selected.contains(e.from.as_str()) && selected.contains(e.to.as_str()))
        .cloned()
        .collect();
    Ok(Template {
        id,
        name: name.trim().to_string(),
        nodes: sub.nodes,
        edges,
    })
}

/// Aplica o molde no grafo: nós e ligações com ids novos (`new_id`), posição
/// deslocada para `at` e pasta absoluta sob a pasta do grafo. Devolve os ids
/// dos nós novos. Quem chama valida o grafo antes de gravar.
pub fn apply(
    template: &Template,
    graph: &mut Graph,
    at: Position,
    mut new_id: impl FnMut() -> String,
) -> Result<Vec<String>, TemplateError> {
    let mut taken: HashSet<String> = graph
        .nodes
        .iter()
        .map(|n| n.id.clone())
        .chain(graph.edges.iter().map(|e| e.id.clone()))
        .collect();
    let mut fresh = || loop {
        let id = new_id();
        if taken.insert(id.clone()) {
            break id;
        }
    };
    let mut ids: HashMap<&str, String> = HashMap::new();
    let mut nodes = Vec::with_capacity(template.nodes.len());
    for original in &template.nodes {
        let mut node = original.clone();
        let title = title_or_id(&node);
        if let Some(dir) = node.kind.dir_mut() {
            // O molde vem do banco: a régua vale de novo aqui.
            if !dir.is_empty() && file_outside_dir(dir) {
                return Err(TemplateError::DirOutsideGraph(title));
            }
            if graph.dir.trim().is_empty() {
                return Err(TemplateError::NoGraphDir);
            }
            *dir = if dir.is_empty() {
                graph.dir.clone()
            } else {
                Path::new(&graph.dir)
                    .join(&*dir)
                    .to_string_lossy()
                    .into_owned()
            };
        }
        let id = fresh();
        ids.insert(original.id.as_str(), id.clone());
        node.id = id;
        node.position.x += at.x;
        node.position.y += at.y;
        nodes.push(node);
    }
    let mut edges = Vec::with_capacity(template.edges.len());
    for edge in &template.edges {
        let (Some(from), Some(to)) = (ids.get(edge.from.as_str()), ids.get(edge.to.as_str()))
        else {
            continue;
        };
        edges.push(Edge {
            id: fresh(),
            from: from.clone(),
            to: to.clone(),
            kind: edge.kind,
        });
    }
    let created = nodes.iter().map(|n| n.id.clone()).collect();
    graph.nodes.extend(nodes);
    graph.edges.extend(edges);
    Ok(created)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::orbit::{validate_graph, EdgeKind, NodeKind, OutputKind, Runner, Size};

    fn node(id: &str, x: f64, y: f64, kind: NodeKind) -> Node {
        Node {
            id: id.into(),
            title: format!("nó {id}"),
            kind,
            position: Position { x, y },
            size: Size { w: 320.0, h: 200.0 },
        }
    }

    fn agent(dir: &str) -> NodeKind {
        NodeKind::Agent {
            runner: Runner::Claude,
            role: "revisor".into(),
            prompt: "revise o diff".into(),
            dir: dir.into(),
            no_create: false,
        }
    }

    fn process(dir: &str) -> NodeKind {
        NodeKind::Process {
            command: "cargo test".into(),
            output: OutputKind::Log,
            file: None,
            dir: dir.into(),
        }
    }

    fn edge(id: &str, from: &str, to: &str, kind: EdgeKind) -> Edge {
        Edge {
            id: id.into(),
            from: from.into(),
            to: to.into(),
            kind,
        }
    }

    /// Grafo sintético: agente → processo, nota de memória do agente e um
    /// processo de fora da seleção ligado ao agente.
    fn sample() -> Graph {
        Graph {
            id: "g-1".into(),
            name: "origem".into(),
            dir: "/tmp/origem".into(),
            secrets: Default::default(),
            nodes: vec![
                node("a", 100.0, 50.0, agent("")),
                node("p", 400.0, 80.0, process("/tmp/origem/crates/core")),
                node(
                    "n",
                    120.0,
                    300.0,
                    NodeKind::Note {
                        markdown: "# plano\n\n- passo".into(),
                        locked: true,
                    },
                ),
                node("x", 900.0, 900.0, process("/tmp/origem")),
            ],
            edges: vec![
                edge("e1", "a", "p", EdgeKind::Diff),
                edge("e2", "a", "n", EdgeKind::Memory),
                edge("e3", "a", "x", EdgeKind::Diff),
            ],
            variables: BTreeMap::new(),
        }
    }

    fn sel(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    fn counter() -> impl FnMut() -> String {
        let mut n = 0;
        move || {
            n += 1;
            format!("novo-{n}")
        }
    }

    fn dir_of(node: &Node) -> &str {
        node.kind.dir().unwrap()
    }

    #[test]
    fn dirs_become_relative_to_the_graph_dir() {
        let t = from_selection(&sample(), &sel(&["a", "p", "n"]), "t-1".into(), "revisão").unwrap();
        let by_id = |id: &str| t.nodes.iter().find(|n| n.id == id).unwrap();
        // Herdava a pasta do grafo: vira a própria base.
        assert_eq!(dir_of(by_id("a")), "");
        assert_eq!(dir_of(by_id("p")), "crates/core");
        // Nenhum caminho absoluto no corpo guardado.
        let body = serde_json::to_string(&t).unwrap();
        assert!(!body.contains("/tmp/origem"), "{body}");
        // A nota vai com o texto e o cadeado.
        assert_eq!(
            by_id("n").kind,
            NodeKind::Note {
                markdown: "# plano\n\n- passo".into(),
                locked: true
            }
        );
    }

    #[test]
    fn dir_outside_the_graph_dir_is_refused() {
        let mut g = sample();
        g.nodes[1].kind = process("/tmp/outro-repo");
        let err = from_selection(&g, &sel(&["a", "p"]), "t-1".into(), "x").unwrap_err();
        assert_eq!(err, TemplateError::DirOutsideGraph("nó p".into()));
        // Prefixo de texto não é pasta de dentro.
        g.nodes[1].kind = process("/tmp/origem-2");
        assert!(from_selection(&g, &sel(&["p"]), "t-1".into(), "x").is_err());
        // `..` que sai da pasta também não.
        g.nodes[1].kind = process("/tmp/origem/../etc");
        assert!(from_selection(&g, &sel(&["p"]), "t-1".into(), "x").is_err());
    }

    #[test]
    fn graph_without_dir_cannot_make_a_template_of_executable_nodes() {
        let mut g = sample();
        g.dir.clear();
        let err = from_selection(&g, &sel(&["p"]), "t-1".into(), "x").unwrap_err();
        assert_eq!(err, TemplateError::NoGraphDir);
        // Só nota: não tem pasta a guardar.
        assert!(from_selection(&g, &sel(&["n"]), "t-1".into(), "x").is_ok());
    }

    #[test]
    fn edges_crossing_the_selection_border_are_dropped() {
        let t = from_selection(&sample(), &sel(&["a", "p", "n"]), "t-1".into(), "x").unwrap();
        let ids: Vec<&str> = t.edges.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["e1", "e2"]);
        assert!(t.nodes.iter().all(|n| n.id != "x"));
    }

    #[test]
    fn positions_are_relative_to_the_selection_corner() {
        let t = from_selection(&sample(), &sel(&["a", "p", "n"]), "t-1".into(), "x").unwrap();
        let pos: Vec<(f64, f64)> = t
            .nodes
            .iter()
            .map(|n| (n.position.x, n.position.y))
            .collect();
        assert_eq!(pos, [(0.0, 0.0), (300.0, 30.0), (20.0, 250.0)]);
    }

    #[test]
    fn selection_and_name_are_checked() {
        let g = sample();
        assert_eq!(
            from_selection(&g, &[], "t".into(), "x").unwrap_err(),
            TemplateError::EmptySelection
        );
        assert_eq!(
            from_selection(&g, &sel(&["zz"]), "t".into(), "x").unwrap_err(),
            TemplateError::UnknownNode("zz".into())
        );
        assert_eq!(
            from_selection(&g, &sel(&["a"]), "t".into(), "  ").unwrap_err(),
            TemplateError::EmptyName
        );
        assert!(matches!(
            from_selection(&g, &sel(&["a"]), "t".into(), "a\nb"),
            Err(TemplateError::InvalidName(_))
        ));
    }

    fn target() -> Graph {
        Graph {
            id: "g-2".into(),
            name: "destino".into(),
            dir: "/tmp/destino".into(),
            secrets: Default::default(),
            nodes: vec![node("a", 0.0, 0.0, agent(""))],
            edges: Vec::new(),
            variables: BTreeMap::new(),
        }
    }

    #[test]
    fn apply_creates_new_ids_under_the_target_dir_at_the_point() {
        let t = from_selection(&sample(), &sel(&["a", "p", "n"]), "t-1".into(), "x").unwrap();
        let mut g = target();
        let created = apply(
            &t,
            &mut g,
            Position {
                x: 1000.0,
                y: 500.0,
            },
            counter(),
        )
        .unwrap();
        assert_eq!(created, ["novo-1", "novo-2", "novo-3"]);
        let by_id = |id: &str| g.nodes.iter().find(|n| n.id == id).unwrap().clone();
        assert_eq!(dir_of(&by_id("novo-1")), "/tmp/destino");
        assert_eq!(
            Path::new(dir_of(&by_id("novo-2"))),
            Path::new("/tmp/destino/crates/core")
        );
        assert_eq!(
            by_id("novo-2").position,
            Position {
                x: 1300.0,
                y: 530.0
            }
        );
        // Ligações refeitas entre os nós novos, com id novo.
        let edges: Vec<(&str, &str, &str)> = g
            .edges
            .iter()
            .map(|e| (e.id.as_str(), e.from.as_str(), e.to.as_str()))
            .collect();
        assert_eq!(
            edges,
            [
                ("novo-4", "novo-1", "novo-2"),
                ("novo-5", "novo-1", "novo-3")
            ]
        );
        validate_graph(&g, &[]).unwrap();
    }

    #[test]
    fn applying_twice_does_not_collide() {
        let t = from_selection(&sample(), &sel(&["a", "p", "n"]), "t-1".into(), "x").unwrap();
        let mut g = target();
        let mut ids = counter();
        let first = apply(&t, &mut g, Position { x: 0.0, y: 0.0 }, &mut ids).unwrap();
        let second = apply(&t, &mut g, Position { x: 0.0, y: 400.0 }, &mut ids).unwrap();
        assert!(first.iter().all(|id| !second.contains(id)));
        assert_eq!(g.nodes.len(), 7);
        assert_eq!(g.edges.len(), 4);
        validate_graph(&g, &[]).unwrap();
    }

    #[test]
    fn apply_skips_ids_already_in_the_graph() {
        let t = from_selection(&sample(), &sel(&["n"]), "t-1".into(), "x").unwrap();
        let mut g = target();
        let mut ids = ["a".to_string(), "b".to_string()].into_iter();
        let created = apply(&t, &mut g, Position { x: 0.0, y: 0.0 }, || {
            ids.next().unwrap()
        })
        .unwrap();
        assert_eq!(created, ["b"]);
    }

    #[test]
    fn apply_refuses_absolute_or_escaping_dirs_from_the_store() {
        let mut t = from_selection(&sample(), &sel(&["p"]), "t-1".into(), "x").unwrap();
        for bad in ["/etc", "../fora", "a/../../fora"] {
            *t.nodes[0].kind.dir_mut().unwrap() = bad.into();
            let err = apply(&t, &mut target(), Position { x: 0.0, y: 0.0 }, counter());
            assert_eq!(
                err,
                Err(TemplateError::DirOutsideGraph("nó p".into())),
                "{bad}"
            );
        }
    }

    #[test]
    fn apply_needs_a_target_dir_for_executable_nodes() {
        let t = from_selection(&sample(), &sel(&["p"]), "t-1".into(), "x").unwrap();
        let mut g = target();
        g.dir.clear();
        let err = apply(&t, &mut g, Position { x: 0.0, y: 0.0 }, counter());
        assert_eq!(err, Err(TemplateError::NoGraphDir));
    }
}
