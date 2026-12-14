//! R2 bloco 5c: a volta de uma sessão de host cuja conexão caiu. Pura: o
//! relógio entra por parâmetro, e quem espera, sonda e religa é o driver
//! (`lib.rs`).
//!
//! Mesmas esperas e mesmo prazo do Cano (1-2-4-8-16-30 s, 5 min), mas
//! máquina própria: a do Cano classifica o stderr do `ssh` e o marco de
//! login do tmux, que aqui não existem. A sonda é `Links::connect` + `list`
//! (+ o `attach` quando dá): mesmo daemon da queda e o id na lista → a
//! sessão volta no mesmo id, com replay; outro daemon ou o id fora da lista
//! → a sessão não existe mais (a aba termina como saída); sem conexão →
//! espera e tenta de novo.

use std::time::{Duration, Instant};

use crate::session::cano::{BACKOFF_SECS, RECONNECT_DEADLINE};
use crate::session::ConnectionState;

/// O que a sonda achou.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Religada: o mesmo daemon tinha o id, e o `attach` subiu.
    Back,
    /// O daemon de agora é outro, ou não tem mais o id.
    Gone,
    /// Sem conexão com o host (ou o `attach` falhou): tentar de novo.
    Unreachable,
    /// A sessão está viva lá, mas outro TYBA está ligado a ela (no boot,
    /// a segunda instância no mesmo banco): não religa sozinha; fica
    /// desligada à espera do "Reconectar" (R2 bloco 6).
    Elsewhere,
}

/// O que o driver tem de fazer depois de cada evento.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Nothing,
    /// Esperar `delay` e chamar [`Back::timer_fired`] com `token`.
    Wait {
        token: u64,
        delay: Duration,
    },
    /// Sondar e chamar [`Back::probed`] com `token`.
    Probe {
        token: u64,
    },
    /// A sessão não existe mais lá: a aba termina como saída e fica, com o
    /// histórico (quem fecha é o dono).
    Gone,
    /// Passou o prazo: a aba fica em `Dropped`, à espera do "Reconectar".
    GaveUp,
}

#[derive(Debug, Clone)]
pub struct Back {
    state: ConnectionState,
    /// Muda a cada decisão que espera resposta: timer ou sonda com token
    /// velho chegou atrasado e não vale mais.
    token: u64,
    started: Instant,
    /// Esperas já agendadas: índice do [`BACKOFF_SECS`].
    attempt: usize,
}

impl Back {
    /// A conexão caiu agora: primeira espera.
    pub fn dropped(now: Instant) -> (Self, Decision) {
        let mut back = Self {
            state: ConnectionState::Reconnecting,
            token: 0,
            started: now,
            attempt: 0,
        };
        let decision = back.schedule();
        (back, decision)
    }

    /// Boot (R2 bloco 6, decisão 6): a aba que o ⌘Q desanexou volta
    /// desligada. `auto` (host que autentica sem perguntar, com o "Retomar"
    /// do arranque): sonda já, com as esperas e o prazo da queda. Senão
    /// (host de senha sem master, ou o arranque que não retoma): fica em
    /// `Dropped`, sem sondar, até o "Reconectar" ([`Self::retry`]).
    pub fn booted(auto: bool, now: Instant) -> (Self, Decision) {
        let mut back = Self {
            state: ConnectionState::Dropped,
            token: 0,
            started: now,
            attempt: 0,
        };
        if !auto {
            return (back, Decision::Nothing);
        }
        back.state = ConnectionState::Connecting;
        let decision = Decision::Probe {
            token: back.next_token(),
        };
        (back, decision)
    }

    /// O dono de lá derrubou a conexão (gate do T7b, C1): fica em
    /// `Dropped`, sem esperar nem sondar, até o "Reconectar" deste lado
    /// ([`Self::retry`]).
    pub fn held(now: Instant) -> (Self, Decision) {
        Self::booted(false, now)
    }

    pub fn state(&self) -> ConnectionState {
        self.state
    }

    pub fn timer_fired(&mut self, token: u64, now: Instant) -> Decision {
        if token != self.token || self.state != ConnectionState::Reconnecting {
            return Decision::Nothing;
        }
        if self.deadline_passed(now) {
            self.state = ConnectionState::Dropped;
            return Decision::GaveUp;
        }
        self.state = ConnectionState::Connecting;
        Decision::Probe {
            token: self.next_token(),
        }
    }

