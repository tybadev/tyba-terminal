//! A pasta que o pane mostra, e de onde ela vem.
//!
//! Duas fontes:
//! - o `OSC 7` do prompt, a cada `precmd` — o shell dizendo onde está;
//! - a pasta real do agente, lida do kernel **uma vez por detecção** (o pid do
//!   agente apareceu ou trocou), e só com o agente na frente do terminal e
//!   rodando ([`offers_process_cwd`]). Cobre o `cd x && claude` numa linha só:
//!   o `precmd` não roda entre o `cd` e o agente, e o pane ficava na pasta de
//!   antes. Lida a cada tick, um agente suspenso (Ctrl+Z) ou em segundo plano
//!   desfaria o `cd` que o shell fez depois.
//!
//! A pasta do processo é física (`/private/tmp/demo`, o alvo do symlink) e a
//! do `OSC 7` é lógica (`/tmp/demo`, `~/proj`): a do processo só troca o que o
//! pane mostra quando o **canônico** difere — senão o rótulo mudaria a cada
//! agente aberto. Evento só sai quando o que a tela mostra muda: o `OSC 7`
//! repetido de todo prompt não atravessa o IPC.
//!
//! As duas são só de exibição e passam pela mesma régua do `OSC 7`
//! ([`crate::status::display_cwd`]).

use std::path::Path;

use super::SessionCwdPayload;

#[derive(Debug, Default)]
pub(crate) struct PaneCwd {
    shown: Option<SessionCwdPayload>,
}

impl PaneCwd {
    /// Uma leitura do `OSC 7`. Devolve o payload a emitir quando muda o que o
    /// pane mostra; `None` quando a tela já mostra isto.
    pub(crate) fn offer(&mut self, payload: SessionCwdPayload) -> Option<SessionCwdPayload> {
        if self.shown.as_ref() == Some(&payload) {
            return None;
        }
        self.shown = Some(payload.clone());
        Some(payload)
    }

    /// Uma leitura da pasta do processo: só troca o que o pane mostra quando
    /// o canônico difere — a mesma pasta por outro caminho fica com o nome
    /// lógico que o shell deu.
    pub(crate) fn offer_process(
        &mut self,
        payload: SessionCwdPayload,
    ) -> Option<SessionCwdPayload> {
        if self
            .shown
            .as_ref()
            .is_some_and(|shown| shown.canonical == payload.canonical)
        {
            return None;
        }
        self.offer(payload)
    }

    pub(crate) fn shown(&self) -> Option<&SessionCwdPayload> {
        self.shown.as_ref()
    }
}

/// A pasta lida do processo, pronta para o pane — ou `None` quando ela não
/// existe mais: o `readlink` do Linux devolve `"/x (deleted)"` para a pasta
/// apagada, e o macOS ainda dá o caminho velho. O canônico tem de resolver.
pub(crate) fn process_payload(dir: &Path) -> Option<SessionCwdPayload> {
    let text = dir.to_str()?;
    if text.ends_with(" (deleted)") {
        return None;
    }
    let dir = crate::status::display_cwd(text)?;
    let canonical = std::fs::canonicalize(&dir).ok()?;
    Some(SessionCwdPayload {
        cwd: text.to_string(),
        canonical: canonical.to_string_lossy().into_owned(),
    })
}

