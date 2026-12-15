//! O registro de sessões pelo tailnet (S6): só leitura, e só a visão do
//! par.
//!
//! O `RegistryGet` do par não vai ao daemon pela conexão dele
//! ([`super::filter`]). O portão abre uma conexão própria, pede o `List` e o
//! `RegistryGet` e responde com [`peer_layout`]:
//!
//! - **Só quando a redação completa já vale** ([`RegistryServe`]): o boot do
//!   app terminou (os literais do Orbit das sessões que voltaram já estão
//!   carregados) e o layout deste app grava no registro do daemon. Antes
//!   disso, ou com a flag `sessions_in_daemon` desligada (o registro seria a
//!   cópia velha de outra execução), a leitura é recusada.
//! - **Só o que o par pode ver:** panes de PTY da grade (`Sweep::Never`, o
//!   mesmo recorte do `List` filtrado); os do Orbit saem, e a aba que fica
//!   sem pane sai junto ([`Layout::prune_ptys`]).
//! - **Só os campos que a lista precisa**, remontados campo a campo sem
//!   `..` (um campo novo no registro quebra a compilação aqui): rótulo da
//!   sessão e título da aba sem controle nem invisível, redigidos com a
//!   redação do app (literais do Orbit, impressões, padrões) e no teto do
//!   registro ([`peer_text`]); da tela
//!   opaca da aba (`view`), só o tipo (`diff`, `git`…). A pasta
//!   (`repo_root`), a cor, o grupo, o painel ao lado (`side_view`) e a
//!   configuração de abertura nunca saem.
//! - As mensagens ao par são fixas: nada do daemon, nenhum caminho.

use std::collections::HashSet;
use std::sync::Arc;

use tyba_ptyd::protocol::{
    read_frame, write_frame, Frame, PtyInfo, Reply, Request, Sweep, MAX_BODY_BYTES,
};
use tyba_registry::{Layout, Session, Tab};
use uuid::Uuid;

use tyba_redact::{cap_marks, composes, invisible};
use tyba_registry::layout::MAX_LABEL_BYTES;

use super::Gate;
use crate::session::redact::redact;
use crate::tailnet::identity::PublicKey;

/// O portão pode servir o registro agora? Ver o topo.
pub type RegistryServe = Arc<dyn Fn() -> bool + Send + Sync>;

/// O registro deste aparelho não está disponível pelo tailnet (flag
/// desligada, boot em curso, layout fora do daemon).
pub const REGISTRY_OFF: &str = "este aparelho não compartilha a lista de sessões agora";
/// O par pediu a lista acima da taxa ou com leituras demais em curso
/// ([`super::Limits::read_rate`], T8).
pub const REGISTRY_BUSY: &str = "pedidos demais da lista de sessões; tente de novo em instantes";
/// O daemon não respondeu, ou o registro não se lê.
pub const REGISTRY_FAILED: &str = "a lista de sessões deste aparelho não pôde ser lida";

/// Teto do tipo da tela de uma aba (`diff`, `git`, `files`…).
const MAX_VIEW_KIND: usize = 32;

/// Só o tipo da tela opaca (`diff:<caminho>` → `diff`), e só se parece um
/// tipo: letras minúsculas, dígitos, `-` e `_`. O resto da `view` (caminhos,
/// nomes de container) nunca sai.
pub fn view_kind(view: &str) -> Option<String> {
    let kind = view.split(':').next()?;
    let ok = !kind.is_empty()
        && kind.len() <= MAX_VIEW_KIND
        && kind
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'));
    ok.then(|| kind.to_string())
}

