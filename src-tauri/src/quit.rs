//! ⌘Q pergunta antes de sair quando há agente ou comando rodando.
//!
//! Só a decisão mora aqui, pura: quem coleta o que o core sabe de cada
//! sessão e abre o diálogo nativo é o `lib.rs` (`ask_quit`).
//!
//! "Rodando" usa só o que o core já sabe, sem detector novo:
//! - régua de agente: com palpite de tela (`observed` com estado), ele
//!   decide — `Running` ou `AwaitingInput`. Sem palpite, decide o hook:
//!   `AwaitingInput` conta; `Running` só com turno aberto (`turn_open`, ligado
//!   no `UserPromptSubmit`) ou subagente trabalhando. Toda sessão nasce
//!   `Running` e só sai disso no primeiro `Stop`: sem essa trava, um agente
//!   parado antes do primeiro turno (ou o Retomar, que sobe sem prompt)
//!   contaria como rodando.
//! - sessão de agente aberta pelo TYBA: a régua de agente. Não recebe palpite
//!   de tela (`apply_observed` recusa), então é sempre o hook. Runner
//!   `Custom` não tem hook nem turno: vale o `status` cru.
//! - shell com agente digitado na frente do terminal (o mesmo teste do
//!   `tyba send`): a régua de agente.
//! - shell sem agente na frente: o grupo de processos na frente do terminal
//!   não é o do shell (`foreground_group != leader_pid`) — há um comando em
//!   primeiro plano (`ssh` digitado inclusive). Não depende de OSC 133, então
//!   vale para shell sem a integração.
//! - sessão de nó Processo do Orbit em run aberto: conta enquanto viva. O
//!   `bash -lc` é o líder e fica na frente, então o teste acima não a vê.
//! - sessões SSH e de contêiner não contam: o processo da frente é a própria
//!   conexão, e o core não vê o que roda do outro lado.
//! - sessão no daemon de um host (R2): conta o agente que o observador de
//!   tela vê trabalhando, e o diálogo diz que ela continua no servidor (o
//!   ⌘Q só a desanexa).

use crate::session::{AgentRunnerKind, ObservedState, SessionKind, SessionStatus};

/// Id do item "Encerrar" do menu: o clique cai em `ask_quit` e nunca vai ao
/// front.
pub const QUIT_MENU_ID: &str = "tyba:quit";

/// Id do item "Encerrar todas as sessões" (D6): o clique cai em
/// `ask_kill_all` (no `lib.rs`) e nunca vai ao front. O front monta o item
/// com este id (`src/lib/appMenu.ts`).
pub const KILL_ALL_MENU_ID: &str = "tyba:killAllSessions";

/// O que o core sabe de uma sessão viva na hora do ⌘Q.
pub struct Snapshot<'a> {
    pub kind: &'a SessionKind,
    pub status: &'a SessionStatus,
    pub observed: Option<ObservedState>,
    pub turn_open: bool,
    pub subagents_working: bool,
    /// Shell: um agente digitado está na frente do terminal.
    pub agent_in_front: bool,
    /// Shell: o grupo na frente do terminal não é o do shell. `None` quando
    /// não dá para saber (processo morto).
    pub command_in_front: Option<bool>,
    /// A sessão é de um nó Processo de um run aberto do Orbit.
    pub orbit_process: bool,
}

pub fn is_busy(s: &Snapshot) -> bool {
    if matches!(
        s.status,
        SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
    ) {
        return false;
    }
    if s.orbit_process {
        return true;
    }
    match s.kind {
        SessionKind::Agent {
            runner: AgentRunnerKind::Custom(_),
        } => matches!(
            s.status,
            SessionStatus::Running | SessionStatus::AwaitingInput { .. }
        ),
        SessionKind::Agent { .. } => agent_working(s),
        SessionKind::Shell if s.agent_in_front => agent_working(s),
        SessionKind::Shell => s.command_in_front == Some(true),
        SessionKind::Ssh { .. } | SessionKind::Container { .. } => false,
        // R2 bloco 6: o pid de lá não é desta máquina; conta só o agente que
        // o observador de tela vê trabalhando (sem hook no servidor). O ⌘Q
        // não o encerra: ele segue no servidor ([`prompt`]).
        SessionKind::Remote { .. } => s
            .observed
            .is_some_and(|o| matches!(o, ObservedState::Running | ObservedState::AwaitingInput)),
    }
}

fn agent_working(s: &Snapshot) -> bool {
    match s.observed {
        Some(state) => matches!(state, ObservedState::Running | ObservedState::AwaitingInput),
        None => match s.status {
            SessionStatus::AwaitingInput { .. } => true,
            SessionStatus::Running => s.turn_open || s.subagents_working,
            _ => false,
        },
    }
}