/// A pasta do processo do agente recém-detectado vai para o pane? Só com o
/// grupo do agente na frente do terminal (`in_front`) e o agente rodando
/// (`stopped`). `None` é "não deu para conferir", e aí não vai. "Uma vez por
/// detecção" é de quem chama: só pergunta para a detecção nova do tick.
pub(crate) fn offers_process_cwd(in_front: Option<bool>, stopped: Option<bool>) -> bool {
    in_front == Some(true) && stopped == Some(false)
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
        assert_eq!(pane.offer_process(at("/repos/web")), Some(at("/repos/web")));
        assert_eq!(pane.offer_process(at("/repos/web")), None);
    }

    /// `(cd ../web && claude)`: o agente sai e o prompt volta na pasta de
    /// antes. O `OSC 7` repete o que já tinha dito — e ainda assim é ele que
    /// vale, porque é o mais recente.
    #[test]
    fn the_prompt_wins_back_when_it_comes_after_the_agent() {
        let mut pane = PaneCwd::default();
        pane.offer(at("/repos/api")); // OSC 7
        pane.offer_process(at("/repos/web")); // processo do agente
        assert_eq!(pane.offer(at("/repos/api")), Some(at("/repos/api"))); // OSC 7 de novo
        assert_eq!(pane.shown(), Some(&at("/repos/api")));
    }

    /// `/tmp/demo` no macOS é `/private/tmp/demo`; `~/proj` symlink é o alvo.
    /// A mesma pasta pelo caminho físico não troca o nome lógico do pane.
    #[test]
    fn the_process_path_with_the_same_canonical_keeps_the_logical_name() {
        let mut pane = PaneCwd::default();
        let logical = SessionCwdPayload {
            cwd: "/tmp/demo".into(),
            canonical: "/private/tmp/demo".into(),
        };
        pane.offer(logical.clone());
        assert_eq!(pane.offer_process(at("/private/tmp/demo")), None);
        assert_eq!(pane.shown(), Some(&logical));
        // Pasta de fato outra: troca.
        assert_eq!(
            pane.offer_process(at("/private/tmp/web")),
            Some(at("/private/tmp/web"))
        );
    }

    #[test]
    fn a_deleted_folder_of_the_process_is_not_offered() {
        assert_eq!(process_payload(Path::new("/x (deleted)")), None);
        let gone = std::env::temp_dir().join(format!("tyba-gone-{}", uuid::Uuid::new_v4()));
        assert_eq!(process_payload(&gone), None);
    }

    #[test]
    fn an_existing_folder_of_the_process_carries_its_canonical() {
        let here = std::env::temp_dir();
        let payload = process_payload(&here).expect("a pasta existe");
        assert_eq!(payload.cwd, here.to_string_lossy());
        assert_eq!(
            Path::new(&payload.canonical),
            std::fs::canonicalize(&here).unwrap()
        );
    }

    /// A regra da detecção: só com o agente na frente e rodando; na dúvida,
    /// não. (A "uma vez por detecção" é o `reconcile` do prober, testada em
    /// `lib.rs`.)
    #[test]
    fn the_process_folder_needs_the_agent_in_front_and_running() {
        assert!(offers_process_cwd(Some(true), Some(false)));
        assert!(!offers_process_cwd(Some(false), Some(false))); // segundo plano
        assert!(!offers_process_cwd(Some(true), Some(true))); // parado
        assert!(!offers_process_cwd(Some(false), Some(true))); // Ctrl+Z
        assert!(!offers_process_cwd(None, Some(false)));
        assert!(!offers_process_cwd(Some(true), None));
    }

    /// "Uma vez por detecção": o poll só pergunta pelas detecções novas que o
    /// `reconcile` devolve. O mesmo agente no tick seguinte não é mudança, e a
    /// pasta dele não volta a ser oferecida; um pid novo é detecção nova.
    #[test]
    fn the_process_folder_is_offered_once_per_detection() {
        use crate::agent::process_probe::{AgentProber, ProcRow};
        let offered = |prober: &AgentProber, session, rows: &[ProcRow]| {
            prober
                .reconcile(&[(session, 100)], rows)
                .iter()
                .filter(|(_, detected)| detected.is_some())
                .filter(|_| offers_process_cwd(Some(true), Some(false)))
                .count()
        };
        let claude = |pid| ProcRow {
            pid,
            ppid: 100,
            comm: "claude".into(),
            start_ms: u64::from(pid),
        };
        let prober = AgentProber::default();
        let session = crate::session::SessionId::new_v4();
        assert_eq!(offered(&prober, session, &[claude(200)]), 1);
        assert_eq!(offered(&prober, session, &[claude(200)]), 0);
        assert_eq!(offered(&prober, session, &[claude(200)]), 0);
        assert_eq!(offered(&prober, session, &[claude(300)]), 1);
    }
}