/// O texto que sai na visão do par: sem controle nem formatação invisível
/// (bidi, largura zero, seletores, tags), sem pilha de marcas combinantes
/// acima de [`tyba_redact::MAX_MARKS`], redigido pela redação do app e cortado
/// em fronteira de caractere no teto do registro. Ao contrário do
/// `clean_label` (que descarta o texto inteiro, regra dos outros usos dele),
/// aqui se tiram só os caracteres: `⚙️ infra` e `👩‍💻 api` continuam
/// legíveis (gate de correção da S6a). Vazio só se nada sobrar. A ordem é a
/// da segurança: tirar antes de redigir junta um segredo partido por um
/// invisível, e cortar depois não desfaz uma marca.
pub fn peer_text(text: Option<String>) -> Option<String> {
    let shown: String = text?
        .chars()
        .filter(|c| !c.is_control() && (composes(*c) || !invisible(*c)))
        .collect();
    let mut out = redact(&cap_marks(&shown)).into_owned();
    if out.len() > MAX_LABEL_BYTES {
        let mut end = MAX_LABEL_BYTES;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    (!out.trim().is_empty()).then_some(out)
}

fn peer_tab(tab: Tab) -> Tab {
    let Tab {
        id,
        title,
        view,
        active_pane,
        root,
        zoomed,
        created_at,
    } = tab;
    Tab {
        id,
        title: peer_text(title),
        view: view.as_deref().and_then(view_kind),
        active_pane,
        root,
        zoomed,
        created_at,
    }
}

fn peer_session(session: Session) -> Session {
    let Session {
        id,
        label,
        label_locked,
        repo_root: _,
        color: _,
        group: _,
        kind,
        launch_config_id: _,
        active_tab,
        tabs,
        side_view: _,
        side_ratio: _,
        side_expanded: _,
        history: _,
        created_at,
    } = session;
    Session {
        id,
        label: peer_text(Some(label)).unwrap_or_default(),
        label_locked,
        repo_root: None,
        color: None,
        group: None,
        kind,
        launch_config_id: None,
        active_tab,
        tabs: tabs.into_iter().map(peer_tab).collect(),
        side_view: None,
        side_ratio: tyba_registry::layout::DEFAULT_SIDE_RATIO,
        side_expanded: false,
        history: Vec::new(),
        created_at,
    }
}

/// A visão do par: o registro podado aos PTYs `visible` (os da grade que o
/// daemon tem) e com só os campos que a lista precisa. Ver o topo.
pub fn peer_layout(layout: Layout, visible: &HashSet<Uuid>) -> Layout {
    let mut layout = layout;
    // A sessão que só tinha abas fora da visão do par (as do Orbit) sai
    // inteira: vazia, ela mostraria só o rótulo de algo que o par não vê
    // (adiado da S6a). A que já não tinha aba segue, como no app.
    let had_tabs: HashSet<Uuid> = layout
        .sessions
        .iter()
        .filter(|s| !s.tabs.is_empty())
        .map(|s| s.id)
        .collect();
    layout.prune_ptys(visible);
    layout
        .sessions
        .retain(|s| !s.tabs.is_empty() || !had_tabs.contains(&s.id));
    layout.repair_refs();
    let Layout {
        sessions,
        active_session,
    } = layout;
    Layout {
        sessions: sessions.into_iter().map(peer_session).collect(),
        active_session,
    }
}

/// Os PTYs que o par pode ver: os da grade, como no `List` filtrado.
pub fn visible_ptys(ptys: &[PtyInfo]) -> HashSet<Uuid> {
    ptys.iter()
        .filter(|p| p.sweep == Sweep::Never)
        .map(|p| p.id)
        .collect()
}

/// O layout que veio do daemon, conferido como entrada de fora: dentro dos
/// tetos do registro e da profundidade da árvore.
fn checked(body: &[u8]) -> Option<Layout> {
    let layout: Layout = serde_json::from_slice(body).ok()?;
    layout.validate().ok()?;
    (layout.max_pane_depth() <= tyba_registry::tree::MAX_PANE_DEPTH).then_some(layout)
}

impl Gate {
    /// A resposta ao `RegistryGet { seq }` do par `device`. Ver o topo.
    pub(super) fn registry_reply(&self, seq: u64, device: &PublicKey) -> Frame<Reply> {
        let refuse = |message: &str| {
            Frame::new(Reply::Error {
                seq,
                message: message.into(),
            })
        };
        if !(self.cfg.registry)() {
            return refuse(REGISTRY_OFF);
        }
        // Cada leitura abre uma conexão com o daemon e relê o arquivo: com
        // taxa e vagas por aparelho (T8).
        let Some(_read) = self.side_read(device) else {
            return refuse(REGISTRY_BUSY);
        };
        match self.read_registry() {
            Some((version, layout, ptys)) => {
                let view = peer_layout(layout, &visible_ptys(&ptys));
                match serde_json::to_vec(&view) {
                    Ok(body) if body.len() <= MAX_BODY_BYTES as usize => {
                        Frame::with_body(Reply::Registry { seq, version }, body)
                    }
                    _ => refuse(REGISTRY_FAILED),
                }
            }
            None => refuse(REGISTRY_FAILED),
        }
    }

    /// `List` e `RegistryGet` numa conexão própria com o daemon (com prazo).
    fn read_registry(
        &self,
    ) -> Option<(tyba_ptyd::protocol::RegistryVersion, Layout, Vec<PtyInfo>)> {
        let (mut input, mut out) = self.daemon_conn()?;
        write_frame(&mut out, &Frame::new(Request::List { seq: 1 })).ok()?;
        write_frame(&mut out, &Frame::new(Request::RegistryGet { seq: 2 })).ok()?;
        let (mut ptys, mut registry) = (None, None);
        while ptys.is_none() || registry.is_none() {
            let frame = read_frame::<Reply>(&mut input).ok()??;
            match frame.header {
                Reply::Ptys { seq: 1, ptys: p } => ptys = Some(p),
                Reply::Registry { seq: 2, version } => {
                    registry = Some((version, checked(&frame.body)?))
                }
                Reply::Error { .. } => return None,
                _ => {}
            }
        }
        let (version, layout) = registry?;
        Some((version, layout, ptys?))
    }
}

#[cfg(test)]
mod tests {
    //! Fixtures sintéticas: rótulos, pastas e ids escritos à mão.

    use super::*;
    use tyba_ptyd::protocol::Opaque;

    const GRID: Uuid = Uuid::from_u128(0xa1);
    const ORBIT: Uuid = Uuid::from_u128(0xa2);
    /// Uma chave AWS inventada (formato de `AKIA` + 16).
    const FAKE_KEY: &str = "AKIAZZZZEXAMPLE00000";

    fn pty(id: Uuid, sweep: Sweep) -> PtyInfo {
        PtyInfo {
            id,
            pid: Some(1),
            cols: 80,
            rows: 24,
            exited: None,
            meta: Some(Opaque("token".into())),
            sweep,
            attached: false,
            label: None,
        }
    }

    fn layout() -> Layout {
        let mut grid = Tab::from_pty(GRID);
        grid.title = Some(format!("build {FAKE_KEY}"));
        let mut orbit = Tab::from_pty(ORBIT);
        orbit.title = Some("orbit".into());
        let mut diff = Tab::from_view("diff:/home/dev/secret-project/src/main.rs");
        diff.title = None;
        let mut s = Session::new(
            &format!("api {FAKE_KEY}"),
            Some("/home/dev/secret-project".into()),
            grid,
            tyba_registry::Tag {
                lock_label: true,
                color: Some("#ff0000".into()),
                group: Some("client-acme".into()),
            },
        );
        s.tabs.push(orbit);
        s.tabs.push(diff);
        s.side_view = Some("files:/home/dev/secret-project".into());
        s.launch_config_id = Some(Uuid::from_u128(9));
        Layout {
            active_session: Some(s.id),
            sessions: vec![s],
        }
    }

    /// O par vê só a grade, com rótulo e título redigidos, e nenhum dos
    /// campos que ficam na máquina (pasta, cor, grupo, painel, tela).
    #[test]
    fn the_peer_view_keeps_only_the_grid_and_the_listing_fields() {
        let visible = visible_ptys(&[pty(GRID, Sweep::Never), pty(ORBIT, Sweep::OnKill)]);
        assert_eq!(visible, HashSet::from([GRID]));
        let view = peer_layout(layout(), &visible);
        let s = &view.sessions[0];
        assert!(!s.label.contains(FAKE_KEY), "{}", s.label);
        assert!(s.label.starts_with("api "), "{}", s.label);
        assert_eq!(
            (
                &s.repo_root,
                &s.color,
                &s.group,
                &s.side_view,
                s.launch_config_id
            ),
            (&None, &None, &None, &None, None)
        );
        // A aba do Orbit saiu (o PTY não é da grade); a de terminal e a de
        // tela ficam.
        assert_eq!(s.tabs.len(), 2);
        assert_eq!(s.tabs[0].ptys(), vec![GRID]);
        assert!(!s.tabs[0].title.as_deref().unwrap().contains(FAKE_KEY));
        assert_eq!(s.tabs[1].view.as_deref(), Some("diff"));
        let json = serde_json::to_string(&view).unwrap();
        for leak in [
            FAKE_KEY,
            "secret-project",
            "client-acme",
            "#ff0000",
            "orbit",
        ] {
            assert!(!json.contains(leak), "{leak} saiu: {json}");
        }
        assert!(!json.contains(&ORBIT.to_string()), "{json}");
    }

    /// Adiado da S6a: a sessão cuja única aba era do Orbit não aparece vazia
    /// na visão do par (o rótulo dela também não sai). A que já não tinha
    /// aba segue, e a sessão ativa volta a apontar para uma que ficou.
    #[test]
    fn a_session_left_empty_by_the_orbit_prune_does_not_leave() {
        let mut only_orbit = Tab::from_pty(ORBIT);
        only_orbit.title = Some("orbit".into());
        let hidden = Session::new("orbit-only-session", None, only_orbit, Default::default());
        let mut empty = Session::new(
            "never-had-tabs",
            None,
            Tab::from_pty(Uuid::from_u128(0xdead)),
            Default::default(),
        );
        empty.tabs.clear();
        let mut l = layout();
        let kept = l.sessions[0].id;
        l.active_session = Some(hidden.id);
        l.sessions.insert(0, hidden);
        l.sessions.push(empty);
        let view = peer_layout(l, &HashSet::from([GRID]));
        let labels: Vec<&str> = view.sessions.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(view.sessions.len(), 2, "{labels:?}");
        assert_eq!(view.sessions[0].id, kept);
        assert_eq!(labels[1], "never-had-tabs");
        assert_eq!(view.active_session, Some(kept));
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("orbit-only-session"), "{json}");
    }

    /// O literal do Orbit carregado nesta execução (depois de o registro
    /// ter sido gravado sem ele, a ordem real do boot) não sai.
    #[test]
    fn an_orbit_literal_loaded_after_the_registry_was_written_does_not_leave() {
        let slot = "s6-peer-view-literal";
        let literal = "s6-synthetic-orbit-value-Qz7";
        let mut l = layout();
        l.sessions[0].label = format!("deploy {literal}");
        l.sessions[0].tabs[0].title = Some(format!("tail {literal}"));
        crate::session::redact::set_literal(slot, literal);
        let view = peer_layout(l, &HashSet::from([GRID]));
        crate::session::redact::forget_literal(slot);
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains(literal), "{json}");
        assert!(json.contains("deploy"), "{json}");
    }

    /// Controle e bidi no rótulo não saem crus (o terminal de quem lê).
    #[test]
    fn control_characters_never_leave_in_labels() {
        let mut l = layout();
        l.sessions[0].label = "api\u{1b}]52;c;AAAA\u{7}".into();
        l.sessions[0].tabs[0].title = Some("x\u{202e}y".into());
        let view = peer_layout(l, &HashSet::from([GRID]));
        let s = &view.sessions[0];
        assert!(!s.label.chars().any(char::is_control), "{:?}", s.label);
        assert!(
            s.tabs[0]
                .title
                .as_deref()
                .is_none_or(|t| !t.contains('\u{202e}')),
            "{:?}",
            s.tabs[0].title
        );
    }

    /// Gate de correção da S6a: emoji com seletor (FE0F) ou ZWJ e texto
    /// acima de 256 bytes não somem; o invisível sai, o resto fica.
    #[test]
    fn emoji_and_long_titles_survive_whole() {
        let mut l = layout();
        l.sessions[0].label = "⚙\u{FE0F} infra".into();
        l.sessions[0].tabs[0].title = Some("👩\u{200D}💻 api".into());
        let long = "t".repeat(300);
        l.sessions[0].tabs[2].title = Some(long.clone());
        let view = peer_layout(l, &HashSet::from([GRID]));
        let s = &view.sessions[0];
        assert_eq!(s.label, "⚙\u{FE0F} infra");
        assert_eq!(s.tabs[0].title.as_deref(), Some("👩\u{200D}💻 api"));
        assert_eq!(s.tabs[1].title.as_deref(), Some(long.as_str()));
        // Acima do teto: cortado em fronteira de caractere, nunca no meio.
        let cut = peer_text(Some("é".repeat(MAX_LABEL_BYTES))).unwrap();
        assert!(cut.len() <= MAX_LABEL_BYTES && cut.chars().all(|c| c == 'é'));
        // Só invisíveis: nada sobra.
        assert_eq!(peer_text(Some("\u{202E}\u{200B}".into())), None);
        // Largura zero que não compõe sai.
        assert_eq!(
            peer_text(Some(
                "a\u{200B}b\u{200C}c\u{2060}d\u{FEFF}e\u{200E}f\u{061C}g".into()
            ))
            .as_deref(),
            Some("abcdefg")
        );
        // T8: tags (texto escondido) e braille em branco saem; a pilha de
        // marcas combinantes é cortada no teto.
        assert_eq!(
            peer_text(Some("ok\u{E0072}\u{E006D}\u{2800}\u{1D173}x".into())).as_deref(),
            Some("okx")
        );
        // Gate do T8b: com ZWJ no meio, a pilha conta inteira; o birmanês
        // real fica inteiro.
        let joined = format!("a{}b", "\u{0301}\u{0301}\u{0301}\u{0301}\u{200D}".repeat(7));
        let kept = peer_text(Some(joined)).unwrap();
        assert_eq!(
            kept.chars().filter(|c| *c == '\u{0301}').count(),
            tyba_redact::MAX_MARKS
        );
        let burmese = "\u{101C}\u{103B}\u{103E}\u{1031}\u{102C}\u{1037}";
        assert_eq!(peer_text(Some(burmese.into())).as_deref(), Some(burmese));
        let zalgo = format!("a{}b", "\u{0301}".repeat(30));
        assert_eq!(
            peer_text(Some(zalgo)),
            Some(format!("a{}b", "\u{0301}".repeat(tyba_redact::MAX_MARKS)))
        );
        // O bidi continua saindo limpo.
        assert_eq!(
            peer_text(Some("ok\u{202E}txt.exe".into())).as_deref(),
            Some("oktxt.exe")
        );
    }

    #[test]
    fn only_the_kind_of_a_view_leaves() {
        assert_eq!(view_kind("diff:/home/x/y"), Some("diff".into()));
        assert_eq!(view_kind("git"), Some("git".into()));
        assert_eq!(view_kind("docker-logs:abc"), Some("docker-logs".into()));
        for bad in ["", ":x", "Diff:x", "a b:c", "\u{1b}[31m:x", &"a".repeat(33)] {
            assert_eq!(view_kind(bad), None, "{bad:?}");
        }
    }

    /// Um layout que o crate recusaria (id repetido, campo acima do teto)
    /// ou que não se lê não é servido.
    #[test]
    fn a_layout_outside_the_registry_rules_is_not_served() {
        assert!(checked(b"{").is_none());
        let mut l = layout();
        let dup = l.sessions[0].clone();
        l.sessions.push(dup);
        assert!(checked(&serde_json::to_vec(&l).unwrap()).is_none());
        let mut l = layout();
        l.sessions[0].label = "x".repeat(tyba_registry::layout::MAX_LABEL_BYTES + 1);
        assert!(checked(&serde_json::to_vec(&l).unwrap()).is_none());
        let ok = layout();
        assert_eq!(checked(&serde_json::to_vec(&ok).unwrap()), Some(ok));
    }
}