    pub fn probed(&mut self, token: u64, verdict: Verdict, now: Instant) -> Decision {
        if token != self.token || self.state != ConnectionState::Connecting {
            return Decision::Nothing;
        }
        match verdict {
            Verdict::Back => {
                self.state = ConnectionState::Live;
                Decision::Nothing
            }
            Verdict::Gone => Decision::Gone,
            Verdict::Elsewhere => {
                self.state = ConnectionState::Dropped;
                Decision::GaveUp
            }
            Verdict::Unreachable if self.deadline_passed(now) => {
                self.state = ConnectionState::Dropped;
                Decision::GaveUp
            }
            Verdict::Unreachable => self.schedule(),
        }
    }

    /// "Reconectar" do dono. Depois do prazo: um ciclo novo, sondando já.
    /// No meio da espera (quadro 2c do RemotoR2, "Reconectar tenta já"):
    /// sonda agora no mesmo ciclo (mesmo prazo, mesmas esperas); o token
    /// novo tira a validade do timer que estava correndo. Já sondando: nada.
    pub fn retry(&mut self, now: Instant) -> Decision {
        match self.state {
            ConnectionState::Dropped => {
                self.started = now;
                self.attempt = 0;
            }
            ConnectionState::Reconnecting => {}
            _ => return Decision::Nothing,
        }
        self.state = ConnectionState::Connecting;
        Decision::Probe {
            token: self.next_token(),
        }
    }

    fn next_token(&mut self) -> u64 {
        self.token += 1;
        self.token
    }

    fn deadline_passed(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= RECONNECT_DEADLINE
    }

