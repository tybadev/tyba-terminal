//! ⌘Q pergunta antes de sair quando há agente ou comando rodando.
//!
//! Só a decisão mora aqui, pura: quem coleta o que o core sabe de cada
//! sessão e abre o diálogo nativo é o `lib.rs` (`ask_quit`).
//!
//! "Rodando" usa só o que o core já sabe, sem detector novo:
//! - sessão de agente (aberta pelo TYBA): `status` em `Running` ou
//!   `AwaitingInput` (turno em curso ou parado esperando o dono no meio dele).
//!   `Idle` é o agente no prompt dele, sem turno — não conta.
//! - shell com agente digitado na frente do terminal (o mesmo teste do
//!   `tyba send`): mesma régua, pelo `status` (hook) ou pelo palpite de tela
//!   (`observed`).
//! - shell sem agente na frente: o grupo de processos na frente do terminal
//!   não é o do shell (`foreground_group != leader_pid`) — há um comando em
//!   primeiro plano. Não depende de OSC 133, então vale para shell sem a
//!   integração.
//! - SSH e contêiner não contam: o processo da frente é a própria conexão, e
//!   o core não vê o que roda do outro lado.

use crate::session::{ObservedState, SessionKind, SessionStatus};

/// Id do item "Encerrar" do menu: o clique cai em `ask_quit` e nunca vai ao
/// front.
pub const QUIT_MENU_ID: &str = "tyba:quit";

/// O que o core sabe de uma sessão na hora do ⌘Q.
pub struct Snapshot<'a> {
    pub kind: &'a SessionKind,
    pub status: &'a SessionStatus,
    pub observed: Option<ObservedState>,
    /// Shell: um agente digitado está na frente do terminal.
    pub agent_in_front: bool,
    /// Shell: o grupo na frente do terminal não é o do shell. `None` quando
    /// não dá para saber (processo morto).
    pub command_in_front: Option<bool>,
}

pub fn is_busy(s: &Snapshot) -> bool {
    let working = matches!(
        s.status,
        SessionStatus::Running | SessionStatus::AwaitingInput { .. }
    ) || matches!(
        s.observed,
        Some(ObservedState::Running | ObservedState::AwaitingInput)
    );
    match s.kind {
        SessionKind::Agent { .. } => working,
        SessionKind::Shell if s.agent_in_front => working,
        SessionKind::Shell => s.command_in_front == Some(true),
        SessionKind::Ssh { .. } | SessionKind::Container { .. } => false,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct QuitPrompt {
    pub title: &'static str,
    pub message: String,
}

/// `kept`: rodando numa sessão que mora no daemon (segue viva e volta).
/// `killed`: rodando numa sessão que morre com o app. Nada rodando = `None`,
/// e o ⌘Q fecha direto.
pub fn prompt(kept: usize, killed: usize) -> Option<QuitPrompt> {
    let message = match (kept, killed) {
        (0, 0) => return None,
        (kept, 0) => format!("{}.", continues(kept)),
        (0, killed) => format!("Isso encerra {}.", running(killed)),
        (kept, killed) => format!("{}; {}", continues(kept), ends(killed)),
    };
    Some(QuitPrompt {
        title: "Sair do TYBA?",
        message,
    })
}

fn noun(n: usize) -> &'static str {
    if n == 1 {
        "agente/comando"
    } else {
        "agentes/comandos"
    }
}

fn running(n: usize) -> String {
    format!("{n} {} rodando", noun(n))
}

fn continues(n: usize) -> String {
    if n == 1 {
        format!("{n} {} continua rodando e volta quando você abrir", noun(n))
    } else {
        format!(
            "{n} {} continuam rodando e voltam quando você abrir",
            noun(n)
        )
    }
}

fn ends(n: usize) -> String {
    if n == 1 {
        format!("{n} {} é encerrado.", noun(n))
    } else {
        format!("{n} {} são encerrados.", noun(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{AgentRunnerKind, AwaitingReason};

    fn agent() -> SessionKind {
        SessionKind::Agent {
            runner: AgentRunnerKind::ClaudeCode,
        }
    }

    fn idle() -> SessionStatus {
        SessionStatus::Idle { summary: None }
    }

    fn snap<'a>(kind: &'a SessionKind, status: &'a SessionStatus) -> Snapshot<'a> {
        Snapshot {
            kind,
            status,
            observed: None,
            agent_in_front: false,
            command_in_front: None,
        }
    }

    #[test]
    fn agent_counts_while_working_or_waiting_mid_turn() {
        let kind = agent();
        assert!(is_busy(&snap(&kind, &SessionStatus::Running)));
        let waiting = SessionStatus::AwaitingInput {
            hint: None,
            reason: AwaitingReason::Approval,
        };
        assert!(is_busy(&snap(&kind, &waiting)));
        assert!(!is_busy(&snap(&kind, &idle())));
        assert!(!is_busy(&snap(&kind, &SessionStatus::Exited { code: 0 })));
        let failed = SessionStatus::Failed { reason: "x".into() };
        assert!(!is_busy(&snap(&kind, &failed)));
    }

    #[test]
    fn shell_counts_only_with_a_command_in_front() {
        let kind = SessionKind::Shell;
        let status = SessionStatus::Running;
        let mut s = snap(&kind, &status);
        assert!(!is_busy(&s), "shell no prompt não conta");
        s.command_in_front = Some(false);
        assert!(!is_busy(&s));
        s.command_in_front = Some(true);
        assert!(is_busy(&s));
    }

    #[test]
    fn typed_agent_in_front_follows_the_agent_rule() {
        let kind = SessionKind::Shell;
        let status = idle();
        let mut s = snap(&kind, &status);
        s.agent_in_front = true;
        s.command_in_front = Some(true);
        assert!(!is_busy(&s), "agente digitado ocioso não conta");
        s.observed = Some(ObservedState::Running);
        assert!(is_busy(&s));
        s.observed = Some(ObservedState::Idle);
        let working = SessionStatus::Running;
        s.status = &working;
        assert!(is_busy(&s));
    }

    #[test]
    fn ssh_and_container_never_count() {
        let ssh = SessionKind::Ssh {
            host_id: "h".into(),
        };
        let container = SessionKind::Container {
            host_id: None,
            container_id: "c".into(),
        };
        for kind in [&ssh, &container] {
            let status = SessionStatus::Running;
            let mut s = snap(kind, &status);
            s.command_in_front = Some(true);
            assert!(!is_busy(&s));
        }
    }

    #[test]
    fn nothing_running_quits_without_asking() {
        assert_eq!(prompt(0, 0), None);
    }

    #[test]
    fn with_the_daemon_they_keep_running() {
        let p = prompt(1, 0).unwrap();
        assert_eq!(p.title, "Sair do TYBA?");
        assert_eq!(
            p.message,
            "1 agente/comando continua rodando e volta quando você abrir."
        );
        assert_eq!(
            prompt(3, 0).unwrap().message,
            "3 agentes/comandos continuam rodando e voltam quando você abrir."
        );
    }

    #[test]
    fn without_the_daemon_they_end() {
        let p = prompt(0, 1).unwrap();
        assert_eq!(p.title, "Sair do TYBA?");
        assert_eq!(p.message, "Isso encerra 1 agente/comando rodando.");
        assert_eq!(
            prompt(0, 2).unwrap().message,
            "Isso encerra 2 agentes/comandos rodando."
        );
    }

    #[test]
    fn mixed_says_both() {
        assert_eq!(
            prompt(2, 1).unwrap().message,
            "2 agentes/comandos continuam rodando e voltam quando você abrir; \
             1 agente/comando é encerrado."
        );
    }
}
