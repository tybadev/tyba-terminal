//! "Negar" no aviso do sistema: o único botão de ação do aviso de que o agente
//! pediu permissão no prompt nativo dele (decisão do dono, 2026-11-30).
//!
//! Clicar manda `Esc` ao PTY da sessão, e só se o token do aviso ainda vale e
//! a sessão ainda está num prompt nativo. O token é anulado a cada prompt
//! nativo novo e a cada escrita no PTY da sessão (o dono respondeu no
//! terminal). Limite: no caminho do plugin (claude cru), se o prompt seguinte
//! abrir sem nenhuma escrita entre os dois e sem passar pela abertura de
//! prompt novo, o token pode negar esse prompt seguinte — o lado seguro.
//! Aprovar não existe aqui: continua no terminal.
//!
//! O aviso não leva a sessão: leva um token aleatório que só este processo
//! conhece ([`DenyTokens`]). Um aviso de outra execução, um identificador
//! forjado ou um aviso de um pedido que já fechou não acham token e não fazem
//! nada.

use std::collections::HashMap;

use uuid::Uuid;

use crate::session::SessionId;

/// Identificador da categoria do aviso que ganha o botão.
pub const CATEGORY_ID: &str = "tyba.native-prompt";
/// Identificador da ação "Negar".
pub const ACTION_ID: &str = "tyba.deny";
/// Prefixo do identificador do aviso (`tyba.deny.<token>`).
const REQUEST_PREFIX: &str = "tyba.deny.";

/// O rótulo de fábrica, até o webview mandar o do idioma escolhido.
pub const DEFAULT_LABEL: &str = "Negar";
const LABEL_MAX_CHARS: usize = 24;

/// O identificador do aviso que carrega `token`.
pub fn request_identifier(token: Uuid) -> String {
    format!("{REQUEST_PREFIX}{}", token.hyphenated())
}

/// O token de um identificador de aviso, só na forma exata que
/// [`request_identifier`] escreve. Qualquer outra coisa é `None`.
pub fn parse_request_identifier(raw: &str) -> Option<Uuid> {
    let token = raw.strip_prefix(REQUEST_PREFIX)?;
    let parsed = Uuid::parse_str(token).ok()?;
    // `parse_str` aceita outras grafias (sem hífen, `urn:`, chaves): só a
    // nossa passa.
    (parsed.hyphenated().to_string() == token).then_some(parsed)
}

/// O rótulo do botão vindo do webview: uma linha curta. `None` = ignorar.
pub fn sanitize_label(raw: &str) -> Option<String> {
    let label = raw.trim();
    if label.is_empty() || label.chars().any(char::is_control) {
        return None;
    }
    Some(label.chars().take(LABEL_MAX_CHARS).collect())
}

/// Tokens vivos: no máximo um por sessão, o do aviso do prompt aberto agora.
#[derive(Debug, Default)]
pub struct DenyTokens(parking_lot::Mutex<HashMap<Uuid, SessionId>>);

impl DenyTokens {
    /// O aviso da sessão deixa de valer. Devolve os tokens anulados (para
    /// tirar o aviso da Central).
    pub fn void(&self, session: SessionId) -> Vec<Uuid> {
        let mut voided = Vec::new();
        self.0.lock().retain(|token, s| {
            let keep = *s != session;
            if !keep {
                voided.push(*token);
            }
            keep
        });
        voided
    }

    /// O token do aviso que vai sair agora para o prompt aberto da sessão.
    pub fn issue(&self, session: SessionId) -> Uuid {
        let token = Uuid::new_v4();
        let mut map = self.0.lock();
        map.retain(|_, s| *s != session);
        map.insert(token, session);
        token
    }

    /// O clique em "Negar": a sessão do token, uma vez só.
    pub fn redeem(&self, token: Uuid) -> Option<SessionId> {
        self.0.lock().remove(&token)
    }
}

/// Os tokens do app (um só, como a janela).
pub fn tokens() -> &'static DenyTokens {
    static TOKENS: std::sync::OnceLock<DenyTokens> = std::sync::OnceLock::new();
    TOKENS.get_or_init(DenyTokens::default)
}

/// Um prompt nativo abriu na sessão: o aviso de um prompt anterior deixa de
/// valer, saia ou não aviso para este.
pub fn prompt_opened(session: SessionId) {
    void_and_withdraw(session);
}

