use super::*;
use crate::orbit::{validate_graph, Node, Position, Runner, Size};
use std::collections::BTreeMap;

fn node(id: &str, kind: NodeKind) -> Node {
    Node {
        id: id.into(),
        title: id.into(),
        kind,
        position: Position { x: 0.0, y: 0.0 },
        size: Size { w: 320.0, h: 200.0 },
    }
}

fn agent(id: &str) -> Node {
    agent_on(id, Runner::Claude)
}

fn agent_on(id: &str, runner: Runner) -> Node {
    node(
        id,
        NodeKind::Agent {
            runner,
            role: String::new(),
            prompt: format!("tarefa de {id}"),
            dir: String::new(),
            no_create: false,
        },
    )
}

fn note(id: &str) -> Node {
    node(
        id,
        NodeKind::Note {
            markdown: "## Tarefa".into(),
            locked: false,
        },
    )
}

fn edge(id: &str, from: &str, to: &str, kind: EdgeKind) -> Edge {
    Edge {
        id: id.into(),
        from: from.into(),
        to: to.into(),
        kind,
    }
}

fn group(id: &str, members: &[&str]) -> Group {
    Group {
        id: id.into(),
        name: "Revisão em banda".into(),
        members: members.iter().map(|m| m.to_string()).collect(),
    }
}

/// tarefa.md → grupo (a, b, c) → sintetizador, com o coordenador ⇄ grupo.
fn scene() -> Graph {
    Graph {
        id: "g-1".into(),
        name: "teste".into(),
        dir: "/tmp/repo".into(),
        secrets: Default::default(),
        nodes: vec![
            note("tarefa"),
            agent("a"),
            agent_on("b", Runner::Codex),
            agent("c"),
            agent("sint"),
            agent("coord"),
        ],
        edges: vec![
            edge("in", "tarefa", "grp", EdgeKind::Context),
            edge("out", "grp", "sint", EdgeKind::Context),
            edge("talk", "coord", "grp", EdgeKind::Talk),
        ],
        groups: vec![group("grp", &["a", "b", "c"])],
        variables: BTreeMap::new(),
    }
}

fn ids(edges: &[Edge]) -> Vec<(&str, &str, &str)> {
    edges
        .iter()
        .map(|e| (e.id.as_str(), e.from.as_str(), e.to.as_str()))
        .collect()
}

#[test]
fn group_edges_unfold_one_per_member_in_order_with_stable_ids() {
    let g = scene();
    let expanded = expanded_edges(&g);
    assert_eq!(
        ids(&expanded),
        [
            ("in~a", "tarefa", "a"),
            ("in~b", "tarefa", "b"),
            ("in~c", "tarefa", "c"),
            ("out~a", "a", "sint"),
            ("out~b", "b", "sint"),
            ("out~c", "c", "sint"),
            ("talk~a", "coord", "a"),
            ("talk~b", "coord", "b"),
            ("talk~c", "coord", "c"),
        ]
    );
    // Determinístico, e desdobrar de novo não muda nada.
    assert_eq!(expanded_edges(&g), expanded);
    assert_eq!(expanded_edges(&expand(&g)), expanded);
    // Nenhuma conversa entre membros.
    let members = ["a", "b", "c"];
    assert!(!expanded.iter().any(|e| e.kind == EdgeKind::Talk
        && members.contains(&e.from.as_str())
        && members.contains(&e.to.as_str())));
    // A forma do grafo não muda: quem grava grava o grupo.
    assert_eq!(g.edges.len(), 3);
    let json = serde_json::to_value(&g).unwrap();
    assert_eq!(json["edges"][1]["from"], "grp");
    assert_eq!(json["groups"][0]["members"][1], "b");
}

#[test]
fn claude_and_codex_in_one_group_validate() {
    validate_graph(&scene(), &[]).unwrap();
}

#[test]
fn graph_saved_before_groups_still_loads() {
    let json = r#"{"id":"g","name":"antigo","dir":"/tmp","nodes":[],"edges":[],"variables":{}}"#;
    let g: Graph = serde_json::from_str(json).unwrap();
    assert!(g.groups.is_empty());
    validate_graph(&g, &[]).unwrap();
}

