//! Moldes (partituras): uma seleção de nós guardada para reaplicar em
//! qualquer grafo desta máquina.
//!
//! O molde leva os nós como estão (nota com o texto, cadeado, prompt,
//! comando) e as ligações entre eles; a ligação para fora da seleção cai.
//! Nenhum caminho absoluto entra: a pasta de cada nó vira relativa à pasta do
//! grafo de origem (`Graph::dir`) e, ao aplicar, volta a ser absoluta sob a
//! pasta do grafo de destino. Nó com pasta fora da do grafo é recusado — o
//! molde nunca leva um agente para um lugar que o dono não escolheu.
//!
//! Leva também as variáveis que os nós usam (`{{nome}}` no prompt, no
//! comando ou no script); a secreta vai só com o nome, valor vazio. Nó de
//! Serviço perde os ids passageiros (sessão, túnel, contêiner) e fica com o
//! que identifica o serviço de forma estável.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use super::group::Group;
use super::{
    file_outside_dir, title_problem, Edge, Graph, Integration, Node, NodeKind, Position, Role,
    ServiceSource,
};

/// A biblioteca de moldes mudou (guardar, renomear, apagar, papel renomeado):
/// toda janela com a gaveta relê a lista.
pub const EVENT_TEMPLATES_CHANGED: &str = "orbit://templates-changed";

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
    #[error("posição inválida no canvas")]
    InvalidPosition,
    #[error("já existe um molde chamado \"{0}\"")]
    NameTaken(String),
}

/// O molde guardado: nós com pasta relativa e posição relativa ao canto de
/// cima à esquerda da seleção, as ligações entre eles e as variáveis que
/// eles usam (secreta sem valor).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub edges: Vec<Edge>,
    /// Grupos (B3) com todos os membros na seleção; as ligações deles
    /// entram como no grafo, na forma do grupo.
    #[serde(default)]
    pub groups: Vec<Group>,
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    /// Nomes de `variables` secretos: o valor fica vazio aqui sempre.
    #[serde(default)]
    pub secrets: BTreeSet<String>,
}

impl Template {
    /// Troca o nome do papel nos agentes do molde. Devolve quantos mudaram.
    pub fn rename_role(&mut self, from: &str, to: &str) -> usize {
        super::rename_role_in_nodes(&mut self.nodes, from, to)
    }

    /// O molde tem nó desta integração.
    pub fn uses_integration(&self, integration: &str) -> bool {
        self.nodes.iter().any(|n| {
            matches!(&n.kind, NodeKind::Integration { integration_id, .. }
                if integration_id == integration)
        })
    }

    /// Zera o valor das secretas: o que vai ao banco.
    pub fn strip_secrets(&mut self) {
        for name in &self.secrets {
            if let Some(value) = self.variables.get_mut(name) {
                value.clear();
            }
        }
    }
}

/// Tira do nó de Serviço os ids que só valem para a sessão, o túnel ou o
/// contêiner de agora; fica o nome e o serviço do compose, o host e a porta.
fn clear_live_ids(kind: &mut NodeKind) {
    let NodeKind::Service { source } = kind else {
        return;
    };
    match source {
        ServiceSource::Container { container_id, .. } => container_id.clear(),
        ServiceSource::Port { session_id, .. } => *session_id = None,
        ServiceSource::Tunnel {
            session_id,
            tunnel_id,
            ..
        } => {
            session_id.clear();
            tunnel_id.clear();
        }
    }
}

