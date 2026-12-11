//! Retomar agentes ao reabrir o app (bloco A6).
//!
//! **Nada retoma sozinho** (dono, 2026-11-28). Quando o app fecha (ou caiu)
//! com agente do Orbit vivo, o run fecha como sempre; o que sobra é uma lista
//! dos agentes que estavam rodando, com o id da conversa nativa de cada um.
//! Ao reabrir, a tela mostra a lista e o "Retomar" do dono sobe
//! `claude --resume <id>` / `codex resume <id>` na mesma pasta, pelo mesmo
//! caminho de spawn do nó (atrás da `Sandbox` passthrough).
//!
//! Aqui mora o que é puro: quem entra na lista, a junção com a lista que já
//! estava esperando e a gravação dela no `settings`. Quem sobe o agente é o
//! run ([`super::run::Runs::resume_interrupted`]).

use serde::{Deserialize, Serialize};

use super::run::{NodeStatus, Run};
use super::{Graph, NodeKind, Runner};
use crate::session::store::Store;

/// Chave do `settings` com a lista. Fora de `pref.`: o front não a escreve.
const SETTING_KEY: &str = "orbit.interrupted";

/// O agente de um nó como ele subiu: o runner, a pasta (a do nó, de
/// confiança — é o slug onde o `claude --resume` procura) e o id da conversa
/// nativa, quando a sessão já o reportou. Gravado com o run enquanto a
/// sessão vive; sai quando ela sai.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentResume {
    pub runner: Runner,
    pub dir: String,
    #[serde(default)]
    pub conversation: Option<String>,
}

/// Um agente que rodava quando o app fechou e que dá para retomar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Interrupted {
    pub run_id: String,
    pub graph_id: String,
    pub graph_name: String,
    pub node_id: String,
    pub title: String,
    pub runner: Runner,
    pub dir: String,
    pub conversation: String,
    /// Quando o app fechou (ms).
    pub at: u64,
}

/// O resultado do "Retomar todos" para um agente da lista: o run em que ele
/// subiu, ou por que não subiu. Um que falha não segura os outros.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeOutcome {
    pub run_id: String,
    pub node_id: String,
    pub graph_id: String,
    pub title: String,
    pub resumed_run: Option<String>,
    pub error: Option<String>,
}

/// A pasta gravada serve para subir o agente: as réguas do `validate_graph`
/// (absoluta, sem caractere de controle) e existe. O valor vem do banco.
pub fn dir_ok(dir: &str) -> bool {
    !dir.trim().is_empty()
        && std::path::Path::new(dir).is_absolute()
        && !super::has_control_chars(dir)
        && std::path::Path::new(dir).is_dir()
}

/// O item ainda dá para retomar: o grafo salvo existe, o nó segue nele como
/// agente e a pasta passa em [`dir_ok`]. O que não passa sai da lista.
pub fn still_resumable(item: &Interrupted, graph: Option<&Graph>) -> bool {
    graph.is_some_and(|g| {
        g.nodes
            .iter()
            .any(|n| n.id == item.node_id && matches!(n.kind, NodeKind::Agent { .. }))
    }) && dir_ok(&item.dir)
}