/// Divide as sessões rodando entre as que seguem vivas no daemon (`kept`) e
/// as que morrem no `kill_all` (`killed`). `remote`: cada sessão rodando
/// sobrevive no daemon (`PtyPool::survives_quit`, as do Orbit inclusive)?
/// Sem daemon (não subiu), nenhuma sobrevive.
pub fn split(remote: &[bool]) -> (usize, usize) {
    let kept = remote.iter().filter(|r| **r).count();
    (kept, remote.len() - kept)
}

#[derive(Debug, PartialEq, Eq)]
pub struct QuitPrompt {
    pub title: &'static str,
    pub message: String,
}

/// `kept`: rodando numa sessão que mora no daemon (segue viva e volta).
/// `killed`: rodando numa sessão que morre com o app. `on_host`: rodando
/// numa sessão do daemon de um host SSH (R2 bloco 6) — o ⌘Q só a desanexa e
/// ela continua no servidor. Nada rodando = `None`, e o ⌘Q fecha direto.
pub fn prompt(kept: usize, killed: usize, on_host: usize) -> Option<QuitPrompt> {
    let mut message = match (kept, killed) {
        (0, 0) => String::new(),
        (kept, 0) => format!("{}.", continues(kept)),
        (0, killed) => format!("Isso encerra {}.", running(killed)),
        (kept, killed) => format!("{}; {}", continues(kept), ends(killed)),
    };
    if on_host > 0 {
        if !message.is_empty() {
            message.push(' ');
        }
        message.push_str(&format!("{}.", on_server(on_host)));
    }
    if message.is_empty() {
        return None;
    }
    Some(QuitPrompt {
        title: "Sair do TYBA?",
        message,
    })
}

/// Os botões da confirmação. O padrão (Return) é [`KILL_ALL_CANCEL`]: na
/// dúvida, nada morre.
pub const KILL_ALL_END: &str = "Encerrar";
pub const KILL_ALL_CANCEL: &str = "Cancelar";

/// O dono confirmou? Só o clique em [`KILL_ALL_END`]: Return, Esc ou fechar o
/// diálogo cancelam.
pub fn kill_all_confirmed(clicked: Option<&str>) -> bool {
    clicked == Some(KILL_ALL_END)
}

/// A confirmação do "Encerrar todas as sessões" (D6). `own`: sessões
/// abertas deste TYBA (grade e Orbit), sem as SSH; `previous`: as que seguem
/// rodando num daemon de versão anterior; `ssh`: as SSH abertas, que ficam de
/// fora (o tmux segue no host; fechar a aba é que o encerra); `on_host`: as
/// abas de sessão no daemon de um host (R2, decisão 7), que também ficam de
/// fora. Nada a encerrar = `None`, e o clique não faz nada.
pub fn kill_all_prompt(
    own: usize,
    previous: usize,
    ssh: usize,
    on_host: usize,
) -> Option<QuitPrompt> {
    let this = |n: usize| {
        format!(
            "{} deste TYBA: terminais e agentes, inclusive os do Orbit (os runs param)",
            sessions(n)
        )
    };
    let older = |n: usize| {
        let verb = if n == 1 { "segue" } else { "seguem" };
        format!(
            "{} que {verb} rodando numa versão anterior do TYBA",
            sessions(n)
        )
    };
    let mut message = match (own, previous) {
        (0, 0) => return None,
        (own, 0) => format!("Isso encerra {}.", this(own)),
        (0, previous) => format!("Isso encerra {}.", older(previous)),
        (own, previous) => format!("Isso encerra {}; e {}.", this(own), older(previous)),
    };
    if ssh > 0 {
        let (verb, noun) = if ssh == 1 {
            ("segue", "A sessão SSH")
        } else {
            ("seguem", "As sessões SSH")
        };
        message.push_str(&format!(
            " {noun} {verb} rodando no host: para encerrar, feche a aba."
        ));
    }
    if on_host > 0 {
        let (verb, noun) = if on_host == 1 {
            ("segue", "A sessão no servidor")
        } else {
            ("seguem", "As sessões no servidor")
        };
        message.push_str(&format!(
            " {noun} {verb} rodando lá: para encerrar, feche a aba."
        ));
    }
    Some(QuitPrompt {
        title: "Encerrar todas as sessões?",
        message,
    })
}

