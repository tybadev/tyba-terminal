//! A pasta que o pane mostra, e de onde ela vem.
//!
//! Duas fontes, e vale a mais recente:
//! - o `OSC 7` do prompt, a cada `precmd` — o shell dizendo onde está;
//! - a pasta real do processo em primeiro plano quando há agente no pane (o
//!   agente; sem leitura, o shell), lida do kernel na detecção e a cada tick do
//!   poll de agente. Cobre o `cd x && claude` numa linha só: o `precmd` não
//!   roda entre o `cd` e o agente, e o pane ficava na pasta de antes.
//!
//! As duas são só de exibição (a do processo também: o processo escolhe a
//! própria pasta) e passam pela mesma régua do `OSC 7`
//! ([`crate::status::display_cwd`]). Evento só sai quando o que a tela mostra
//! muda — o `OSC 7` repetido de todo prompt não atravessa o IPC.

use super::SessionCwdPayload;

#[derive(Debug, Default)]
pub(crate) struct PaneCwd {
    shown: Option<SessionCwdPayload>,
}

impl PaneCwd {
    /// Uma leitura nova, de qualquer fonte. Devolve o payload a emitir quando
    /// muda o que o pane mostra; `None` quando a tela já mostra isto.
    pub(crate) fn offer(&mut self, payload: SessionCwdPayload) -> Option<SessionCwdPayload> {
        if self.shown.as_ref() == Some(&payload) {
            return None;
        }
        self.shown = Some(payload.clone());
        Some(payload)
    }

    pub(crate) fn shown(&self) -> Option<&SessionCwdPayload> {
        self.shown.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(dir: &str) -> SessionCwdPayload {
        SessionCwdPayload {
            cwd: dir.to_string(),
            canonical: dir.to_string(),
        }
    }

    #[test]
    fn the_first_reading_is_shown() {
        let mut pane = PaneCwd::default();
        assert_eq!(pane.offer(at("/repos/api")), Some(at("/repos/api")));
        assert_eq!(pane.shown(), Some(&at("/repos/api")));
    }

    #[test]
    fn the_prompt_repeating_the_same_folder_is_not_an_event() {
        let mut pane = PaneCwd::default();
        pane.offer(at("/repos/api"));
        assert_eq!(pane.offer(at("/repos/api")), None);
    }

    /// `cd ../web && claude` numa linha só: o último `OSC 7` foi o de antes do
    /// `cd`, e o processo do agente já está na pasta nova.
    #[test]
    fn the_agent_process_moves_the_pane_past_a_stale_prompt() {
        let mut pane = PaneCwd::default();
        pane.offer(at("/repos/api")); // OSC 7 do prompt
        assert_eq!(pane.offer(at("/repos/web")), Some(at("/repos/web"))); // processo
        assert_eq!(pane.offer(at("/repos/web")), None); // próximo tick
    }

    /// `(cd ../web && claude)`: o agente sai e o prompt volta na pasta de
    /// antes. O `OSC 7` repete o que já tinha dito — e ainda assim é ele que
    /// vale, porque é o mais recente.
    #[test]
    fn the_prompt_wins_back_when_it_comes_after_the_agent() {
        let mut pane = PaneCwd::default();
        pane.offer(at("/repos/api")); // OSC 7
        pane.offer(at("/repos/web")); // processo do agente
        assert_eq!(pane.offer(at("/repos/api")), Some(at("/repos/api"))); // OSC 7 de novo
        assert_eq!(pane.shown(), Some(&at("/repos/api")));
    }
}
