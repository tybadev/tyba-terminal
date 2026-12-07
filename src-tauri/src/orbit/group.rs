//! Grupos (B3): vários nós Agente numa moldura só, com um cabo para todos.
//!
//! No modelo o grupo é só uma lista em [`Graph::groups`]: id, nome e os
//! membros (ids de nós Agente, em ordem). Os membros seguem sendo nós Agente
//! comuns, com sessão, ↻ e fila próprios. Uma ligação pode ter o id do grupo
//! numa ponta (`from` ou `to`); antes de validar e de rodar, o core a
//! desdobra numa ligação comum por membro ([`expanded_edges`]), na ordem dos
//! membros e com id estável ([`member_edge_id`]). O agendador nunca vê grupo.
//! A forma gravada é sempre a do grupo: o desdobramento só existe em memória
//! (na validação, no grafo do run e nas ligações de agora do run).
//!
//! Regras (dono, 2026-12-07): só nó Agente é membro, até
//! [`MAX_GROUP_MEMBERS`], um grupo por agente, sem grupo dentro de grupo
//! (membro é id de nó, nunca de grupo), sem ligação grupo→grupo, sem ligação
//! entre o grupo e um membro dele (os membros não conversam entre si pelo
//! grupo) e sem diff na saída do grupo.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::{title_or_id, title_problem, Edge, EdgeKind, Graph, NodeKind, OrbitError};

/// Teto de membros por grupo.
pub const MAX_GROUP_MEMBERS: usize = 8;
/// Nome do grupo que nasce sem nome (G1: "Grupo" já em edição).
pub const DEFAULT_GROUP_NAME: &str = "Grupo";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub id: String,
    pub name: String,
    /// Ids dos nós Agente, na ordem das linhas do grupo (e dos arquivos que
    /// a saída do grupo entrega: `context.md`, `context-2.md`…).
    #[serde(default)]
    pub members: Vec<String>,
}

/// Id da ligação desdobrada para `member`: estável (o mesmo grafo dá sempre
/// os mesmos ids), então o run não vê troca de ligação a cada gravar, e o
/// Desagrupar grava exatamente as ligações que o run já usava.
pub fn member_edge_id(edge: &str, member: &str) -> String {
    format!("{edge}~{member}")
}

/// As ligações do grafo com cada ligação de grupo trocada, no mesmo lugar,
/// por uma por membro (na ordem dos membros). Ligação sem grupo fica como
/// está. Não valida: ponta de grupo desconhecida segue igual (a validação
/// a recusa como nó inexistente) e a ponta que é o próprio membro é pulada.
pub fn expanded_edges(graph: &Graph) -> Vec<Edge> {
    if graph.groups.is_empty() {
        return graph.edges.clone();
    }
    let by_id: HashMap<&str, &Group> = graph.groups.iter().map(|g| (g.id.as_str(), g)).collect();
    let mut out = Vec::with_capacity(graph.edges.len());
    for edge in &graph.edges {
        let (group, from_group) = match (by_id.get(edge.from.as_str()), by_id.get(edge.to.as_str()))
        {
            (Some(g), None) => (*g, true),
            (None, Some(g)) => (*g, false),
            // Sem grupo, ou grupo→grupo (recusado no `check`): como está.
            _ => {
                out.push(edge.clone());
                continue;
            }
        };
        for member in &group.members {
            let (from, to) = if from_group {
                (member.clone(), edge.to.clone())
            } else {
                (edge.from.clone(), member.clone())
            };
            if from == to {
                continue;
            }
            out.push(Edge {
                id: member_edge_id(&edge.id, member),
                from,
                to,
                kind: edge.kind,
            });
        }
    }
    out
}

/// O grafo com as ligações desdobradas ([`expanded_edges`]). Os grupos
/// ficam (quem quer saber de quem é o membro olha neles); desdobrar de novo
/// não muda nada, porque nenhuma ligação aponta mais para grupo.
pub fn expand(graph: &Graph) -> Graph {
    Graph {
        edges: expanded_edges(graph),
        ..graph.clone()
    }
}

/// O grupo de que `node` é membro.
pub fn group_of<'a>(graph: &'a Graph, node: &str) -> Option<&'a Group> {
    graph
        .groups
        .iter()
        .find(|g| g.members.iter().any(|m| m == node))
}

fn group_name(group: &Group) -> String {
    let name = group.name.trim();
    if name.is_empty() {
        group.id.clone()
    } else {
        name.to_string()
    }
}

fn check_name(group: &Group) -> Result<(), OrbitError> {
    let reason = if group.name.trim().is_empty() {
        Some("o nome não pode ficar vazio".to_string())
    } else {
        title_problem(&group.name)
    };
    match reason {
        Some(reason) => Err(OrbitError::InvalidGroupName {
            group: group.id.clone(),
            reason,
        }),
        None => Ok(()),
    }
}

