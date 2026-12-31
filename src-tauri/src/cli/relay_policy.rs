//! A regra da CLI remota: o que o `tyba` de uma sessão remota pode pedir ao
//! TYBA daqui, que a mostra (nota `tyba/v2.2/cli-remota.md`).
//!
//! Pura e fechada por padrão: só passa o que está listado. Dois modos:
//! - [`RelayMode::Scoped`] (SSH e todo o resto): só enxerga e mexe nos panes
//!   do próprio host. O alvo se resolve na lista filtrada, então um pane
//!   alheio sai com o mesmo código e o mesmo texto de um pane que não existe.
//! - [`RelayMode::Full`] (aparelho que pode abrir sessão aqui: `Incoming`
//!   ou `Both` no registro DESTE aparelho, reavaliado a cada pedido; quem só
//!   tem `Outgoing` fica no modo restrito): enxerga e mexe em todos os
//!   panes daqui (`ls`, `capture`, `wait`, `send`, `whoami`, `focus`,
//!   `close`, `resize`, `zoom`, `swap`, `move`). O que ABRE pane
//!   ([`opens`]: `split`, `new-tab`) só abre ao lado de pane do host de
//!   quem pede (o pane novo nasce sempre lá, nunca um shell daqui), mas a
//!   posição se resolve na MESMA lista que o `ls` deste modo mostra (a
//!   inteira): alvo de fora do host é recusado, nunca trocado por outro.
//!
//! Nunca atravessa, em modo nenhum: `-S` (encadearia um terceiro aparelho),
//! `hosts`, `events` (stream), `skill install` (escreve no disco daqui),
//! `rename` (decisão da revisão do #711) e `run` (não há onde abri-lo sem
//! um shell daqui; `split`/`new-tab -- cmd` abrem no host de quem pede).

use super::{
    resolve_pane, resolve_scope, short_ids, ControlRequest, ControlResponse, Invocation, Listing,
    Prepared, Rendered, WhoamiResult, EXIT_FAILURE, EXIT_TARGET,
};
use crate::session::{Session, SessionKind};

/// Quanto o host remoto pode pedir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayMode {
    /// Tudo, menos o que nunca atravessa.
    Full,
    /// Só os panes do próprio host.
    Scoped,
}

/// O que fazer com o pedido remoto.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Já respondido sem o TYBA (ajuda, erro de uso, `tyba skill`).
    Output(Rendered),
    /// Responder com isto, sem despachar (o `ls` filtrado, um `whoami` de
    /// pane que o host não enxerga).
    Respond(ControlResponse),
    /// Despachar este pedido (os alvos já trocados pelo id inteiro).
    Dispatch(Box<Invocation>),
    /// Recusado: o código e o texto que a CLI remota imprime.
    Refuse { code: i32, message: String },
}

impl Decision {
    fn refuse(message: impl Into<String>) -> Decision {
        Decision::Refuse {
            code: EXIT_FAILURE,
            message: message.into(),
        }
    }

    /// Um erro de alvo do resolvedor, tal como sairia para um pane que não
    /// existe.
    fn from_error(response: ControlResponse) -> Decision {
        Decision::Refuse {
            code: response.code.unwrap_or(EXIT_FAILURE),
            message: response.error.unwrap_or_default(),
        }
    }
}

/// `pane` é uma sessão remota do host `host_id`.
pub fn on_host<'a>(sessions: &'a [Session], host_id: &'a str) -> impl Fn(&str) -> bool + 'a {
    move |pane| {
        sessions.iter().any(|s| {
            s.id.to_string() == pane
                && matches!(&s.kind, SessionKind::Remote { host_id: h } if h == host_id)
        })
    }
}