/// As variáveis do grafo que os nós usam por `{{nome}}` no texto que rodam
/// e nas instruções do papel do agente (o ▶ as renderiza com as mesmas
/// variáveis).
fn used_variables(
    nodes: &[Node],
    integrations: &[Integration],
    roles: &[Role],
) -> BTreeSet<String> {
    nodes
        .iter()
        .flat_map(|node| {
            let integration = match &node.kind {
                NodeKind::Integration { integration_id, .. } => {
                    integrations.iter().find(|i| &i.id == integration_id)
                }
                _ => None,
            };
            let instructions = match &node.kind {
                NodeKind::Agent { role, .. } if !role.trim().is_empty() => roles
                    .iter()
                    .find(|r| r.name == role.trim())
                    .map(|r| r.instructions.as_str()),
                _ => None,
            };
            [super::run::run_text(node, integration), instructions]
        })
        .flatten()
        .flat_map(crate::snippet::placeholders)
        .map(|p| p.name)
        .collect()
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

/// Nome repetido é recusado: na paleta e na gaveta dois iguais não se
/// distinguem. `except` é o próprio molde (renomear para o mesmo nome).
pub fn check_name_free(
    templates: &[Template],
    name: &str,
    except: Option<&str>,
) -> Result<(), TemplateError> {
    // Maiúscula e minúscula não contam: "Revisão" e "revisão" são o mesmo nome.
    let name = name.trim();
    let key = name.to_lowercase();
    if templates
        .iter()
        .any(|t| t.name.trim().to_lowercase() == key && Some(t.id.as_str()) != except)
    {
        return Err(TemplateError::NameTaken(name.to_string()));
    }
    Ok(())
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
    integrations: &[Integration],
    roles: &[Role],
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
    // ±inf vira `null` no JSON e o molde não se lê mais.
    if sub
        .nodes
        .iter()
        .any(|n| !n.position.x.is_finite() || !n.position.y.is_finite())
    {
        return Err(TemplateError::InvalidPosition);
    }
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
        clear_live_ids(&mut node.kind);
        let title = title_or_id(node);
        if let Some(dir) = node.kind.dir_mut() {
            if graph.dir.trim().is_empty() {
                return Err(TemplateError::NoGraphDir);
            }
            *dir = relative_dir(&graph.dir, dir).ok_or(TemplateError::DirOutsideGraph(title))?;
        }
    }
    // Grupo só entra com todos os membros na seleção; a ligação do grupo
    // vale como a de um nó selecionado.
    let groups: Vec<Group> = graph
        .groups
        .iter()
        .filter(|g| g.members.iter().all(|m| selected.contains(m.as_str())))
        .cloned()
        .collect();
    let ends: HashSet<&str> = selected
        .iter()
        .copied()
        .chain(groups.iter().map(|g| g.id.as_str()))
        .collect();
    let edges = graph
        .edges
        .iter()
        .filter(|e| ends.contains(e.from.as_str()) && ends.contains(e.to.as_str()))
        .cloned()
        .collect();
    let used = used_variables(&sub.nodes, integrations, roles);
    let variables = graph
        .variables
        .iter()
        .filter(|(k, _)| used.contains(*k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let secrets = graph
        .secrets
        .iter()
        .filter(|k| used.contains(*k))
        .cloned()
        .collect();
    let mut template = Template {
        id,
        name: name.trim().to_string(),
        nodes: sub.nodes,
        edges,
        groups,
        variables,
        secrets,
    };
    template.strip_secrets();
    Ok(template)
}

/// O que o aplicar mudou nas variáveis do grafo (o aviso da tela e o ⌘Z).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedVariables {
    /// Entraram com o valor do molde.
    pub created: Vec<String>,
    /// Secretas que entraram só com o nome: falta o dono pôr o valor.
    pub secret_empty: Vec<String>,
    /// O grafo já tinha: ficaram como estavam.
    pub existing: Vec<String>,
}

/// Resultado do aplicar: os ids dos nós novos e as variáveis.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub node_ids: Vec<String>,
    pub variables: AppliedVariables,
}