#[test]
fn ceilings_and_membership_rules_are_enforced() {
    // Até 8 membros.
    let mut g = scene();
    for i in 0..6 {
        g.nodes.push(agent(&format!("x{i}")));
        g.groups[0].members.push(format!("x{i}"));
    }
    assert_eq!(
        validate_graph(&g, &[]),
        Err(OrbitError::GroupTooLarge("Revisão em banda".into()))
    );

    // Um grupo por agente.
    let mut g = scene();
    g.groups.push(group("outro", &["c"]));
    assert_eq!(
        validate_graph(&g, &[]),
        Err(OrbitError::MemberInTwoGroups("c".into()))
    );

    // Só nó Agente; grupo dentro de grupo é um membro que não é nó Agente.
    let mut g = scene();
    g.groups[0].members.push("tarefa".into());
    assert!(matches!(
        validate_graph(&g, &[]),
        Err(OrbitError::GroupMemberNotAgent { .. })
    ));
    let mut g = scene();
    g.groups.push(group("dentro", &["sint"]));
    g.groups[0].members.push("dentro".into());
    assert!(matches!(
        validate_graph(&g, &[]),
        Err(OrbitError::UnknownGroupMember { .. })
    ));

    // Id do grupo não colide com nó; grupo vazio não grava.
    let mut g = scene();
    g.groups[0].id = "sint".into();
    assert_eq!(
        validate_graph(&g, &[]),
        Err(OrbitError::DuplicateGroup("sint".into()))
    );
    let mut g = scene();
    g.groups.push(group("vazio", &[]));
    assert!(matches!(
        validate_graph(&g, &[]),
        Err(OrbitError::EmptyGroup(_))
    ));
}

#[test]
fn group_links_that_make_no_sense_are_refused() {
    let mut g = scene();
    g.edges.push(edge("gg", "grp", "grp2", EdgeKind::Context));
    g.groups.push(group("grp2", &["sint"]));
    g.edges.retain(|e| e.id != "out");
    assert_eq!(
        validate_graph(&g, &[]),
        Err(OrbitError::GroupToGroup("gg".into()))
    );

    let mut g = scene();
    g.edges.push(edge("own", "grp", "a", EdgeKind::Context));
    assert_eq!(
        validate_graph(&g, &[]),
        Err(OrbitError::GroupToOwnMember("own".into()))
    );

    let mut g = scene();
    g.edges.push(edge("d", "grp", "sint", EdgeKind::Diff));
    assert_eq!(
        validate_graph(&g, &[]),
        Err(OrbitError::GroupDiff("d".into()))
    );
}

/// O `validate_graph` conta o desdobrado: a conversa com o grupo mais a
/// mesma conversa com um membro é conversa repetida; o OpenCode no grupo
/// não recebe conversa; e o ciclo pelo grupo é ciclo.
#[test]
fn validation_runs_on_the_unfolded_graph() {
    let mut g = scene();
    g.edges.push(edge("talk-b", "b", "coord", EdgeKind::Talk));
    assert_eq!(
        validate_graph(&g, &[]),
        Err(OrbitError::DuplicateTalk("talk-b".into()))
    );

    let mut g = scene();
    g.nodes.push(agent_on("oc", Runner::Opencode));
    g.groups[0].members.push("oc".into());
    // A saída do grupo leva contexto, e o OpenCode só produz diff.
    assert!(matches!(
        validate_graph(&g, &[]),
        Err(OrbitError::NotProduced { .. })
    ));
    g.edges.retain(|e| e.id != "out");
    assert!(matches!(
        validate_graph(&g, &[]),
        Err(OrbitError::OpencodeWithoutOrbitTools { .. })
    ));

    let mut g = scene();
    g.edges.push(edge("back", "sint", "grp", EdgeKind::Context));
    assert!(matches!(validate_graph(&g, &[]), Err(OrbitError::Cycle(_))));
}

#[test]
fn plan_out_of_a_group_and_a_repeated_member_are_refused() {
    let mut g = scene();
    g.nodes.push(note("plano"));
    g.edges.push(edge("p", "grp", "plano", EdgeKind::Plan));
    assert_eq!(
        validate_graph(&g, &[]),
        Err(OrbitError::GroupPlan("p".into()))
    );

    let mut g = scene();
    g.groups[0].members.push("a".into());
    assert_eq!(
        validate_graph(&g, &[]),
        Err(OrbitError::DuplicateMember {
            group: "Revisão em banda".into(),
            node: "a".into()
        })
    );
}

#[test]
fn ungroup_keeps_the_frame_edges_as_per_member_edges() {
    let mut g = scene();
    let before = expanded_edges(&g);
    apply(
        &mut g,
        GroupOp::Ungroup {
            group_id: "grp".into(),
        },
        || unreachable!(),
    )
    .unwrap();
    assert!(g.groups.is_empty());
    // As mesmas ligações (e ids) que o run já usava: nada muda ao rodar.
    assert_eq!(g.edges, before);
    assert_eq!(g.nodes.len(), 6, "os nós ficam");
    validate_graph(&g, &[]).unwrap();
}