/// A lista que o host enxerga: só os panes para os quais `on_host` diz sim;
/// aba e sessão que ficam vazias somem. Posições e ids curtos são refeitos
/// sobre o que sobrou: um buraco na numeração contaria que há panes alheios.
pub fn filter_listing(listing: &Listing, on_host: impl Fn(&str) -> bool) -> Listing {
    let mut workspaces: Vec<_> = listing
        .workspaces
        .iter()
        .filter_map(|ws| {
            let mut ws = ws.clone();
            // O foco é o que o dono olha daqui: nunca atravessa.
            ws.active = false;
            ws.panes.retain(|p| on_host(&p.id));
            if ws.panes.is_empty() {
                return None;
            }
            let visible_label = |id: &str| {
                ws.panes
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| p.label.clone())
            };
            ws.tabs.retain_mut(|tab| {
                tab.panes.retain(|p| on_host(p));
                tab.active = false;
                // Aba sem título: SEMPRE o nome do primeiro pane que o host
                // enxerga. Nunca o rótulo que veio da lista inteira (o de um
                // pane daqui, ou qualquer coisa que siga o foco do dono).
                if !tab.titled {
                    tab.label = tab
                        .panes
                        .first()
                        .and_then(|p| visible_label(p))
                        .unwrap_or_default();
                }
                !tab.panes.is_empty()
            });
            for (i, tab) in ws.tabs.iter_mut().enumerate() {
                tab.position = i + 1;
            }
            Some(ws)
        })
        .collect();
    let mut position = 0;
    for pane in workspaces.iter_mut().flat_map(|w| w.panes.iter_mut()) {
        position += 1;
        pane.position = position;
    }
    let ws_ids: Vec<String> = workspaces.iter().map(|w| w.id.clone()).collect();
    let ws_short = short_ids(&ws_ids.iter().map(String::as_str).collect::<Vec<_>>());
    for (ws, short) in workspaces.iter_mut().zip(ws_short) {
        ws.short_id = short;
    }
    let tab_ids: Vec<String> = workspaces
        .iter()
        .flat_map(|w| w.tabs.iter().map(|t| t.id.clone()))
        .collect();
    let tab_short = short_ids(&tab_ids.iter().map(String::as_str).collect::<Vec<_>>());
    for (tab, short) in workspaces
        .iter_mut()
        .flat_map(|w| w.tabs.iter_mut())
        .zip(tab_short)
    {
        tab.short_id = short;
    }
    Listing { workspaces }
}

/// O `whoami` que o app calculou na lista INTEIRA, refeito sobre a que o
/// host enxerga (`visible`, do [`filter_listing`]): a posição da aba e os
/// ids curtos contariam quantas abas e sessões daqui existem. Pane fora da
/// lista visível sai sem lugar nenhum na tela.
pub fn scope_whoami(mut result: WhoamiResult, visible: &Listing) -> WhoamiResult {
    let placed = visible
        .workspaces
        .iter()
        .find_map(|w| w.panes.iter().find(|p| p.id == result.pane).map(|p| (w, p)));
    let tab = placed.and_then(|(w, p)| w.tabs.iter().find(|t| t.id == p.tab));
    result.workspace = placed.map(|(w, _)| w.label.clone());
    result.session_id = placed.map(|(w, _)| w.id.clone());
    result.session_short_id = placed.map(|(w, _)| w.short_id.clone());
    result.session_label = placed.map(|(w, _)| w.label.clone());
    result.tab_id = tab.map(|t| t.id.clone());
    result.tab_position = tab.map(|t| t.position);
    result.tab_label = tab.map(|t| t.label.clone());
    if placed.is_none() {
        result.label = None;
    }
    result
}

/// Os comandos que nunca atravessam (fora `-S` e `skill install`, que o
/// [`decide`] confere antes).
fn never(op: &str) -> bool {
    matches!(op, "hosts" | "events")
}

/// O que um pedido remoto nunca faz aqui, em modo nenhum, conferido de novo
/// no despacho (defesa em profundidade): `-S`, `hosts`, `events` e `rename`
/// (revisão do ede81d94: conferir o nome sobre a lista inteira vira oráculo
/// de ids daqui, e um rótulo tomado pelo remoto desviaria um `tyba send
/// <rótulo>` local para o pane dele).
pub fn never_dispatched(request: &ControlRequest) -> bool {
    request.server.is_some() || matches!(request.op.as_str(), "hosts" | "events" | "rename")
}