fn sessions(n: usize) -> String {
    if n == 1 {
        "1 sessão".into()
    } else {
        format!("{n} sessões")
    }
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

fn on_server(n: usize) -> String {
    if n == 1 {
        format!("{n} {} continua rodando no servidor", noun(n))
    } else {
        format!("{n} {} continuam rodando no servidor", noun(n))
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
    use crate::session::AwaitingReason;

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
            turn_open: false,
            subagents_working: false,
            agent_in_front: false,
            command_in_front: None,
            orbit_process: false,
        }
    }

    #[test]
    fn agent_counts_while_working_or_waiting_mid_turn() {
        let kind = agent();
        let running = SessionStatus::Running;
        let mut s = snap(&kind, &running);
        s.turn_open = true;
        assert!(is_busy(&s));
        s.turn_open = false;
        s.subagents_working = true;
        assert!(is_busy(&s), "subagente trabalhando conta");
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

    /// Toda sessão nasce `Running`: o agente aberto sem prompt (Retomar)
    /// fica assim, parado, até o primeiro `Stop`.
    #[test]
    fn agent_born_running_without_a_turn_does_not_count() {
        let kind = agent();
        let running = SessionStatus::Running;
        assert!(!is_busy(&snap(&kind, &running)));
    }

    /// OpenCode (b6): com o plugin dos hooks ele segue a régua do Claude e
    /// do Codex — conta com turno aberto, não no `Running` de nascença nem
    /// depois do `Stop` —, e não o status cru do runner custom.
    #[test]
    fn opencode_agent_follows_the_hook_like_claude() {
        let kind = SessionKind::Agent {
            runner: AgentRunnerKind::Opencode,
        };
        let running = SessionStatus::Running;
        let mut s = snap(&kind, &running);
        assert!(!is_busy(&s), "Running de nascença sem turno não conta");
        s.turn_open = true;
        assert!(is_busy(&s));
        assert!(!is_busy(&snap(&kind, &idle())));
    }

    #[test]
    fn custom_agent_follows_the_raw_status() {
        let kind = SessionKind::Agent {
            runner: AgentRunnerKind::Custom("x".into()),
        };
        assert!(is_busy(&snap(&kind, &SessionStatus::Running)));
        assert!(!is_busy(&snap(&kind, &idle())));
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

    /// `claude` digitado e parado no prompt antes do primeiro turno (ou
    /// depois de um Ctrl-C): o shell ainda está no `Running` de nascença, e o
    /// palpite de tela diz `Idle`. O palpite vence.
    #[test]
    fn typed_agent_in_front_the_screen_guess_wins_over_the_hook() {
        let kind = SessionKind::Shell;
        let born = SessionStatus::Running;
        let mut s = snap(&kind, &born);
        s.agent_in_front = true;
        s.command_in_front = Some(true);
        s.observed = Some(ObservedState::Idle);
        assert!(!is_busy(&s), "Running velho não vence observed Idle");
        s.turn_open = true;
        assert!(!is_busy(&s), "com palpite, o hook não decide");
        s.observed = Some(ObservedState::Running);
        assert!(is_busy(&s));
        s.observed = Some(ObservedState::AwaitingInput);
        assert!(is_busy(&s));
    }

    #[test]
    fn typed_agent_without_a_guess_follows_the_hook() {
        let kind = SessionKind::Shell;
        let born = SessionStatus::Running;
        let mut s = snap(&kind, &born);
        s.agent_in_front = true;
        s.command_in_front = Some(true);
        assert!(!is_busy(&s), "Running de nascença sem turno não conta");
        s.turn_open = true;
        assert!(is_busy(&s));
        let stopped = idle();
        s.status = &stopped;
        assert!(!is_busy(&s));
    }

    #[test]
    fn orbit_process_node_counts_while_alive() {
        let kind = SessionKind::Shell;
        let status = SessionStatus::Running;
        let mut s = snap(&kind, &status);
        s.command_in_front = Some(false);
        assert!(!is_busy(&s), "bash -lc na frente: o shell não vê o comando");
        s.orbit_process = true;
        assert!(is_busy(&s));
        let exited = SessionStatus::Exited { code: 0 };
        s.status = &exited;
        assert!(!is_busy(&s));
    }

    #[test]
    fn split_keeps_only_daemon_sessions() {
        assert_eq!(split(&[]), (0, 0));
        assert_eq!(split(&[true, true, false]), (2, 1));
        assert_eq!(split(&[false, false]), (0, 2));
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

    /// R2 bloco 6: a aba de host conta só com agente visto trabalhando pela
    /// tela (o pid de lá não é desta máquina), e o ⌘Q diz que ela continua
    /// no servidor.
    #[test]
    fn host_sessions_count_by_the_screen_and_continue_on_the_server() {
        let kind = SessionKind::Remote {
            host_id: "h".into(),
        };
        let status = SessionStatus::Running;
        let mut s = snap(&kind, &status);
        s.command_in_front = Some(true);
        s.turn_open = true;
        assert!(!is_busy(&s), "sem palpite de tela, nada conta");
        s.observed = Some(ObservedState::Idle);
        assert!(!is_busy(&s));
        s.observed = Some(ObservedState::Running);
        assert!(is_busy(&s));
        s.observed = Some(ObservedState::AwaitingInput);
        assert!(is_busy(&s));

        assert_eq!(
            prompt(0, 0, 1).unwrap().message,
            "1 agente/comando continua rodando no servidor."
        );
        assert_eq!(
            prompt(1, 1, 2).unwrap().message,
            "1 agente/comando continua rodando e volta quando você abrir; \
             1 agente/comando é encerrado. 2 agentes/comandos continuam rodando no servidor."
        );
    }

    #[test]
    fn host_sessions_stay_out_of_end_all_and_the_prompt_says_so() {
        assert_eq!(kill_all_prompt(0, 0, 0, 2), None, "nada a encerrar");
        assert_eq!(
            kill_all_prompt(1, 0, 1, 1).unwrap().message,
            "Isso encerra 1 sessão deste TYBA: terminais e agentes, inclusive os do Orbit \
             (os runs param). A sessão SSH segue rodando no host: para encerrar, feche a aba. \
             A sessão no servidor segue rodando lá: para encerrar, feche a aba."
        );
        assert!(kill_all_prompt(1, 0, 0, 3)
            .unwrap()
            .message
            .ends_with("As sessões no servidor seguem rodando lá: para encerrar, feche a aba."));
    }

    #[test]
    fn only_the_end_button_ends_all() {
        assert!(kill_all_confirmed(Some(KILL_ALL_END)));
        assert!(!kill_all_confirmed(Some(KILL_ALL_CANCEL)));
        assert!(!kill_all_confirmed(None), "Esc ou fechar não encerram");
    }

    #[test]
    fn ssh_sessions_stay_out_and_the_prompt_says_so() {
        assert_eq!(kill_all_prompt(0, 0, 2, 0), None, "só SSH: nada a encerrar");
        assert_eq!(
            kill_all_prompt(1, 0, 1, 0).unwrap().message,
            "Isso encerra 1 sessão deste TYBA: terminais e agentes, inclusive os do Orbit \
             (os runs param). A sessão SSH segue rodando no host: para encerrar, feche a aba."
        );
        assert!(kill_all_prompt(1, 0, 2, 0)
            .unwrap()
            .message
            .ends_with("As sessões SSH seguem rodando no host: para encerrar, feche a aba."));
    }

    #[test]
    fn kill_all_counts_this_tyba_and_the_previous_version() {
        assert_eq!(kill_all_prompt(0, 0, 0, 0), None);
        let p = kill_all_prompt(1, 0, 0, 0).unwrap();
        assert_eq!(p.title, "Encerrar todas as sessões?");
        assert_eq!(
            p.message,
            "Isso encerra 1 sessão deste TYBA: terminais e agentes, inclusive os do Orbit \
             (os runs param)."
        );
        assert_eq!(
            kill_all_prompt(0, 2, 0, 0).unwrap().message,
            "Isso encerra 2 sessões que seguem rodando numa versão anterior do TYBA."
        );
        assert_eq!(
            kill_all_prompt(3, 1, 0, 0).unwrap().message,
            "Isso encerra 3 sessões deste TYBA: terminais e agentes, inclusive os do Orbit \
             (os runs param); e 1 sessão que segue rodando numa versão anterior do TYBA."
        );
    }

    #[test]
    fn nothing_running_quits_without_asking() {
        assert_eq!(prompt(0, 0, 0), None);
    }

    #[test]
    fn with_the_daemon_they_keep_running() {
        let p = prompt(1, 0, 0).unwrap();
        assert_eq!(p.title, "Sair do TYBA?");
        assert_eq!(
            p.message,
            "1 agente/comando continua rodando e volta quando você abrir."
        );
        assert_eq!(
            prompt(3, 0, 0).unwrap().message,
            "3 agentes/comandos continuam rodando e voltam quando você abrir."
        );
    }

    #[test]
    fn without_the_daemon_they_end() {
        let p = prompt(0, 1, 0).unwrap();
        assert_eq!(p.title, "Sair do TYBA?");
        assert_eq!(p.message, "Isso encerra 1 agente/comando rodando.");
        assert_eq!(
            prompt(0, 2, 0).unwrap().message,
            "Isso encerra 2 agentes/comandos rodando."
        );
    }

    #[test]
    fn mixed_says_both() {
        assert_eq!(
            prompt(2, 1, 0).unwrap().message,
            "2 agentes/comandos continuam rodando e voltam quando você abrir; \
             1 agente/comando é encerrado."
        );
    }
}