#[test]
fn deleted_member_leaves_the_group_and_an_empty_group_goes_with_its_edges() {
    let mut g = scene();
    g.nodes.retain(|n| n.id != "b");
    assert!(prune(&mut g));
    assert_eq!(g.groups[0].members, ["a", "c"]);
    validate_graph(&g, &[]).unwrap();

    g.nodes.retain(|n| n.id != "a" && n.id != "c");
    assert!(prune(&mut g));
    assert!(g.groups.is_empty());
    assert!(g.edges.is_empty(), "{:?}", g.edges);
    validate_graph(&g, &[]).unwrap();
    assert!(!prune(&mut g));
}

#[test]
fn owner_operations_follow_the_rules() {
    let mut g = scene();
    g.groups.clear();
    g.edges.clear();
    // Criar: ao menos dois, só Agente, nome padrão, na ordem pedida.
    let create = |g: &mut Graph, ids: &[&str]| {
        apply(
            g,
            GroupOp::Create {
                node_ids: ids.iter().map(|s| s.to_string()).collect(),
                name: " ".into(),
            },
            || "novo".into(),
        )
    };
    assert_eq!(create(&mut g, &["a"]), Err(OrbitError::GroupTooSmall));
    assert!(matches!(
        create(&mut g, &["a", "tarefa"]),
        Err(OrbitError::GroupMemberNotAgent { .. })
    ));
    create(&mut g, &["c", "a", "c"]).unwrap();
    assert_eq!(g.groups[0].name, DEFAULT_GROUP_NAME);
    assert_eq!(g.groups[0].members, ["c", "a"]);
    assert_eq!(
        create(&mut g, &["a", "b"]),
        Err(OrbitError::MemberInTwoGroups("a".into()))
    );

    let op = |g: &mut Graph, op: GroupOp| apply(g, op, || unreachable!());
    op(
        &mut g,
        GroupOp::Rename {
            group_id: "novo".into(),
            name: "Banda".into(),
        },
    )
    .unwrap();
    assert!(matches!(
        op(
            &mut g,
            GroupOp::Rename {
                group_id: "novo".into(),
                name: "duas\nlinhas".into(),
            }
        ),
        Err(OrbitError::InvalidGroupName { .. })
    ));
    op(
        &mut g,
        GroupOp::AddMember {
            group_id: "novo".into(),
            node_id: "b".into(),
        },
    )
    .unwrap();
    assert_eq!(g.groups[0].members, ["c", "a", "b"]);
    op(
        &mut g,
        GroupOp::Reorder {
            group_id: "novo".into(),
            members: vec!["a".into(), "b".into(), "c".into()],
        },
    )
    .unwrap();
    assert_eq!(
        op(
            &mut g,
            GroupOp::Reorder {
                group_id: "novo".into(),
                members: vec!["a".into(), "b".into()],
            }
        ),
        Err(OrbitError::GroupOrder("Banda".into()))
    );
    // O teto vale ao pôr membro.
    for i in 0..5 {
        g.nodes.push(agent(&format!("x{i}")));
        op(
            &mut g,
            GroupOp::AddMember {
                group_id: "novo".into(),
                node_id: format!("x{i}"),
            },
        )
        .unwrap();
    }
    g.nodes.push(agent("x9"));
    assert_eq!(
        op(
            &mut g,
            GroupOp::AddMember {
                group_id: "novo".into(),
                node_id: "x9".into(),
            }
        ),
        Err(OrbitError::GroupTooLarge("Banda".into()))
    );
    validate_graph(&g, &[]).unwrap();

    // Tirar membro: ele fica no grafo, sem as ligações do grupo; o último
    // leva o grupo e as ligações dele.
    g.edges.push(edge("out", "novo", "sint", EdgeKind::Context));
    let members = g.groups[0].members.clone();
    for m in &members {
        op(
            &mut g,
            GroupOp::RemoveMember {
                group_id: "novo".into(),
                node_id: m.clone(),
            },
        )
        .unwrap();
        assert!(g.nodes.iter().any(|n| &n.id == m));
        assert!(!expanded_edges(&g).iter().any(|e| &e.from == m));
    }
    assert!(g.groups.is_empty());
    assert!(g.edges.is_empty());
    assert_eq!(
        op(
            &mut g,
            GroupOp::Ungroup {
                group_id: "novo".into()
            }
        ),
        Err(OrbitError::UnknownGroup("novo".into()))
    );
}

#[test]
fn group_op_reads_the_front_shape() {
    let op: GroupOp = serde_json::from_value(serde_json::json!({
        "op": "addMember", "groupId": "g", "nodeId": "a"
    }))
    .unwrap();
    assert_eq!(
        op,
        GroupOp::AddMember {
            group_id: "g".into(),
            node_id: "a".into()
        }
    );
}