/// Os agentes de `run` vivos quando o app fechou e que dá para retomar: nó
/// de agente que ainda está em `graph` (o salvo), com sessão viva (`alive`)
/// e id de conversa plausível — o que `conversation` diz agora (a sessão
/// ainda está na memória, no quit) ou o que o run gravou. Nó criado por
/// orquestrador e não mantido fica de fora: não está no grafo salvo.
pub fn interrupted_agents(
    run: &Run,
    graph: Option<&Graph>,
    at: u64,
    alive: impl Fn(&str) -> bool,
    conversation: impl Fn(&str) -> Option<String>,
) -> Vec<Interrupted> {
    let Some(graph) = graph else {
        return Vec::new();
    };
    let mut out: Vec<Interrupted> = run
        .nodes
        .iter()
        .filter_map(|(id, n)| {
            let session = n.session_id.as_deref()?;
            let resume = n.resume.as_ref()?;
            if n.status == NodeStatus::Waiting || !alive(session) || !dir_ok(&resume.dir) {
                return None;
            }
            // Sem Retomar no OpenCode no v1 (dono, 2026-12-02), mesmo que um
            // id de conversa apareça: o runner dele ignora o `resume`.
            if resume.runner == Runner::Opencode {
                return None;
            }
            let conversation = conversation(session)
                .or_else(|| resume.conversation.clone())
                .filter(|c| crate::agent::conversation::is_plausible(c))?;
            let node = graph
                .nodes
                .iter()
                .find(|g| &g.id == id && matches!(g.kind, NodeKind::Agent { .. }))?;
            Some(Interrupted {
                run_id: run.id.clone(),
                graph_id: graph.id.clone(),
                graph_name: graph.name.clone(),
                node_id: id.clone(),
                title: node.title.clone(),
                runner: resume.runner,
                dir: resume.dir.clone(),
                conversation,
                at,
            })
        })
        .collect();
    out.sort_by(|a, b| a.title.cmp(&b.title).then(a.node_id.cmp(&b.node_id)));
    out
}

/// A lista gravada. Ilegível conta como vazia: perder o aviso é melhor que
/// travar o boot.
pub fn load(store: &Store) -> Vec<Interrupted> {
    store
        .get_setting(SETTING_KEY)
        .ok()
        .flatten()
        .and_then(|body| serde_json::from_str(&body).ok())
        .unwrap_or_default()
}