/// As regras da moldura, antes de desdobrar: id único (nem igual ao de um
/// nó), nome de uma linha, membros que existem, são nó Agente, não se
/// repetem nem estão em outro grupo, de 1 a [`MAX_GROUP_MEMBERS`]; e as
/// ligações de grupo: nunca grupo→grupo, nunca grupo⇄membro dele, sem diff
/// saindo do grupo.
pub(crate) fn check(graph: &Graph) -> Result<(), OrbitError> {
    if graph.groups.is_empty() {
        return Ok(());
    }
    let nodes: HashMap<&str, &super::Node> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut ids: HashSet<&str> = HashSet::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for group in &graph.groups {
        if group.id.trim().is_empty() {
            return Err(OrbitError::EmptyGroupId);
        }
        if nodes.contains_key(group.id.as_str()) || !ids.insert(group.id.as_str()) {
            return Err(OrbitError::DuplicateGroup(group.id.clone()));
        }
        check_name(group)?;
        if group.members.is_empty() {
            return Err(OrbitError::EmptyGroup(group_name(group)));
        }
        if group.members.len() > MAX_GROUP_MEMBERS {
            return Err(OrbitError::GroupTooLarge(group_name(group)));
        }
        for member in &group.members {
            let node =
                nodes
                    .get(member.as_str())
                    .ok_or_else(|| OrbitError::UnknownGroupMember {
                        group: group_name(group),
                        node: member.clone(),
                    })?;
            if !matches!(node.kind, NodeKind::Agent { .. }) {
                return Err(OrbitError::GroupMemberNotAgent {
                    group: group_name(group),
                    node: title_or_id(node),
                });
            }
            if group.members.iter().filter(|m| *m == member).count() > 1 {
                return Err(OrbitError::DuplicateMember {
                    group: group_name(group),
                    node: title_or_id(node),
                });
            }
            if !seen.insert(member.as_str()) {
                return Err(OrbitError::MemberInTwoGroups(title_or_id(node)));
            }
        }
    }
    let by_id: HashMap<&str, &Group> = graph.groups.iter().map(|g| (g.id.as_str(), g)).collect();
    for edge in &graph.edges {
        let from = by_id.get(edge.from.as_str());
        let to = by_id.get(edge.to.as_str());
        match (from, to) {
            (Some(_), Some(_)) => return Err(OrbitError::GroupToGroup(edge.id.clone())),
            (Some(g), None) if g.members.contains(&edge.to) => {
                return Err(OrbitError::GroupToOwnMember(edge.id.clone()))
            }
            (None, Some(g)) if g.members.contains(&edge.from) => {
                return Err(OrbitError::GroupToOwnMember(edge.id.clone()))
            }
            (Some(_), None) if edge.kind == EdgeKind::Diff => {
                return Err(OrbitError::GroupDiff(edge.id.clone()))
            }
            (Some(_), None) if edge.kind == EdgeKind::Plan => {
                return Err(OrbitError::GroupPlan(edge.id.clone()))
            }
            _ => {}
        }
    }
    Ok(())
}

/// O grafo que o dono grava depois de apagar nós: membro que não é mais nó
/// Agente do grafo sai do grupo, e grupo que fica vazio some junto com as
/// ligações dele. Devolve `true` se mudou algo.
pub fn prune(graph: &mut Graph) -> bool {
    if graph.groups.is_empty() {
        return false;
    }
    let agents: HashSet<String> = graph
        .nodes
        .iter()
        .filter(|n| matches!(n.kind, NodeKind::Agent { .. }))
        .map(|n| n.id.clone())
        .collect();
    let mut changed = false;
    for group in graph.groups.iter_mut() {
        let before = group.members.len();
        group.members.retain(|m| agents.contains(m));
        changed |= group.members.len() != before;
    }
    let empty: HashSet<String> = graph
        .groups
        .iter()
        .filter(|g| g.members.is_empty())
        .map(|g| g.id.clone())
        .collect();
    if !empty.is_empty() {
        graph.groups.retain(|g| !empty.contains(&g.id));
        graph
            .edges
            .retain(|e| !empty.contains(&e.from) && !empty.contains(&e.to));
        changed = true;
    }
    changed
}

/// O que o dono faz num grupo (a gaveta do grupo, G1 e G4). O core aplica
/// no grafo gravado ([`apply`]) e devolve o grafo novo para a tela.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum GroupOp {
    /// Agrupar os nós selecionados (⌘G), nessa ordem. Nome vazio: "Grupo".
    Create {
        node_ids: Vec<String>,
        #[serde(default)]
        name: String,
    },
    Rename {
        group_id: String,
        name: String,
    },
    AddMember {
        group_id: String,
        node_id: String,
    },
    /// "−": o agente volta a ser nó solto, sem as ligações do grupo. O
    /// último que sai leva o grupo junto.
    RemoveMember {
        group_id: String,
        node_id: String,
    },
    /// A alça ⋮⋮: os mesmos membros em outra ordem.
    Reorder {
        group_id: String,
        members: Vec<String>,
    },
    /// A moldura sai, os nós ficam, e cada ligação do grupo vira a cópia
    /// dela em cada membro (com os ids do desdobramento).
    Ungroup {
        group_id: String,
    },
}