/// Aplica o molde no grafo: nós e ligações com ids novos (`new_id`), posição
/// deslocada para `at` e pasta absoluta sob a pasta do grafo. Devolve os ids
/// dos nós novos e o que mudou nas variáveis. Variável do molde que o grafo
/// não tem entra (a secreta vazia e marcada secreta); a que ele já tem fica
/// como está. Quem chama valida o grafo antes de gravar.
pub fn apply(
    template: &Template,
    graph: &mut Graph,
    at: Position,
    mut new_id: impl FnMut() -> String,
) -> Result<Applied, TemplateError> {
    let finite = |p: &Position| p.x.is_finite() && p.y.is_finite();
    if !finite(&at) {
        return Err(TemplateError::InvalidPosition);
    }
    let mut taken: HashSet<String> = graph
        .nodes
        .iter()
        .map(|n| n.id.clone())
        .chain(graph.edges.iter().map(|e| e.id.clone()))
        .chain(graph.groups.iter().map(|g| g.id.clone()))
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
        if !finite(&node.position) {
            return Err(TemplateError::InvalidPosition);
        }
        nodes.push(node);
    }
    let mut groups = Vec::with_capacity(template.groups.len());
    for group in &template.groups {
        let members: Vec<String> = group
            .members
            .iter()
            .filter_map(|m| ids.get(m.as_str()).cloned())
            .collect();
        if members.is_empty() {
            continue;
        }
        let id = fresh();
        ids.insert(group.id.as_str(), id.clone());
        groups.push(Group {
            id,
            name: group.name.clone(),
            members,
        });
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
    let mut variables = AppliedVariables::default();
    for (name, value) in &template.variables {
        if graph.variables.contains_key(name) {
            variables.existing.push(name.clone());
            continue;
        }
        let secret = template.secrets.contains(name);
        let value = if secret { String::new() } else { value.clone() };
        graph.variables.insert(name.clone(), value);
        if secret {
            graph.secrets.insert(name.clone());
            variables.secret_empty.push(name.clone());
        } else {
            variables.created.push(name.clone());
        }
    }
    let node_ids = nodes.iter().map(|n| n.id.clone()).collect();
    graph.nodes.extend(nodes);
    graph.edges.extend(edges);
    graph.groups.extend(groups);
    Ok(Applied {
        node_ids,
        variables,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// A tela escuta o mesmo nome de evento que o core emite.
    #[test]
    fn the_screen_listens_to_the_templates_changed_event() {
        let src = include_str!("../../../src/lib/orbitTemplate.ts");
        assert!(src.contains(&format!("\"{EVENT_TEMPLATES_CHANGED}\"")));
    }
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
            groups: Vec::new(),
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
        let t = from_selection(
            &sample(),
            &[],
            &[],
            &sel(&["a", "p", "n"]),
            "t-1".into(),
            "revisão",
        )
        .unwrap();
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
        let err = from_selection(&g, &[], &[], &sel(&["a", "p"]), "t-1".into(), "x").unwrap_err();
        assert_eq!(err, TemplateError::DirOutsideGraph("nó p".into()));
        // Prefixo de texto não é pasta de dentro.
        g.nodes[1].kind = process("/tmp/origem-2");
        assert!(from_selection(&g, &[], &[], &sel(&["p"]), "t-1".into(), "x").is_err());
        // `..` que sai da pasta também não.
        g.nodes[1].kind = process("/tmp/origem/../etc");
        assert!(from_selection(&g, &[], &[], &sel(&["p"]), "t-1".into(), "x").is_err());
    }

    #[test]
    fn graph_without_dir_cannot_make_a_template_of_executable_nodes() {
        let mut g = sample();
        g.dir.clear();
        let err = from_selection(&g, &[], &[], &sel(&["p"]), "t-1".into(), "x").unwrap_err();
        assert_eq!(err, TemplateError::NoGraphDir);
        // Só nota: não tem pasta a guardar.
        assert!(from_selection(&g, &[], &[], &sel(&["n"]), "t-1".into(), "x").is_ok());
    }

    #[test]
    fn edges_crossing_the_selection_border_are_dropped() {
        let t = from_selection(
            &sample(),
            &[],
            &[],
            &sel(&["a", "p", "n"]),
            "t-1".into(),
            "x",
        )
        .unwrap();
        let ids: Vec<&str> = t.edges.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["e1", "e2"]);
        assert!(t.nodes.iter().all(|n| n.id != "x"));
    }

    #[test]
    fn positions_are_relative_to_the_selection_corner() {
        let t = from_selection(
            &sample(),
            &[],
            &[],
            &sel(&["a", "p", "n"]),
            "t-1".into(),
            "x",
        )
        .unwrap();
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
            from_selection(&g, &[], &[], &[], "t".into(), "x").unwrap_err(),
            TemplateError::EmptySelection
        );
        assert_eq!(
            from_selection(&g, &[], &[], &sel(&["zz"]), "t".into(), "x").unwrap_err(),
            TemplateError::UnknownNode("zz".into())
        );
        assert_eq!(
            from_selection(&g, &[], &[], &sel(&["a"]), "t".into(), "  ").unwrap_err(),
            TemplateError::EmptyName
        );
        assert!(matches!(
            from_selection(&g, &[], &[], &sel(&["a"]), "t".into(), "a\nb"),
            Err(TemplateError::InvalidName(_))
        ));
    }

    fn target() -> Graph {
        Graph {
            groups: Vec::new(),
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
        let t = from_selection(
            &sample(),
            &[],
            &[],
            &sel(&["a", "p", "n"]),
            "t-1".into(),
            "x",
        )
        .unwrap();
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
        assert_eq!(created.node_ids, ["novo-1", "novo-2", "novo-3"]);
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

    /// B3: o grupo entra no molde só com todos os membros na seleção, com a
    /// ligação na forma do grupo; ao aplicar, grupo, membros e ligação ganham
    /// ids novos e o grafo valida.
    #[test]
    fn a_group_goes_into_the_template_only_whole() {
        let mut g = sample();
        g.nodes.push(node("b", 100.0, 200.0, agent("")));
        g.groups.push(Group {
            id: "grp".into(),
            name: "Revisão em banda".into(),
            members: vec!["a".into(), "b".into()],
        });
        g.edges.push(edge("e4", "n", "grp", EdgeKind::Context));
        validate_graph(&g, &[]).unwrap();

        // Sem o b, o grupo e a ligação dele ficam de fora.
        let t = from_selection(&g, &[], &[], &sel(&["a", "n"]), "t-1".into(), "x").unwrap();
        assert!(t.groups.is_empty());
        assert!(!t.edges.iter().any(|e| e.id == "e4"));

        let t = from_selection(&g, &[], &[], &sel(&["a", "b", "n"]), "t-2".into(), "x").unwrap();
        assert_eq!(t.groups.len(), 1);
        assert!(t.edges.iter().any(|e| e.id == "e4" && e.to == "grp"));
        // O molde gravado volta igual (o banco guarda em JSON).
        let back: Template = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
        assert_eq!(back, t);

        let mut dest = target();
        apply(&t, &mut dest, Position { x: 0.0, y: 0.0 }, counter()).unwrap();
        assert_eq!(dest.groups.len(), 1);
        let grp = &dest.groups[0];
        assert_ne!(grp.id, "grp");
        let title = |id: &str| {
            dest.nodes
                .iter()
                .find(|n| n.id == id)
                .unwrap()
                .title
                .clone()
        };
        assert_eq!(
            grp.members.iter().map(|m| title(m)).collect::<Vec<_>>(),
            ["nó a", "nó b"]
        );
        assert!(dest
            .edges
            .iter()
            .any(|e| e.to == grp.id && title(&e.from) == "nó n"));
        validate_graph(&dest, &[]).unwrap();

        // Molde de antes dos grupos abre sem eles.
        let old: Template =
            serde_json::from_str(r#"{"id":"t","name":"velho","nodes":[],"edges":[]}"#).unwrap();
        assert!(old.groups.is_empty());
    }

    #[test]
    fn applying_twice_does_not_collide() {
        let t = from_selection(
            &sample(),
            &[],
            &[],
            &sel(&["a", "p", "n"]),
            "t-1".into(),
            "x",
        )
        .unwrap();
        let mut g = target();
        let mut ids = counter();
        let first = apply(&t, &mut g, Position { x: 0.0, y: 0.0 }, &mut ids).unwrap();
        let second = apply(&t, &mut g, Position { x: 0.0, y: 400.0 }, &mut ids).unwrap();
        assert!(first
            .node_ids
            .iter()
            .all(|id| !second.node_ids.contains(id)));
        assert_eq!(g.nodes.len(), 7);
        assert_eq!(g.edges.len(), 4);
        validate_graph(&g, &[]).unwrap();
    }

    #[test]
    fn apply_skips_ids_already_in_the_graph() {
        let t = from_selection(&sample(), &[], &[], &sel(&["n"]), "t-1".into(), "x").unwrap();
        let mut g = target();
        let mut ids = ["a".to_string(), "b".to_string()].into_iter();
        let created = apply(&t, &mut g, Position { x: 0.0, y: 0.0 }, || {
            ids.next().unwrap()
        })
        .unwrap();
        assert_eq!(created.node_ids, ["b"]);
    }

    #[test]
    fn apply_refuses_absolute_or_escaping_dirs_from_the_store() {
        let mut t = from_selection(&sample(), &[], &[], &sel(&["p"]), "t-1".into(), "x").unwrap();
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

    /// Grafo com variável usada no prompt, secreta usada no comando, uma
    /// usada só pelo script da integração e uma que ninguém da seleção usa.
    fn with_variables() -> (Graph, Vec<Integration>) {
        let mut g = sample();
        if let NodeKind::Agent { prompt, .. } = &mut g.nodes[0].kind {
            *prompt = "revise contra {{alvo}}".into();
        }
        g.nodes[1].kind = NodeKind::Process {
            command: "deploy --token {{token}} {{alvo}}".into(),
            output: OutputKind::Log,
            file: None,
            dir: "/tmp/origem".into(),
        };
        g.nodes.push(node(
            "i",
            0.0,
            0.0,
            NodeKind::Integration {
                integration_id: "i-1".into(),
                dir: String::new(),
            },
        ));
        for (k, v) in [
            ("alvo", "main"),
            ("token", "valor-secreto-sintetico"),
            ("escopo", "api"),
            ("sobra", "1"),
        ] {
            g.variables.insert(k.into(), v.into());
        }
        g.secrets.insert("token".into());
        let integration = Integration {
            id: "i-1".into(),
            name: "avisar".into(),
            script: "echo {{escopo}}".into(),
            trigger: crate::orbit::Trigger::Manual,
            output: OutputKind::Log,
            file: None,
        };
        (g, vec![integration])
    }

    #[test]
    fn used_variables_travel_and_a_secret_never_carries_its_value() {
        let (g, integrations) = with_variables();
        let t = from_selection(
            &g,
            &integrations,
            &[],
            &sel(&["a", "p", "i"]),
            "t".into(),
            "x",
        )
        .unwrap();
        let vars: Vec<(&str, &str)> = t
            .variables
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(vars, [("alvo", "main"), ("escopo", "api"), ("token", "")]);
        assert_eq!(t.secrets, BTreeSet::from(["token".to_string()]));
        let body = serde_json::to_string(&t).unwrap();
        assert!(!body.contains("valor-secreto-sintetico"), "{body}");
        // Só a nota: nenhuma variável.
        let t = from_selection(&g, &integrations, &[], &sel(&["n"]), "t".into(), "x").unwrap();
        assert!(t.variables.is_empty() && t.secrets.is_empty());
    }

    #[test]
    fn apply_adds_missing_variables_without_overwriting_existing_ones() {
        let (g, integrations) = with_variables();
        let mut t =
            from_selection(&g, &integrations, &[], &sel(&["a", "p"]), "t".into(), "x").unwrap();
        // Molde adulterado no banco: a secreta ainda entra vazia.
        t.variables.insert("token".into(), "vazou".into());
        let mut dest = target();
        dest.variables.insert("alvo".into(), "dev".into());
        let applied = apply(&t, &mut dest, Position { x: 0.0, y: 0.0 }, counter()).unwrap();
        assert_eq!(
            applied.variables,
            AppliedVariables {
                created: vec![],
                secret_empty: vec!["token".into()],
                existing: vec!["alvo".into()],
            }
        );
        assert_eq!(dest.variables["alvo"], "dev");
        assert_eq!(dest.variables["token"], "");
        assert!(dest.secrets.contains("token"));
        assert!(!dest.secrets.contains("alvo"));
        // Variável que já existe fica como está, secreta ou não.
        let mut dest = target();
        dest.variables.insert("token".into(), "meu".into());
        let applied = apply(&t, &mut dest, Position { x: 0.0, y: 0.0 }, counter()).unwrap();
        assert_eq!(applied.variables.created, ["alvo"]);
        assert_eq!(applied.variables.existing, ["token"]);
        assert!(applied.variables.secret_empty.is_empty());
        assert_eq!(dest.variables["token"], "meu");
        assert!(!dest.secrets.contains("token"));
    }

    #[test]
    fn service_nodes_lose_live_ids_and_still_apply_and_validate() {
        let mut g = sample();
        let sources = [
            ServiceSource::Container {
                container_id: "0123456789ab".into(),
                name: "api-1".into(),
                project: "loja".into(),
                service: "api".into(),
            },
            ServiceSource::Port {
                session_id: Some("sessao-viva".into()),
                port: 5173,
            },
            ServiceSource::Tunnel {
                session_id: "sessao-viva".into(),
                tunnel_id: "tunel-vivo".into(),
                host_id: "host-1".into(),
                listen_port: 8080,
            },
        ];
        for (n, source) in sources.into_iter().enumerate() {
            g.nodes.push(node(
                &format!("s{n}"),
                0.0,
                0.0,
                NodeKind::Service { source },
            ));
        }
        let t = from_selection(&g, &[], &[], &sel(&["s0", "s1", "s2"]), "t".into(), "x").unwrap();
        let got: Vec<&ServiceSource> = t
            .nodes
            .iter()
            .map(|n| match &n.kind {
                NodeKind::Service { source } => source,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            got,
            [
                &ServiceSource::Container {
                    container_id: String::new(),
                    name: "api-1".into(),
                    project: "loja".into(),
                    service: "api".into(),
                },
                &ServiceSource::Port {
                    session_id: None,
                    port: 5173,
                },
                &ServiceSource::Tunnel {
                    session_id: String::new(),
                    tunnel_id: String::new(),
                    host_id: "host-1".into(),
                    listen_port: 8080,
                },
            ]
        );
        let mut dest = target();
        apply(&t, &mut dest, Position { x: 0.0, y: 0.0 }, counter()).unwrap();
        validate_graph(&dest, &[]).unwrap();
    }

    #[test]
    fn variables_in_the_role_instructions_travel_too() {
        let mut g = sample();
        g.variables.insert("produto".into(), "loja".into());
        g.variables.insert("sobra".into(), "1".into());
        let roles = [Role {
            name: "revisor".into(),
            instructions: "Você revisa o {{produto}}.".into(),
        }];
        let t = from_selection(&g, &[], &roles, &sel(&["a"]), "t".into(), "x").unwrap();
        let names: Vec<&str> = t.variables.keys().map(String::as_str).collect();
        assert_eq!(names, ["produto"]);
        // Papel fora da biblioteca é só rótulo: não leva nada.
        let t = from_selection(&g, &[], &[], &sel(&["a"]), "t".into(), "x").unwrap();
        assert!(t.variables.is_empty());
    }

    #[test]
    fn rename_role_reaches_the_template_agents() {
        let mut t =
            from_selection(&sample(), &[], &[], &sel(&["a", "p"]), "t".into(), "x").unwrap();
        assert_eq!(t.rename_role("revisor", "revisora"), 1);
        assert!(matches!(&t.nodes[0].kind, NodeKind::Agent { role, .. } if role == "revisora"));
        assert_eq!(t.rename_role("não existe", "y"), 0);
    }

    #[test]
    fn template_knows_which_integrations_it_uses() {
        let (g, integrations) = with_variables();
        let t = from_selection(&g, &integrations, &[], &sel(&["i"]), "t".into(), "x").unwrap();
        assert!(t.uses_integration("i-1"));
        assert!(!t.uses_integration("i-2"));
    }

    #[test]
    fn non_finite_positions_are_refused() {
        for bad in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            let mut g = sample();
            g.nodes[0].position.x = bad;
            assert_eq!(
                from_selection(&g, &[], &[], &sel(&["a", "n"]), "t".into(), "x"),
                Err(TemplateError::InvalidPosition)
            );
            let t = from_selection(&sample(), &[], &[], &sel(&["n"]), "t".into(), "x").unwrap();
            let at = Position { x: 0.0, y: bad };
            assert_eq!(
                apply(&t, &mut target(), at, counter()),
                Err(TemplateError::InvalidPosition)
            );
        }
        // Soma que estoura também.
        let mut t =
            from_selection(&sample(), &[], &[], &sel(&["a", "p"]), "t".into(), "x").unwrap();
        t.nodes[1].position.x = f64::MAX;
        let at = Position {
            x: f64::MAX,
            y: 0.0,
        };
        let mut dest = target();
        assert_eq!(
            apply(&t, &mut dest, at, counter()),
            Err(TemplateError::InvalidPosition)
        );
        assert_eq!(dest.nodes.len(), 1, "nada entra no grafo");
    }

    #[test]
    fn apply_needs_a_target_dir_for_executable_nodes() {
        let t = from_selection(&sample(), &[], &[], &sel(&["p"]), "t-1".into(), "x").unwrap();
        let mut g = target();
        g.dir.clear();
        let err = apply(&t, &mut g, Position { x: 0.0, y: 0.0 }, counter());
        assert_eq!(err, Err(TemplateError::NoGraphDir));
    }

    #[test]
    fn repeated_name_is_refused_except_for_the_template_itself() {
        let t = from_selection(&sample(), &[], &[], &sel(&["n"]), "t-1".into(), "revisão").unwrap();
        let list = [t];
        assert_eq!(
            check_name_free(&list, " revisão ", None),
            Err(TemplateError::NameTaken("revisão".into()))
        );
        assert_eq!(check_name_free(&list, "revisão", Some("t-1")), Ok(()));
        // Maiúscula e minúscula não contam, nem no acento.
        assert_eq!(
            check_name_free(&list, "REVISÃO", None),
            Err(TemplateError::NameTaken("REVISÃO".into()))
        );
        assert_eq!(check_name_free(&list, "Revisão", Some("t-1")), Ok(()));
        assert_eq!(check_name_free(&list, "outro", None), Ok(()));
        assert_eq!(
            TemplateError::NameTaken("revisão".into()).to_string(),
            "já existe um molde chamado \"revisão\""
        );
    }
}