pub fn save(store: &Store, list: &[Interrupted]) {
    let body = serde_json::to_string(list).unwrap_or_else(|_| "[]".into());
    if let Err(e) = store.set_setting(SETTING_KEY, &body) {
        eprintln!("[orbit] gravar agentes para retomar: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orbit::run::Scheduler;
    use crate::orbit::{Node, Position, Size};
    use std::collections::BTreeMap;

    // Fixtures sintéticas: ids de conversa inventados.
    const CONV_A: &str = "5f2a1c40-0000-4000-8000-00000000aaaa";
    const CONV_B: &str = "5f2a1c40-0000-4000-8000-00000000bbbb";

    fn agent(id: &str) -> Node {
        Node {
            id: id.into(),
            title: format!("agente {id}"),
            kind: NodeKind::Agent {
                runner: Runner::Claude,
                role: String::new(),
                prompt: "x".into(),
                dir: String::new(),
                no_create: false,
            },
            position: Position { x: 0.0, y: 0.0 },
            size: Size { w: 320.0, h: 200.0 },
        }
    }

    fn graph(nodes: Vec<Node>) -> Graph {
        Graph {
            groups: Vec::new(),
            id: "g-1".into(),
            name: "grafo".into(),
            dir: "/tmp".into(),
            nodes,
            edges: Vec::new(),
            variables: BTreeMap::new(),
            secrets: Default::default(),
        }
    }

    fn tmp() -> String {
        std::env::temp_dir().to_string_lossy().into_owned()
    }

    fn resume(conversation: Option<&str>) -> AgentResume {
        AgentResume {
            runner: Runner::Claude,
            dir: tmp(),
            conversation: conversation.map(str::to_string),
        }
    }

    /// `a` vivo com conversa, `b` sem conversa, `c` fora do grafo salvo,
    /// `d` esperando (nunca subiu).
    fn run_with_agents() -> (Run, Graph) {
        let g = graph(vec![agent("a"), agent("b"), agent("c"), agent("d")]);
        let mut s = Scheduler::new(&g, "r-1".into(), 1);
        for id in ["a", "b", "c"] {
            s.mark_running(id, 2);
            s.set_session(id, format!("sessao-{id}"));
        }
        let mut run = s.snapshot();
        run.nodes.get_mut("a").unwrap().resume = Some(resume(Some(CONV_A)));
        run.nodes.get_mut("b").unwrap().resume = Some(resume(None));
        run.nodes.get_mut("c").unwrap().resume = Some(resume(Some(CONV_B)));
        let saved = graph(vec![agent("a"), agent("b"), agent("d")]);
        (run, saved)
    }

    #[test]
    fn lists_only_live_agents_with_a_conversation_still_in_the_graph() {
        let (run, saved) = run_with_agents();
        let list = interrupted_agents(&run, Some(&saved), 9, |_| true, |_| None);
        assert_eq!(list.len(), 1, "{list:?}");
        let a = &list[0];
        assert_eq!(a.node_id, "a");
        assert_eq!(a.title, "agente a");
        assert_eq!(a.graph_name, "grafo");
        assert_eq!(a.conversation, CONV_A);
        assert_eq!(a.dir, tmp());
        assert_eq!(a.at, 9);
    }

    #[test]
    fn the_live_session_conversation_wins_and_dead_sessions_are_left_out() {
        let (run, saved) = run_with_agents();
        // `b` reportou a conversa agora (no quit); `a` já tinha saído.
        let list = interrupted_agents(
            &run,
            Some(&saved),
            9,
            |s| s != "sessao-a",
            |s| (s == "sessao-b").then(|| CONV_B.to_string()),
        );
        assert_eq!(list.len(), 1, "{list:?}");
        assert_eq!(list[0].node_id, "b");
        assert_eq!(list[0].conversation, CONV_B);
    }

    #[test]
    fn implausible_conversation_and_missing_graph_list_nothing() {
        let (mut run, saved) = run_with_agents();
        run.nodes.get_mut("a").unwrap().resume = Some(resume(Some("-rf --evil")));
        assert!(interrupted_agents(&run, Some(&saved), 9, |_| true, |_| None).is_empty());
        let (run, _) = run_with_agents();
        assert!(interrupted_agents(&run, None, 9, |_| true, |_| None).is_empty());
    }

    #[test]
    fn opencode_agents_are_never_listed() {
        let (mut run, saved) = run_with_agents();
        for conversation in [None, Some(CONV_A)] {
            let r = run.nodes.get_mut("a").unwrap().resume.as_mut().unwrap();
            r.runner = Runner::Opencode;
            r.conversation = conversation.map(str::to_string);
            assert!(
                interrupted_agents(&run, Some(&saved), 9, |_| true, |_| None).is_empty(),
                "{conversation:?}"
            );
        }
    }

    #[test]
    fn folder_must_be_absolute_clean_and_exist() {
        assert!(dir_ok(&tmp()));
        assert!(!dir_ok(""));
        assert!(!dir_ok("relativa/pasta"));
        assert!(!dir_ok(&format!("{}/a\u{1b}[2J", tmp())));
        assert!(!dir_ok("/caminho/que/nao/existe-a6"));
        // Pasta que sumiu tira o agente da lista já na montagem.
        let (mut run, saved) = run_with_agents();
        run.nodes.get_mut("a").unwrap().resume.as_mut().unwrap().dir =
            "/caminho/que/nao/existe-a6".into();
        assert!(interrupted_agents(&run, Some(&saved), 9, |_| true, |_| None).is_empty());
    }

    #[test]
    fn still_resumable_needs_the_graph_the_agent_node_and_the_folder() {
        let (run, saved) = run_with_agents();
        let item = interrupted_agents(&run, Some(&saved), 1, |_| true, |_| None).remove(0);
        assert!(still_resumable(&item, Some(&saved)));
        assert!(!still_resumable(&item, None));
        assert!(!still_resumable(&item, Some(&graph(vec![agent("b")]))));
        let mut gone = item.clone();
        gone.dir = "/caminho/que/nao/existe-a6".into();
        assert!(!still_resumable(&gone, Some(&saved)));
    }

    #[test]
    fn save_and_load_round_trip_and_garbage_reads_empty() {
        let store = Store::open_in_memory().unwrap();
        assert!(load(&store).is_empty());
        let (run, saved) = run_with_agents();
        let list = interrupted_agents(&run, Some(&saved), 1, |_| true, |_| None);
        save(&store, &list);
        assert_eq!(load(&store), list);
        store.set_setting(SETTING_KEY, "{lixo").unwrap();
        assert!(load(&store).is_empty());
    }
}