/// Decide o pedido remoto já preparado ([`super::prepare`]). `listing` é a
/// lista INTEIRA daqui; `on_host` diz se um pane é do host de quem chama.
pub fn decide(
    prepared: &Prepared,
    mode: RelayMode,
    listing: &Listing,
    on_host: impl Fn(&str) -> bool,
) -> Decision {
    let invocation = match prepared {
        Prepared::Help(rendered) | Prepared::Done(rendered) => {
            return Decision::Output(rendered.clone())
        }
        Prepared::SkillInstall => {
            return Decision::refuse("`tyba skill install` only works on this machine's TYBA")
        }
        Prepared::Request(invocation) => invocation,
    };
    let op = invocation.request.op.as_str();
    if invocation.request.server.is_some() {
        return Decision::refuse("-S/--server is not available from a remote session");
    }
    if never(op) {
        return Decision::refuse(format!(
            "`tyba {op}` is not available from a remote session"
        ));
    }
    if mode == RelayMode::Full && opens(op) {
        open_in_full(invocation, listing, on_host)
    } else if is_scoped(mode, op) {
        scoped(invocation, listing, on_host)
    } else {
        Decision::Dispatch(invocation.clone())
    }
}

/// `split`/`new-tab` no modo completo. O alvo (ou a sessão do `-s`) se
/// resolve na lista INTEIRA, a mesma que o `ls` do modo completo mostra, e
/// só então tem de ser do host de quem pede: o de fora sai com o texto de
/// um que não existe. Resolver na lista filtrada faria o `split 2` agir, em
/// silêncio, num pane que não é o 2 do `ls`.
fn open_in_full(
    invocation: &Invocation,
    listing: &Listing,
    on_host: impl Fn(&str) -> bool,
) -> Decision {
    let request = &invocation.request;
    let mut allowed = invocation.clone();
    if request.op == "split" {
        let target = request.target.as_deref().unwrap_or("");
        return match resolve_pane(listing, request, target) {
            Ok(id) if on_host(&id) => {
                pin_target(&mut allowed.request, id);
                Decision::Dispatch(Box::new(allowed))
            }
            Ok(_) => Decision::Refuse {
                code: EXIT_TARGET,
                message: format!("no pane named '{target}' (see `tyba ls`)"),
            },
            Err(response) => Decision::from_error(response),
        };
    }
    // `new-tab`: a sessão do `-s` tem de ter pane do host.
    if let Err(response) = pin_scope(listing, &mut allowed.request) {
        return Decision::from_error(response);
    }
    let hosts_session = |id: &str| {
        listing
            .workspaces
            .iter()
            .any(|w| w.id == id && w.panes.iter().any(|p| on_host(&p.id)))
    };
    match (
        request.session.as_deref(),
        allowed.request.session.as_deref(),
    ) {
        (Some(wanted), Some(id)) if !hosts_session(id) => Decision::Refuse {
            code: EXIT_TARGET,
            message: format!("no session named '{wanted}' (see `tyba session ls`)"),
        },
        _ => Decision::Dispatch(Box::new(allowed)),
    }
}

/// Os comandos que abrem pane: o pane novo é sempre do host de quem pede.
fn opens(op: &str) -> bool {
    matches!(op, "split" | "new-tab")
}

/// O pedido `op` segue as regras do restrito (alvo resolvido na lista que o
/// host enxerga, e só o que ele lista)? Sempre no modo restrito; no
/// completo, o que abre pane ([`opens`]) e o que não atravessa em modo
/// nenhum (`run`, `rename`: o restrito os recusa).
pub fn is_scoped(mode: RelayMode, op: &str) -> bool {
    mode == RelayMode::Scoped || opens(op) || matches!(op, "run" | "rename")
}

fn scoped(invocation: &Invocation, listing: &Listing, on_host: impl Fn(&str) -> bool) -> Decision {
    let request = &invocation.request;
    let visible = filter_listing(listing, &on_host);
    let mut allowed = invocation.clone();
    match request.op.as_str() {
        "ls" => match serde_json::to_value(&visible) {
            Ok(value) => Decision::Respond(ControlResponse::ok(value)),
            Err(e) => Decision::refuse(e.to_string()),
        },
        "whoami" => {
            // O pane é o atestado pelo daemon; ainda assim, um que o host
            // não enxerga responde como um que não existe mais.
            let pane = request.target.as_deref().unwrap_or("");
            if on_host(pane) {
                Decision::Dispatch(Box::new(allowed))
            } else {
                let gone = WhoamiResult {
                    pane: pane.to_string(),
                    session: pane.to_string(),
                    exists: false,
                    workspace: None,
                    session_id: None,
                    session_short_id: None,
                    session_label: None,
                    tab_id: None,
                    tab_position: None,
                    tab_label: None,
                    label: None,
                    cwd: None,
                };
                match serde_json::to_value(gone) {
                    Ok(value) => Decision::Respond(ControlResponse::ok(value)),
                    Err(e) => Decision::refuse(e.to_string()),
                }
            }
        }
        "capture" | "wait" | "send" | "split" => {
            let target = request.target.as_deref().unwrap_or("");
            match resolve_pane(&visible, request, target) {
                Ok(id) => {
                    pin_target(&mut allowed.request, id);
                    Decision::Dispatch(Box::new(allowed))
                }
                Err(response) => Decision::from_error(response),
            }
        }
        "new-tab" => match pin_scope(&visible, &mut allowed.request) {
            Ok(()) => Decision::Dispatch(Box::new(allowed)),
            Err(response) => Decision::from_error(response),
        },
        op => Decision::refuse(format!(
            "`tyba {op}` is not available from a remote session"
        )),
    }
}