/// Alguém escreveu no PTY da sessão (tecla do dono, colagem, input rico, fila,
/// `tyba send`/`run`, parar o turno…). Responder ao prompt nativo não dispara
/// hook, e o status fica no prompt até a ferramenta aprovada acabar: sem isto
/// o "Negar" velho interromperia a ferramenta que o dono acabou de aprovar.
/// Qualquer escrita anula, do dono ou não: é o lado seguro.
pub fn owner_input(session: SessionId) {
    void_and_withdraw(session);
}

fn void_and_withdraw(session: SessionId) {
    let voided = tokens().void(session);
    #[cfg(target_os = "macos")]
    if !voided.is_empty() {
        super::deny_macos::withdraw(&voided);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = voided;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_round_trips_only_in_our_exact_form() {
        let token = Uuid::new_v4();
        let id = request_identifier(token);
        assert_eq!(parse_request_identifier(&id), Some(token));
        let bare = token.simple().to_string();
        for bad in [
            String::new(),
            "tyba.deny.".to_string(),
            token.hyphenated().to_string(),
            format!("tyba.deny.{bare}"),
            format!("tyba.deny.{{{token}}}"),
            format!("tyba.deny.urn:uuid:{token}"),
            format!(
                "tyba.deny.{}",
                token.hyphenated().to_string().to_uppercase()
            ),
            format!("{id} "),
            format!("x{id}"),
        ] {
            assert_eq!(parse_request_identifier(&bad), None, "{bad}");
        }
    }

    #[test]
    fn token_redeems_once_and_only_for_its_session() {
        let tokens = DenyTokens::default();
        let (a, b) = (SessionId::new_v4(), SessionId::new_v4());
        let ta = tokens.issue(a);
        let tb = tokens.issue(b);
        assert_eq!(tokens.redeem(ta), Some(a));
        assert_eq!(tokens.redeem(ta), None);
        assert_eq!(tokens.redeem(Uuid::new_v4()), None);
        assert_eq!(tokens.redeem(tb), Some(b));
    }

    #[test]
    fn a_new_prompt_voids_the_old_notice() {
        let tokens = DenyTokens::default();
        let (a, b) = (SessionId::new_v4(), SessionId::new_v4());
        let old = tokens.issue(a);
        let other = tokens.issue(b);
        // Outro prompt abriu em `a` sem aviso (sessão na tela, aviso desligado).
        tokens.void(a);
        assert_eq!(tokens.redeem(old), None);
        // A outra sessão não perde o dela.
        assert_eq!(tokens.redeem(other), Some(b));
    }

    #[test]
    fn owner_input_after_the_prompt_voids_the_notice() {
        let tokens = DenyTokens::default();
        let a = SessionId::new_v4();
        // prompt abre → aviso → o dono responde no terminal → Negar recusado.
        tokens.void(a);
        let token = tokens.issue(a);
        assert_eq!(tokens.void(a), vec![token]);
        assert_eq!(tokens.redeem(token), None);
        // prompt abre → aviso → nenhum input → Negar passa.
        tokens.void(a);
        let token = tokens.issue(a);
        assert_eq!(tokens.redeem(token), Some(a));
        // sem token vivo, anular não devolve nada (nada a tirar da Central).
        assert!(tokens.void(a).is_empty());
    }

    #[test]
    fn writing_to_the_pane_voids_its_notice_and_only_its() {
        let (a, b) = (SessionId::new_v4(), SessionId::new_v4());
        let ta = tokens().issue(a);
        let tb = tokens().issue(b);
        owner_input(a);
        assert_eq!(tokens().redeem(ta), None);
        assert_eq!(tokens().redeem(tb), Some(b));
    }

    #[test]
    fn a_new_notice_replaces_the_old_one_of_the_same_session() {
        let tokens = DenyTokens::default();
        let a = SessionId::new_v4();
        let old = tokens.issue(a);
        let new = tokens.issue(a);
        assert_eq!(tokens.redeem(old), None);
        assert_eq!(tokens.redeem(new), Some(a));
    }

    #[test]
    fn label_is_one_short_line() {
        assert_eq!(sanitize_label("  Deny "), Some("Deny".into()));
        assert_eq!(sanitize_label(""), None);
        assert_eq!(sanitize_label("   "), None);
        assert_eq!(sanitize_label("Ne\ngar"), None);
        assert_eq!(sanitize_label("\u{1b}[31m"), None);
        assert_eq!(
            sanitize_label(&"x".repeat(100)).unwrap().chars().count(),
            24
        );
    }
}