    fn schedule(&mut self) -> Decision {
        let secs = BACKOFF_SECS[self.attempt.min(BACKOFF_SECS.len() - 1)];
        self.attempt += 1;
        self.state = ConnectionState::Reconnecting;
        Decision::Wait {
            token: self.next_token(),
            delay: Duration::from_secs(secs),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_token(decision: &Decision) -> (u64, Duration) {
        match decision {
            Decision::Wait { token, delay } => (*token, *delay),
            other => panic!("esperava espera, veio {other:?}"),
        }
    }

    fn probe_token(decision: &Decision) -> u64 {
        match decision {
            Decision::Probe { token } => *token,
            other => panic!("esperava sonda, veio {other:?}"),
        }
    }

    #[test]
    fn derrubada_pelo_dono_nao_religa_sozinha_e_volta_no_reconectar() {
        let t0 = Instant::now();
        let (mut back, first) = Back::held(t0);
        assert_eq!(first, Decision::Nothing);
        assert_eq!(back.state(), ConnectionState::Dropped);
        // Nenhum timer vale: só o "Reconectar".
        assert_eq!(back.timer_fired(0, t0), Decision::Nothing);
        let token = probe_token(&back.retry(t0));
        assert_eq!(back.probed(token, Verdict::Back, t0), Decision::Nothing);
        assert_eq!(back.state(), ConnectionState::Live);
    }

    #[test]
    fn queda_espera_sonda_e_volta() {
        let t0 = Instant::now();
        let (mut back, first) = Back::dropped(t0);
        assert_eq!(back.state(), ConnectionState::Reconnecting);
        let (token, delay) = wait_token(&first);
        assert_eq!(delay, Duration::from_secs(1));
        let probe = probe_token(&back.timer_fired(token, t0 + delay));
        assert_eq!(back.state(), ConnectionState::Connecting);
        assert_eq!(
            back.probed(probe, Verdict::Back, t0 + delay),
            Decision::Nothing
        );
        assert_eq!(back.state(), ConnectionState::Live);
    }

    #[test]
    fn sem_conexao_as_esperas_do_cano_ate_o_prazo() {
        let t0 = Instant::now();
        let (mut back, mut decision) = Back::dropped(t0);
        let mut now = t0;
        let mut delays = Vec::new();
        loop {
            let (token, delay) = wait_token(&decision);
            delays.push(delay.as_secs());
            now += delay;
            match back.timer_fired(token, now) {
                Decision::GaveUp => break,
                fired => {
                    decision = back.probed(probe_token(&fired), Verdict::Unreachable, now);
                    if decision == Decision::GaveUp {
                        break;
                    }
                }
            }
        }
        assert_eq!(&delays[..7], &[1, 2, 4, 8, 16, 30, 30]);
        assert!(now - t0 >= RECONNECT_DEADLINE);
        assert_eq!(back.state(), ConnectionState::Dropped);
    }

    #[test]
    fn outro_daemon_ou_id_sumido_fecha_a_aba() {
        let t0 = Instant::now();
        let (mut back, first) = Back::dropped(t0);
        let probe = probe_token(&back.timer_fired(wait_token(&first).0, t0));
        assert_eq!(back.probed(probe, Verdict::Gone, t0), Decision::Gone);
    }

    #[test]
    fn token_velho_nao_vale() {
        let t0 = Instant::now();
        let (mut back, first) = Back::dropped(t0);
        let (token, _) = wait_token(&first);
        let probe = probe_token(&back.timer_fired(token, t0));
        assert_eq!(
            back.timer_fired(token, t0),
            Decision::Nothing,
            "já sondando"
        );
        assert_eq!(back.probed(probe + 1, Verdict::Back, t0), Decision::Nothing);
        assert_eq!(back.state(), ConnectionState::Connecting);
    }

    /// Boot (bloco 6, decisão 6): host que autentica sozinho sonda já, sem
    /// a primeira espera, e segue as esperas da queda se não chega.
    #[test]
    fn boot_com_chave_sonda_ja_e_segue_como_a_queda() {
        let t0 = Instant::now();
        let (mut back, first) = Back::booted(true, t0);
        assert_eq!(back.state(), ConnectionState::Connecting);
        let probe = probe_token(&first);
        let (_, delay) = wait_token(&back.probed(probe, Verdict::Unreachable, t0));
        assert_eq!(delay, Duration::from_secs(1));
        assert_eq!(back.state(), ConnectionState::Reconnecting);
    }

    /// Boot com host de senha (ou arranque sem "Retomar"): desligada, sem
    /// sondar nada, até o "Reconectar" (decisões 6 e 8).
    #[test]
    fn boot_de_senha_espera_o_reconectar() {
        let t0 = Instant::now();
        let (mut back, first) = Back::booted(false, t0);
        assert_eq!(first, Decision::Nothing);
        assert_eq!(back.state(), ConnectionState::Dropped);
        let probe = probe_token(&back.retry(t0));
        assert_eq!(back.state(), ConnectionState::Connecting);
        assert_eq!(back.probed(probe, Verdict::Back, t0), Decision::Nothing);
        assert_eq!(back.state(), ConnectionState::Live);
    }

    /// Gate do bloco 6: aberta em outro TYBA, a sonda do boot não religa;
    /// a aba fica desligada e o "Reconectar" do dono sonda de novo.
    #[test]
    fn aberta_em_outro_tyba_fica_desligada_ate_o_reconectar() {
        let t0 = Instant::now();
        let (mut back, first) = Back::booted(true, t0);
        assert_eq!(
            back.probed(probe_token(&first), Verdict::Elsewhere, t0),
            Decision::GaveUp
        );
        assert_eq!(back.state(), ConnectionState::Dropped);
        probe_token(&back.retry(t0));
        assert_eq!(back.state(), ConnectionState::Connecting);
    }

    #[test]
    fn reconectar_na_espera_sonda_ja_no_mesmo_ciclo() {
        let t0 = Instant::now();
        let (mut back, first) = Back::dropped(t0);
        let (timer, _) = wait_token(&first);
        let probe = probe_token(&back.retry(t0));
        assert_eq!(back.state(), ConnectionState::Connecting);
        assert_eq!(back.retry(t0), Decision::Nothing, "já sondando");
        assert_eq!(
            back.timer_fired(timer, t0),
            Decision::Nothing,
            "o timer de antes não vale"
        );
        // Sem conexão: segue as esperas do mesmo ciclo, sem prazo novo.
        let (_, delay) = wait_token(&back.probed(probe, Verdict::Unreachable, t0));
        assert_eq!(delay, Duration::from_secs(2));
        let late = t0 + RECONNECT_DEADLINE;
        let probe = probe_token(&back.retry(late));
        assert_eq!(
            back.probed(probe, Verdict::Unreachable, late),
            Decision::GaveUp
        );
    }

    #[test]
    fn reconectar_depois_do_prazo_recomeca_o_ciclo() {
        let t0 = Instant::now();
        let (mut back, first) = Back::dropped(t0);
        let late = t0 + RECONNECT_DEADLINE;
        assert_eq!(
            back.timer_fired(wait_token(&first).0, late),
            Decision::GaveUp
        );
        let probe = probe_token(&back.retry(late));
        assert_eq!(back.state(), ConnectionState::Connecting);
        let (_, delay) = wait_token(&back.probed(probe, Verdict::Unreachable, late));
        assert_eq!(delay, Duration::from_secs(1), "ciclo novo, prazo novo");
    }
}