/// O alvo resolvido vira o id inteiro, e o `-s`/`-t` (já usados para
/// achá-lo) saem: a posição da lista filtrada não é a da lista daqui.
fn pin_target(request: &mut ControlRequest, id: String) {
    request.target = Some(id);
    request.session = None;
    request.tab = None;
}

/// O `-s`/`-t` resolvidos na lista filtrada viram os ids inteiros.
fn pin_scope(visible: &Listing, request: &mut ControlRequest) -> Result<(), ControlResponse> {
    let scope = resolve_scope(visible, request)?;
    let ws = scope.session.and_then(|s| visible.workspaces.get(s));
    request.session = ws.map(|w| w.id.clone());
    request.tab = ws
        .zip(scope.tab)
        .and_then(|(w, (_, t))| w.tabs.get(t))
        .map(|t| t.id.clone());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{
        prepare, PaneCtx, PaneEntry, TabEntry, WorkspaceEntry, EXIT_TARGET, EXIT_USAGE,
    };

    // Ids sintéticos: "l…" local, "h…" do host de quem chama, "o…" de outro
    // host. Todos hex para o sufixo e o id curto valerem.
    const LOCAL: &str = "0000000a-0000-4000-8000-00000000aaa1";
    const MINE: &str = "0000000b-0000-4000-8000-00000000bbb1";
    const MINE2: &str = "0000000b-0000-4000-8000-00000000bbb2";
    const OTHER: &str = "0000000c-0000-4000-8000-00000000ccc1";

    fn pane(id: &str, tab: &str, label: &str) -> PaneEntry {
        PaneEntry {
            id: id.into(),
            position: 0,
            tab: tab.into(),
            label: label.into(),
            kind: "remote".into(),
            agent: None,
        }
    }

    fn tab(id: &str, panes: &[&str]) -> TabEntry {
        TabEntry {
            id: id.into(),
            short_id: String::new(),
            position: 0,
            label: id.into(),
            active: false,
            panes: panes.iter().map(|p| p.to_string()).collect(),
            titled: true,
        }
    }

    /// Sessão "work": aba t-mixed (local + meu) e aba t-mine (meu);
    /// sessão "other": aba t-other (outro host); sessão "local": só local.
    fn listing() -> Listing {
        let mut listing = Listing {
            workspaces: vec![
                WorkspaceEntry {
                    id: "aaaaaaaa-0000-4000-8000-000000000001".into(),
                    label: "work".into(),
                    name: "work".into(),
                    tabs: vec![tab("t-mixed", &[LOCAL, MINE]), tab("t-mine", &[MINE2])],
                    panes: vec![
                        pane(LOCAL, "t-mixed", "editor"),
                        pane(MINE, "t-mixed", "server"),
                        pane(MINE2, "t-mine", "logs"),
                    ],
                    ..Default::default()
                },
                WorkspaceEntry {
                    id: "aaaaaaaa-0000-4000-8000-000000000002".into(),
                    label: "other".into(),
                    name: "other".into(),
                    tabs: vec![tab("t-other", &[OTHER])],
                    panes: vec![pane(OTHER, "t-other", "secret")],
                    ..Default::default()
                },
                WorkspaceEntry {
                    id: "aaaaaaaa-0000-4000-8000-000000000003".into(),
                    label: "local".into(),
                    name: "local".into(),
                    tabs: vec![tab("t-local", &[])],
                    panes: vec![],
                    ..Default::default()
                },
            ],
        };
        let mut position = 0;
        for ws in &mut listing.workspaces {
            for (i, t) in ws.tabs.iter_mut().enumerate() {
                t.position = i + 1;
            }
            for p in &mut ws.panes {
                position += 1;
                p.position = position;
            }
        }
        listing
    }

    fn mine(pane: &str) -> bool {
        pane == MINE || pane == MINE2
    }

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    fn decide_line(line: &str, mode: RelayMode) -> Decision {
        let ctx = PaneCtx {
            pane: Some(MINE.into()),
            bold: false,
        };
        decide(&prepare(&args(line), &ctx), mode, &listing(), mine)
    }

    fn dispatched(decision: Decision) -> ControlRequest {
        match decision {
            Decision::Dispatch(invocation) => invocation.request,
            other => panic!("expected dispatch, got {other:?}"),
        }
    }

    fn is_refused(decision: &Decision) -> bool {
        matches!(decision, Decision::Refuse { .. })
    }

    #[test]
    fn filter_listing_keeps_only_the_callers_host_and_renumbers() {
        let filtered = filter_listing(&listing(), mine);
        assert_eq!(filtered.workspaces.len(), 1, "other/local sessions pruned");
        let ws = &filtered.workspaces[0];
        assert_eq!(ws.label, "work");
        let ids: Vec<&str> = ws.panes.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, [MINE, MINE2]);
        let positions: Vec<usize> = ws.panes.iter().map(|p| p.position).collect();
        assert_eq!(positions, [1, 2], "no gap where the local pane was");
        assert_eq!(ws.tabs.len(), 2);
        assert_eq!(ws.tabs[0].panes, [MINE.to_string()]);
        assert_eq!(ws.tabs[1].position, 2);
        assert!(!ws.short_id.is_empty());
        assert!(ws.tabs.iter().all(|t| !t.short_id.is_empty()));
    }

    /// O foco daqui (sessão e aba ativas) nunca aparece na lista remota.
    #[test]
    fn filter_listing_never_shows_the_focus() {
        let mut full = listing();
        full.workspaces[0].active = true;
        full.workspaces[0].tabs[0].active = true;
        full.workspaces[0].tabs[1].active = true;
        let filtered = filter_listing(&full, mine);
        let ws = &filtered.workspaces[0];
        assert!(!ws.active);
        assert!(ws.tabs.iter().all(|t| !t.active));
    }

    #[test]
    fn filter_listing_with_nothing_of_the_host_is_empty() {
        let filtered = filter_listing(&listing(), |_| false);
        assert!(filtered.workspaces.is_empty());
    }

    #[test]
    fn scoped_ls_answers_with_the_filtered_listing() {
        for line in ["ls", "session ls", "tab ls", "pane ls"] {
            let Decision::Respond(response) = decide_line(line, RelayMode::Scoped) else {
                panic!("{line}: expected a response");
            };
            // `titled` não vai no JSON: compara o que sai pelo fio.
            let expected = serde_json::to_value(filter_listing(&listing(), mine)).unwrap();
            assert_eq!(response.result.unwrap(), expected, "{line}");
            assert!(!expected.to_string().contains("titled"));
        }
    }

    #[test]
    fn full_ls_goes_to_the_app() {
        assert_eq!(dispatched(decide_line("ls", RelayMode::Full)).op, "ls");
    }

    #[test]
    fn the_op_by_mode_table() {
        // (linha, completo passa, restrito passa)
        let table = [
            ("ls", true, true),
            ("pane ls", true, true),
            ("capture 1", true, true),
            ("wait 1", true, true),
            ("whoami", true, true),
            // O 2 é do host nas duas listas (a inteira e a filtrada).
            ("split 2", true, true),
            // O 1 da lista inteira é um pane daqui: no completo, recusado.
            ("split 1", false, true),
            ("new-tab", true, true),
            ("rename 1 x", false, false),
            ("rename -t t-mine x", false, false),
            ("rename -s work x", false, false),
            ("send 1 hello", true, true),
            ("run -- make", false, false),
            ("focus 1", true, false),
            ("close 1", true, false),
            ("resize 1 50", true, false),
            ("zoom 1", true, false),
            ("swap 1 2", true, false),
            ("move 1 right 2", true, false),
            ("hosts", false, false),
            ("events", false, false),
            ("skill install", false, false),
            ("pane ls -S box", false, false),
            ("capture 1 -S box", false, false),
        ];
        for (line, full, scoped) in table {
            for (mode, expected) in [(RelayMode::Full, full), (RelayMode::Scoped, scoped)] {
                let decision = decide_line(line, mode);
                // Linha que não parseia daria um falso "passou".
                assert!(
                    !matches!(decision, Decision::Output(_)),
                    "{line}: {decision:?}"
                );
                assert_eq!(
                    !is_refused(&decision),
                    expected,
                    "{line} in {mode:?}: {decision:?}"
                );
            }
        }
    }

    #[test]
    fn the_four_never_ops_are_refused_in_every_mode() {
        for line in ["hosts", "events", "skill install", "pane ls -S box"] {
            for mode in [RelayMode::Full, RelayMode::Scoped] {
                let decision = decide_line(line, mode);
                assert!(is_refused(&decision), "{line} {mode:?}: {decision:?}");
            }
        }
    }

    #[test]
    fn the_dispatch_backstop_refuses_what_never_crosses() {
        let request = |line: &str| match prepare(&args(line), &PaneCtx::default()) {
            Prepared::Request(invocation) => invocation.request,
            other => panic!("{line}: {other:?}"),
        };
        for line in [
            "rename 1 x",
            "rename -t t x",
            "hosts",
            "events",
            "pane ls -S box",
        ] {
            assert!(never_dispatched(&request(line)), "{line}");
        }
        for line in ["ls", "split 1", "new-tab", "send 1 hi", "capture 1"] {
            assert!(!never_dispatched(&request(line)), "{line}");
        }
    }

    #[test]
    fn help_and_usage_errors_are_answered_as_is() {
        assert!(matches!(
            decide_line("--help", RelayMode::Scoped),
            Decision::Output(Rendered { code: 0, .. })
        ));
        assert!(matches!(
            decide_line("capture", RelayMode::Scoped),
            Decision::Output(Rendered {
                code: EXIT_USAGE,
                ..
            })
        ));
    }

    #[test]
    fn a_target_resolves_in_the_filtered_listing_and_is_pinned_to_the_id() {
        // Posição 1 na lista filtrada é o MINE (na inteira, seria o LOCAL).
        let request = dispatched(decide_line("capture 1", RelayMode::Scoped));
        assert_eq!(request.target.as_deref(), Some(MINE));
        let request = dispatched(decide_line("send logs hi", RelayMode::Scoped));
        assert_eq!(request.target.as_deref(), Some(MINE2));
        let request = dispatched(decide_line("wait 1 -s work -t t-mine", RelayMode::Scoped));
        assert_eq!(request.target.as_deref(), Some(MINE2));
        assert_eq!(request.session, None);
        assert_eq!(request.tab, None);
    }

    #[test]
    fn a_foreign_target_looks_exactly_like_a_missing_one() {
        let missing = decide_line(
            "capture 0000000d-0000-4000-8000-00000000ddd1",
            RelayMode::Scoped,
        );
        let Decision::Refuse { code, message } = &missing else {
            panic!("{missing:?}");
        };
        assert_eq!(*code, EXIT_TARGET);
        for (foreign, typed) in [
            (OTHER, OTHER.to_string()),
            (LOCAL, LOCAL.to_string()),
            ("label", "secret".to_string()),
            ("label", "editor".to_string()),
            ("suffix", "ccc1".to_string()),
        ] {
            for op in ["capture", "wait", "split"] {
                let decision = decide_line(&format!("{op} {typed}"), RelayMode::Scoped);
                let expected = Decision::Refuse {
                    code: EXIT_TARGET,
                    message: format!("no pane named '{typed}' (see `tyba ls`)"),
                };
                assert_eq!(decision, expected, "{op} {foreign} {typed}");
            }
            let send = decide_line(&format!("send {typed} hi"), RelayMode::Scoped);
            assert!(matches!(
                send,
                Decision::Refuse {
                    code: EXIT_TARGET,
                    ..
                }
            ));
        }
        assert_eq!(
            message,
            "no pane named '0000000d-0000-4000-8000-00000000ddd1' (see `tyba ls`)"
        );
        // Uma sessão só de outros hosts também não é nomeável.
        let other = decide_line("capture 1 -s other", RelayMode::Scoped);
        let nowhere = decide_line("capture 1 -s nowhere", RelayMode::Scoped);
        let (
            Decision::Refuse {
                code: a,
                message: ma,
            },
            Decision::Refuse {
                code: b,
                message: mb,
            },
        ) = (&other, &nowhere)
        else {
            panic!("{other:?} {nowhere:?}");
        };
        assert_eq!(a, b);
        assert_eq!(ma.replace("other", "X"), mb.replace("nowhere", "X"));
    }

    #[test]
    fn whoami_of_a_pane_the_host_does_not_see_reads_as_gone() {
        let ctx = PaneCtx {
            pane: Some(LOCAL.into()),
            bold: false,
        };
        let decision = decide(
            &prepare(&args("whoami"), &ctx),
            RelayMode::Scoped,
            &listing(),
            mine,
        );
        let Decision::Respond(response) = decision else {
            panic!("{decision:?}");
        };
        assert_eq!(response.result.unwrap()["exists"], false);
        assert_eq!(
            dispatched(decide_line("whoami", RelayMode::Scoped))
                .target
                .as_deref(),
            Some(MINE)
        );
    }

    /// Aba sem título: sempre o nome do primeiro pane que o host enxerga,
    /// qualquer que seja o rótulo da lista inteira (o de um pane daqui, o
    /// de outro pane do host). Com título próprio, o título.
    #[test]
    fn an_untitled_tab_takes_its_first_visible_panes_name() {
        let mut full = listing();
        for t in &mut full.workspaces[0].tabs {
            t.titled = false;
        }
        // Aba mista: o rótulo inteiro era o do pane daqui.
        full.workspaces[0].tabs[0].label = "editor".into();
        // Aba com dois panes do host, rótulo que não é o do primeiro (o que
        // seguiria o foco do dono).
        full.workspaces[0].tabs[1].panes = vec![MINE2.into(), MINE.into()];
        full.workspaces[0].tabs[1].label = "server".into();
        let filtered = filter_listing(&full, mine);
        let tabs = &filtered.workspaces[0].tabs;
        assert_eq!(tabs[0].label, "server");
        assert_eq!(tabs[1].label, "logs");
        // Título próprio fica, mesmo igual ao nome de um pane daqui.
        let mut titled = listing();
        titled.workspaces[0].tabs[0].label = "deploy".into();
        assert_eq!(
            filter_listing(&titled, mine).workspaces[0].tabs[0].label,
            "deploy"
        );
    }

    /// Pendente do #709: o `whoami` do app vem da lista inteira; refeito
    /// sobre a visível, não conta abas nem sessões daqui.
    #[test]
    fn scoped_whoami_does_not_leak_the_full_listing() {
        let full = listing();
        // A sessão "local" (só daqui) vem antes: na lista inteira a sessão
        // "work" seria a 2ª, e a aba t-mine a 2ª.
        let mut full_first = full.clone();
        full_first.workspaces.rotate_right(1);
        let from_app = WhoamiResult {
            pane: MINE2.into(),
            session: MINE2.into(),
            exists: true,
            workspace: Some("work".into()),
            session_id: Some(full.workspaces[0].id.clone()),
            session_short_id: Some("LEAK-SHORT".into()),
            session_label: Some("work".into()),
            tab_id: Some("t-mine".into()),
            tab_position: Some(7),
            tab_label: Some("LEAK-LABEL".into()),
            label: Some("logs".into()),
            cwd: Some("/srv".into()),
        };
        let visible = filter_listing(&full_first, mine);
        let scoped = scope_whoami(from_app.clone(), &visible);
        let ws = &visible.workspaces[0];
        assert_eq!(
            scoped.session_short_id.as_deref(),
            Some(ws.short_id.as_str())
        );
        assert_eq!(scoped.tab_position, Some(2));
        assert_eq!(scoped.tab_label.as_deref(), Some("t-mine"));
        assert_eq!(scoped.label.as_deref(), Some("logs"));
        assert_eq!(scoped.cwd.as_deref(), Some("/srv"));
        // Pane que o host não enxerga: sem lugar nenhum.
        let gone = scope_whoami(
            WhoamiResult {
                pane: LOCAL.into(),
                ..from_app
            },
            &visible,
        );
        assert_eq!(
            (gone.session_id, gone.tab_position, gone.label),
            (None, None, None)
        );
    }

    /// `rename` não atravessa (revisão do ede81d94): conferir o nome sobre a
    /// lista inteira vira oráculo de ids daqui, e um rótulo tomado pelo
    /// remoto desviaria um `tyba send <rótulo>` local para o pane dele.
    #[test]
    fn rename_never_crosses_in_scoped_mode() {
        for line in [
            "rename server x",
            "rename 1 x",
            "rename -t t-mine x",
            "rename -t t-other x",
            "rename -s work x",
            "rename -s nowhere x",
        ] {
            let decision = decide_line(line, RelayMode::Scoped);
            assert_eq!(
                decision,
                Decision::Refuse {
                    code: EXIT_FAILURE,
                    message: "`tyba rename` is not available from a remote session".into(),
                },
                "{line}"
            );
        }
    }

    #[test]
    fn new_tab_scope_resolves_in_the_filtered_listing() {
        let request = dispatched(decide_line("new-tab -s work", RelayMode::Scoped));
        assert_eq!(
            request.session.as_deref(),
            Some("aaaaaaaa-0000-4000-8000-000000000001")
        );
        let foreign = decide_line("new-tab -s local", RelayMode::Scoped);
        assert!(matches!(
            foreign,
            Decision::Refuse {
                code: EXIT_TARGET,
                ..
            }
        ));
        assert_eq!(
            dispatched(decide_line("new-tab", RelayMode::Scoped)).session,
            None
        );
    }

    #[test]
    fn full_mode_passes_the_request_untouched() {
        let request = dispatched(decide_line("capture 1", RelayMode::Full));
        assert_eq!(request.target.as_deref(), Some("1"));
        assert_eq!(
            dispatched(decide_line("close 1", RelayMode::Full)).op,
            "close"
        );
    }

    /// No modo completo, a posição do `split` é a do `ls` DESTE modo (a
    /// lista inteira): o 1 é o pane daqui (recusado, com o texto de um que
    /// não existe), o 2 é o primeiro do host. Nunca a posição da lista
    /// filtrada, que agiria em silêncio noutro pane. No restrito, o 1 é o
    /// primeiro do host, como o `ls` de lá mostra.
    #[test]
    fn full_mode_opens_panes_at_the_position_its_own_ls_shows() {
        let shown = listing();
        let at = |n: usize| {
            shown
                .workspaces
                .iter()
                .flat_map(|w| w.panes.iter())
                .find(|p| p.position == n)
                .map(|p| p.id.clone())
        };
        assert_eq!(at(1).as_deref(), Some(LOCAL));
        assert_eq!(at(2).as_deref(), Some(MINE));
        let local = decide_line("split 1", RelayMode::Full);
        assert_eq!(
            local,
            Decision::Refuse {
                code: EXIT_TARGET,
                message: "no pane named '1' (see `tyba ls`)".into()
            }
        );
        let mine = dispatched(decide_line("split 2", RelayMode::Full));
        assert_eq!(mine.target.as_deref(), Some(MINE));
        assert_eq!((mine.session, mine.tab), (None, None));
        // O de outro host e o daqui pelo id: recusados; o que não existe sai
        // com o mesmo código.
        for foreign in [LOCAL, OTHER, "0000000d-0000-4000-8000-00000000ddd1"] {
            let decision = decide_line(&format!("split {foreign}"), RelayMode::Full);
            assert!(
                matches!(decision, Decision::Refuse { code, .. } if code == EXIT_TARGET),
                "{foreign}: {decision:?}"
            );
        }
        assert_eq!(
            dispatched(decide_line("split 1", RelayMode::Scoped))
                .target
                .as_deref(),
            Some(MINE)
        );
        // `new-tab -s`: a sessão se resolve na lista inteira e tem de ter
        // pane do host.
        assert_eq!(
            decide_line("new-tab -s work", RelayMode::Full),
            decide_line("new-tab -s work", RelayMode::Scoped)
        );
        for session in ["other", "local", "2"] {
            let decision = decide_line(&format!("new-tab -s {session}"), RelayMode::Full);
            assert!(
                matches!(decision, Decision::Refuse { code, .. } if code == EXIT_TARGET),
                "{session}: {decision:?}"
            );
        }
        assert_eq!(
            dispatched(decide_line("new-tab", RelayMode::Full)).session,
            None
        );
        assert!(is_scoped(RelayMode::Full, "split"));
        assert!(is_scoped(RelayMode::Full, "new-tab"));
        assert!(!is_scoped(RelayMode::Full, "capture"));
        assert!(is_scoped(RelayMode::Scoped, "capture"));
    }
}