/// Aplica `op` no grafo. `new_id` dá o id do grupo criado. Não valida o
/// grafo inteiro: quem chama passa pelo `validate_graph` antes de gravar.
pub fn apply(
    graph: &mut Graph,
    op: GroupOp,
    new_id: impl FnOnce() -> String,
) -> Result<(), OrbitError> {
    match op {
        GroupOp::Create { node_ids, name } => create(graph, new_id(), &name, &node_ids),
        GroupOp::Rename { group_id, name } => {
            let group = find_mut(graph, &group_id)?;
            let renamed = Group {
                name: name.trim().to_string(),
                ..group.clone()
            };
            check_name(&renamed)?;
            *group = renamed;
            Ok(())
        }
        GroupOp::AddMember { group_id, node_id } => {
            let label = group_name(find_mut(graph, &group_id)?);
            check_free_agent(graph, &label, &node_id)?;
            let group = find_mut(graph, &group_id)?;
            if group.members.len() >= MAX_GROUP_MEMBERS {
                return Err(OrbitError::GroupTooLarge(group_name(group)));
            }
            group.members.push(node_id);
            Ok(())
        }
        GroupOp::RemoveMember { group_id, node_id } => {
            let group = find_mut(graph, &group_id)?;
            let before = group.members.len();
            group.members.retain(|m| *m != node_id);
            if group.members.len() == before {
                return Err(OrbitError::NotAMember {
                    group: group_name(group),
                    node: node_id,
                });
            }
            if group.members.is_empty() {
                remove_group(graph, &group_id);
            }
            Ok(())
        }
        GroupOp::Reorder { group_id, members } => {
            let group = find_mut(graph, &group_id)?;
            let mut a = group.members.clone();
            let mut b = members.clone();
            a.sort();
            b.sort();
            if a != b {
                return Err(OrbitError::GroupOrder(group_name(group)));
            }
            group.members = members;
            Ok(())
        }
        GroupOp::Ungroup { group_id } => ungroup(graph, &group_id),
    }
}

fn find_mut<'a>(graph: &'a mut Graph, id: &str) -> Result<&'a mut Group, OrbitError> {
    graph
        .groups
        .iter_mut()
        .find(|g| g.id == id)
        .ok_or_else(|| OrbitError::UnknownGroup(id.to_string()))
}

/// `node` é nó Agente do grafo fora de qualquer grupo. `group` é o nome do
/// grupo nas mensagens.
fn check_free_agent(graph: &Graph, group: &str, node: &str) -> Result<(), OrbitError> {
    let n = graph.nodes.iter().find(|n| n.id == node).ok_or_else(|| {
        OrbitError::UnknownGroupMember {
            group: group.to_string(),
            node: node.to_string(),
        }
    })?;
    if !matches!(n.kind, NodeKind::Agent { .. }) {
        return Err(OrbitError::GroupMemberNotAgent {
            group: group.to_string(),
            node: title_or_id(n),
        });
    }
    if group_of(graph, node).is_some() {
        return Err(OrbitError::MemberInTwoGroups(title_or_id(n)));
    }
    Ok(())
}

fn create(
    graph: &mut Graph,
    id: String,
    name: &str,
    node_ids: &[String],
) -> Result<(), OrbitError> {
    let mut members: Vec<String> = Vec::new();
    for node in node_ids {
        if !members.contains(node) {
            members.push(node.clone());
        }
    }
    if members.len() < 2 {
        return Err(OrbitError::GroupTooSmall);
    }
    let name = match name.trim() {
        "" => DEFAULT_GROUP_NAME.to_string(),
        n => n.to_string(),
    };
    for node in &members {
        check_free_agent(graph, &name, node)?;
    }
    let group = Group { id, name, members };
    if group.members.len() > MAX_GROUP_MEMBERS {
        return Err(OrbitError::GroupTooLarge(group_name(&group)));
    }
    if graph.nodes.iter().any(|n| n.id == group.id) || graph.groups.iter().any(|g| g.id == group.id)
    {
        return Err(OrbitError::DuplicateGroup(group.id));
    }
    check_name(&group)?;
    graph.groups.push(group);
    Ok(())
}

/// O grupo e as ligações dele saem do grafo.
fn remove_group(graph: &mut Graph, id: &str) {
    graph.groups.retain(|g| g.id != id);
    graph.edges.retain(|e| e.from != id && e.to != id);
}

/// Desagrupar: cada ligação do grupo vira, no mesmo lugar, as ligações
/// comuns que o desdobramento já dava (mesmos ids), e a moldura sai. O que o
/// run usa não muda: o comportamento é o mesmo de antes.
fn ungroup(graph: &mut Graph, id: &str) -> Result<(), OrbitError> {
    let group = graph
        .groups
        .iter()
        .find(|g| g.id == id)
        .cloned()
        .ok_or_else(|| OrbitError::UnknownGroup(id.to_string()))?;
    let only = Graph {
        groups: vec![group],
        ..graph.clone()
    };
    graph.edges = expanded_edges(&only);
    graph.groups.retain(|g| g.id != id);
    Ok(())
}

#[cfg(test)]
mod tests;
