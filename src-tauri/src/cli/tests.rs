//! Fixtures sintéticas: títulos, nomes e ids escritos à mão.

use std::fs;
use std::sync::{Arc, Mutex};

use super::server::{ControlHandler, ControlServer};
use super::*;
use crate::layout::{LayoutManager, SplitKind};
use crate::session::store::Store;
use crate::session::{ObservedAgent, SessionId};

fn session(kind: SessionKind, title: &str) -> Session {
    Session {
        id: SessionId::new_v4(),
        kind,
        title: title.into(),
        repo_root: None,
        worktree: None,
        status: SessionStatus::Running,
        attention: false,
        created_at: chrono::Utc::now(),
        cwd: None,
        connection: Default::default(),
        connection_failure: None,
        agent_conversation_id: None,
        observed: None,
        remote_agent: None,
        remote_install: None,
        agent_model: None,
        status_note: None,
        subagents_working: false,
        agent_usage: None,
        last_turn: None,
        turn_open: false,
        last_words: None,
        turn_started_at_ms: None,
        turn_prompt: None,
        paused_at_ms: None,
        paused_ms: 0,
        waiting_since_ms: None,
        shell_resume_offer: false,
        epoch: 0,
        agent_conversation_cwd: None,
        profile: None,
        login_for: None,
        profile_mode: Default::default(),
        profile_hint: None,
        agent_profile_hint: None,
        agent_cwd: None,
        agent_runs_in: None,
        follows_cd: false,
        profile_born_in: None,
        owner: Default::default(),
    }
}

/// Dois workspaces: "api" com um shell e um claude lado a lado; "web" com um
/// shell onde a tela sugere um codex esperando.
fn fixture() -> (LayoutState, Vec<Session>) {
    let shell = session(SessionKind::Shell, "zsh");
    let mut agent = session(
        SessionKind::Agent {
            runner: AgentRunnerKind::ClaudeCode,
        },
        "corrige o parser",
    );
    agent.status = SessionStatus::AwaitingInput {
        hint: None,
        reason: Default::default(),
    };
    let mut observed = session(SessionKind::Shell, "web");
    observed.observed = Some(ObservedAgent {
        agent: "codex".into(),
        state: Some(ObservedState::AwaitingInput),
        kind: None,
    });

    let mgr = LayoutManager::new(Arc::new(Store::open_in_memory().unwrap()));
    mgr.create_workspace("api", None, shell.id).unwrap();
    let pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
    mgr.split_pane(pane, SplitKind::V, agent.id).unwrap();
    mgr.create_workspace("web", None, observed.id).unwrap();
    (mgr.state(), vec![shell, agent, observed])
}

#[test]
fn listing_follows_the_layout_with_global_positions_and_agent_state() {
    let (layout, sessions) = fixture();
    let listing = build_listing(&layout, &sessions);

    assert_eq!(listing.workspaces.len(), 2);
    let api = &listing.workspaces[0];
    assert_eq!(api.name, "api");
    let positions: Vec<usize> = listing
        .workspaces
        .iter()
        .flat_map(|w| w.panes.iter().map(|p| p.position))
        .collect();
    assert_eq!(positions, [1, 2, 3]);

    assert_eq!(api.panes[0].id, sessions[0].id.to_string());
    assert_eq!(api.panes[0].kind, "shell");
    assert_eq!(api.panes[0].agent, None);

    let claude = api.panes[1].agent.as_ref().unwrap();
    assert_eq!(claude.name, "claude");
    assert_eq!(claude.state.as_deref(), Some("awaiting_input"));
    assert!(!claude.observed);

    let codex = listing.workspaces[1].panes[0].agent.as_ref().unwrap();
    assert_eq!(codex.name, "codex");
    assert_eq!(codex.state.as_deref(), Some("awaiting_input"));
    assert!(codex.observed);
}

#[test]
fn listing_redacts_titles() {
    let (layout, mut sessions) = fixture();
    sessions[0].title = "export TOKEN=sk-ant-api03-FAKEFAKEFAKEFAKEFAKEFAKEFAKE".into();
    let listing = build_listing(&layout, &sessions);
    let label = &listing.workspaces[0].panes[0].label;
    assert!(!label.contains("FAKEFAKE"), "{label}");
}

#[test]
fn pane_of_unknown_session_is_left_out() {
    let (layout, sessions) = fixture();
    let listing = build_listing(&layout, &sessions[1..]);
    assert_eq!(listing.workspaces[0].panes.len(), 1);
    assert_eq!(listing.workspaces[0].panes[0].position, 1);
}

#[test]
fn unknown_op_is_usage_error() {
    let (layout, sessions) = fixture();
    let request = ControlRequest {
        v: PROTOCOL_VERSION,
        op: "rm".into(),
        ..Default::default()
    };
    assert_eq!(
        handle(&request, &layout, &sessions, fake_scrollback).code,
        Some(EXIT_USAGE)
    );
}

/// Scrollback sintético com um segredo de cada tipo que a redação conhece.
/// Os valores são de mentira, montados para casar com os padrões.
const FAKE_AWS: &str = "AKIAFAKEFAKEFAKEFAKE";
const FAKE_SK: &str = "sk-FAKEfakeFAKEfakeFAKEfake00";
const FAKE_KEY_BODY: &str = "RkFLRUZBS0VGQUtFRkFLRUZBS0VGQUtFRkFLRQ==";

fn fake_scrollback(_: SessionId) -> Option<Vec<ScreenRow>> {
    Some(
        [
            "$ echo oi",
            "oi",
            &format!("export AWS_ACCESS_KEY_ID={FAKE_AWS}"),
            &format!("token: {FAKE_SK}"),
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            FAKE_KEY_BODY,
            FAKE_KEY_BODY,
            "-----END OPENSSH PRIVATE KEY-----",
            "fim",
        ]
        .iter()
        .map(|s| ScreenRow {
            text: s.to_string(),
            wrapped: false,
        })
        .collect(),
    )
}

fn capture_request(target: &str, lines: Option<usize>) -> ControlRequest {
    ControlRequest {
        v: PROTOCOL_VERSION,
        op: "capture".into(),
        target: Some(target.into()),
        lines,
        ..Default::default()
    }
}

fn assert_clean(lines: &[String]) {
    let all = lines.join("\n");
    for secret in [FAKE_AWS, FAKE_SK, FAKE_KEY_BODY] {
        assert!(!all.contains(secret), "vazou {secret}:\n{all}");
    }
}

#[test]
fn capture_is_redacted_before_leaving_the_app() {
    let (layout, sessions) = fixture();
    let response = handle(
        &capture_request("1", None),
        &layout,
        &sessions,
        fake_scrollback,
    );
    let result: CaptureResult = serde_json::from_value(response.result.unwrap()).unwrap();
    assert_eq!(result.pane, sessions[0].id.to_string());
    assert_clean(&result.lines);
    assert_eq!(result.lines.first().map(String::as_str), Some("$ echo oi"));
    assert_eq!(result.lines.last().map(String::as_str), Some("fim"));
}

#[test]
fn lines_cuts_after_redacting_so_a_cut_key_body_still_hides() {
    let (layout, sessions) = fixture();
    // As 3 últimas: corpo, END, fim. Sem o BEGIN na janela, o corpo só some
    // porque a redação rodou no scrollback inteiro.
    let response = handle(
        &capture_request("1", Some(3)),
        &layout,
        &sessions,
        fake_scrollback,
    );
    let result: CaptureResult = serde_json::from_value(response.result.unwrap()).unwrap();
    assert_eq!(result.lines.len(), 3);
    assert_clean(&result.lines);
    assert_eq!(result.lines[2], "fim");
}

#[test]
fn capture_target_errors_follow_the_contract() {
    let (layout, mut sessions) = fixture();
    sessions[1].title = "zsh".into(); // dois panes chamados "zsh"
    let code = |target: &str| {
        handle(
            &capture_request(target, None),
            &layout,
            &sessions,
            fake_scrollback,
        )
        .code
    };
    assert_eq!(code("zsh"), Some(EXIT_TARGET), "ambíguo");
    assert_eq!(code("zz-nenhum"), Some(EXIT_TARGET), "não achado");
    // Número que não é posição. O passo do sufixo de id também lê dígitos
    // como hexa, e os ids são UUIDs aleatórios: um número fixo como "99"
    // casava com o fim de um id cerca de 1 vez em 85. Escolhe um que não
    // termine nenhum id desta rodada.
    let missing = (sessions.len() + 1..)
        .map(|n| n.to_string())
        .find(|n| {
            !sessions
                .iter()
                .any(|s| s.id.simple().to_string().ends_with(n.as_str()))
        })
        .unwrap();
    assert_eq!(
        code(&missing),
        Some(EXIT_TARGET),
        "número fora das posições"
    );
    assert_eq!(code(""), Some(EXIT_USAGE), "vazio");
    assert_eq!(code("web"), None, "rótulo único resolve");
}

#[test]
fn capture_of_a_pane_without_terminal_is_a_failure() {
    let (layout, sessions) = fixture();
    let response = handle(&capture_request("1", None), &layout, &sessions, |_| None);
    assert_eq!(response.code, Some(EXIT_FAILURE));
}

#[test]
fn capture_args_are_validated_locally() {
    let parsed = parse_args(&args(&["capture", "api", "--lines", "5", "--json"])).unwrap();
    assert_eq!(parsed.request, capture_request("api", Some(5)));
    assert!(parsed.json);
    let parsed = parse_args(&args(&["capture", "--lines=2", "api"])).unwrap();
    assert_eq!(parsed.request.lines, Some(2));
    for bad in [
        &["capture"][..],
        &["capture", "a", "b"],
        &["capture", "a", "--lines"],
        &["capture", "a", "--lines", "0"],
        &["capture", "a", "--lines", "dez"],
        &["ls", "api"],
        &["ls", "--lines", "3"],
    ] {
        assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
    }
}

/// As linhas físicas que um `vt100` de verdade guarda depois de `bytes`
/// (`PtyPool::scrollback_rows` lê as mesmas, com a flag de soft-wrap).
fn rows_after(bytes: &[u8], rows: u16, cols: u16) -> Vec<ScreenRow> {
    let mut parser = vt100::Parser::new(rows, cols, 100);
    parser.process(bytes);
    let screen = parser.screen();
    screen
        .rows(0, cols)
        .enumerate()
        .map(|(i, text)| ScreenRow {
            text,
            wrapped: screen.row_wrapped(i as u16),
        })
        .collect()
}

fn shaped(rows: Vec<ScreenRow>, trim: bool, unwrap: bool) -> Vec<String> {
    let request = ControlRequest {
        trim,
        unwrap,
        ..capture_request("1", None)
    };
    capture_lines(rows, &request)
}

#[test]
fn capture_keeps_screen_rows_and_unwrap_joins_soft_wraps() {
    // Tela de 10 colunas: a primeira linha quebra por largura; a segunda é
    // uma quebra de verdade (`\r\n`) e não junta nunca.
    let rows = rows_after(b"abcdefghijKLMNO\r\ncurta\r\nfim", 6, 10);
    assert!(rows[0].wrapped, "o vt100 marca o soft-wrap");

    assert_eq!(
        shaped(rows.clone(), false, false),
        ["abcdefghij", "KLMNO", "curta", "fim", "", ""],
        "sem flag: como na tela, com as linhas em branco do fim"
    );
    assert_eq!(
        shaped(rows.clone(), true, false),
        ["abcdefghij", "KLMNO", "curta", "fim"]
    );
    assert_eq!(
        shaped(rows.clone(), false, true),
        ["abcdefghijKLMNO", "curta", "fim", "", ""]
    );
    assert_eq!(
        shaped(rows, true, true),
        ["abcdefghijKLMNO", "curta", "fim"]
    );
}

#[test]
fn trim_only_drops_blank_lines_at_the_end() {
    let rows = rows_after(b"um\r\n\r\ndois\r\n", 6, 20);
    assert_eq!(shaped(rows, true, false), ["um", "", "dois"]);
}

#[test]
fn a_secret_split_by_the_width_is_redacted_even_without_unwrap() {
    // A chave cai partida em duas linhas da tela: sozinha, nenhuma metade
    // casa com o padrão. A redação roda na linha lógica inteira.
    let line = format!("token: {FAKE_SK}");
    let rows = rows_after(line.as_bytes(), 6, 16);
    assert!(rows[0].wrapped);
    for (trim, unwrap) in [(false, false), (true, false), (true, true)] {
        let out = shaped(rows.clone(), trim, unwrap);
        assert_clean(&out);
        assert!(
            !out.iter().any(|l| l.contains("FAKEfake")),
            "nem metade da chave sai: {out:?}"
        );
    }
}

#[test]
fn capture_flags_are_parsed() {
    let parsed = parse_args(&args(&["capture", "api", "--trim", "--unwrap"])).unwrap();
    assert!(parsed.request.trim && parsed.request.unwrap);
    let parsed = parse_args(&args(&["capture", "api"])).unwrap();
    assert!(!parsed.request.trim && !parsed.request.unwrap);
    assert!(parse_args(&args(&["ls", "--trim"])).is_err());
    assert!(parse_args(&args(&["run", "--unwrap", "--", "ls"])).is_err());
}

// ================================ `tyba whoami` ================================

fn whoami_request(pane: &str) -> ControlRequest {
    ControlRequest {
        v: PROTOCOL_VERSION,
        op: "whoami".into(),
        target: Some(pane.into()),
        ..Default::default()
    }
}

#[test]
fn whoami_says_where_the_pane_is() {
    let (layout, mut sessions) = fixture();
    sessions[1].cwd = Some(PathBuf::from("/projetos/api"));
    let pane = sessions[1].id.to_string();
    let response = handle(&whoami_request(&pane), &layout, &sessions, fake_scrollback);
    let w: WhoamiResult = serde_json::from_value(response.result.unwrap()).unwrap();
    assert!(w.exists);
    assert_eq!(w.pane, pane);
    assert_eq!(w.session, pane);
    assert_eq!(w.workspace.as_deref(), Some("api"));
    assert_eq!(w.label.as_deref(), Some("corrige o parser"));
    assert_eq!(w.cwd.as_deref(), Some("/projetos/api"));
}

#[test]
fn whoami_of_a_pane_that_is_gone_exits_with_3() {
    let (layout, sessions) = fixture();
    let gone = SessionId::new_v4().to_string();
    let response = handle(&whoami_request(&gone), &layout, &sessions, fake_scrollback);
    let result = response.result.unwrap();
    let w: WhoamiResult = serde_json::from_value(result.clone()).unwrap();
    assert!(!w.exists);
    assert_eq!(w.workspace, None);
    let invocation = parse_args(&args(&["whoami"])).unwrap();
    assert_eq!(command_exit_code(&invocation, &result), EXIT_TARGET);
    assert!(render_whoami(&w).contains("no longer exists"));

    let empty = handle(&whoami_request(""), &layout, &sessions, fake_scrollback);
    assert_eq!(empty.code, Some(EXIT_USAGE));
}

#[test]
fn whoami_takes_no_pane() {
    let parsed = parse_args(&args(&["whoami", "--json"])).unwrap();
    assert_eq!(parsed.request.op, "whoami");
    assert_eq!(parsed.request.target, None);
    assert!(parsed.json);
    assert!(parse_args(&args(&["whoami", "1"])).is_err());
}

// ================================ `tyba wait` ================================

#[test]
fn wait_args_and_durations() {
    let parsed = parse_args(&args(&["wait", "api"])).unwrap();
    assert_eq!(parsed.request.op, "wait");
    assert_eq!(parsed.request.target.as_deref(), Some("api"));
    assert_eq!(parsed.request.timeout_ms, None);
    for (text, ms) in [
        ("30s", 30_000),
        ("5m", 300_000),
        ("1h", 3_600_000),
        ("500ms", 500),
        ("7", 7_000),
    ] {
        let parsed = parse_args(&args(&["wait", "api", "--for", text])).unwrap();
        assert_eq!(parsed.request.timeout_ms, Some(ms), "{text}");
    }
    for bad in [
        &["wait"][..],
        &["wait", "a", "b"],
        &["wait", "a", "--for"],
        &["wait", "a", "--for", "0"],
        &["wait", "a", "--for", "dez"],
        &["wait", "a", "--for", "-3s"],
        &["ls", "--for", "3s"],
    ] {
        assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn wait_exits_with_the_command_code() {
    let invocation = parse_args(&args(&["wait", "api"])).unwrap();
    let code = |result: serde_json::Value| command_exit_code(&invocation, &result);
    assert_eq!(
        code(serde_json::json!({"pane": "p", "exit_code": 3, "waited": true})),
        3
    );
    // Já no prompt: o código do último comando.
    assert_eq!(
        code(serde_json::json!({"pane": "p", "exit_code": 2, "waited": false})),
        2
    );
    // Nenhum comando ainda: nada a esperar.
    assert_eq!(
        code(serde_json::json!({"pane": "p", "exit_code": null, "waited": false})),
        EXIT_OK
    );
    // Terminou sem o shell dizer o código.
    assert_eq!(
        code(serde_json::json!({"pane": "p", "exit_code": null, "waited": true})),
        EXIT_FAILURE
    );
}

#[test]
fn wait_for_a_pane_that_does_not_exist_is_target_error_over_the_socket() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl").join("control.sock");
    let (layout, sessions) = fixture();
    // O app de verdade resolve o alvo com o mesmo `resolve_target`.
    let handler: ControlHandler = Arc::new(move |req, _| {
        match resolve_target(
            &layout,
            &sessions,
            &req,
            req.target.as_deref().unwrap_or(""),
        ) {
            Ok(_) => ControlResponse::error(EXIT_FAILURE, "não devia chegar aqui"),
            Err(response) => response,
        }
    });
    let _server = ControlServer::bind(&socket, handler).unwrap();
    let (code, _, err) = run_capture(&["wait", "zz-nenhum"], &socket);
    assert_eq!(code, EXIT_TARGET);
    assert!(err.contains("no pane named"), "{err}");
}

// ======================= socket de verdade num tempdir =======================

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

fn serve_fixture(dir: &Path) -> (ControlServer, PathBuf) {
    let socket = dir.join("ctl").join("control.sock");
    let (layout, sessions) = fixture();
    let handler: ControlHandler =
        Arc::new(move |req, _| handle(&req, &layout, &sessions, fake_scrollback));
    (ControlServer::bind(&socket, handler).unwrap(), socket)
}

fn run_capture(list: &[&str], socket: &Path) -> (i32, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(&args(list), socket, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

/// Solta o servidor noutra thread e falha se o `Drop` não voltar: um `stop`
/// preso no `join()` da accept-thread travaria o teste para sempre.
fn drop_must_return(server: ControlServer, when: &str) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(server);
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok(),
        "o servidor não parou {when}: a accept-thread não acordou"
    );
}

#[test]
fn the_server_stops_when_the_socket_file_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let (server, socket) = serve_fixture(dir.path());
    fs::remove_file(&socket).unwrap();
    drop_must_return(server, "com o arquivo de socket apagado");
}

#[test]
fn the_server_stops_when_another_took_the_path_and_leaves_its_socket() {
    let dir = tempfile::tempdir().unwrap();
    let (old, socket) = serve_fixture(dir.path());
    let (new, _) = serve_fixture(dir.path());

    drop_must_return(old, "com o path religado por outro servidor");

    assert!(socket.exists(), "o stop do antigo apagou o socket do novo");
    let (code, _, err) = run_capture(&["ls"], &socket);
    assert_eq!(code, EXIT_OK, "o servidor novo ficou surdo: {err}");
    drop(new);
    assert!(!socket.exists());
}

#[test]
fn ls_over_the_socket_prints_the_listing() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket) = serve_fixture(dir.path());

    let (code, out, err) = run_capture(&["ls"], &socket);
    assert_eq!(code, EXIT_OK, "{err}");
    // A árvore: sessão → aba → pane, com a posição global do pane.
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("session api  "), "{out}");
    assert!(lines[1].starts_with("  tab 1  zsh  "), "{out}");
    assert!(lines[2].starts_with("    pane  1  "), "{out}");
    assert!(lines[3].starts_with("    pane  2  "), "{out}");
    assert!(lines[4].starts_with("session web  "), "{out}");
    assert!(lines[5].starts_with("  tab 1  web  "), "{out}");
    assert!(lines[6].starts_with("    pane  3  "), "{out}");
    assert!(out.contains("claude · waiting for you"), "{out}");
    assert!(out.contains("codex · waiting for you"), "{out}");
}

#[test]
fn ls_json_is_the_listing_itself() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket) = serve_fixture(dir.path());

    let (code, out, _) = run_capture(&["ls", "--json"], &socket);
    assert_eq!(code, EXIT_OK);
    let listing: Listing = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(listing.workspaces.len(), 2);
    let value: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let pane = &value["workspaces"][0]["panes"][1];
    for key in ["id", "position", "label", "kind", "agent"] {
        assert!(pane.get(key).is_some(), "campo {key} sumiu do --json");
    }
}

#[cfg(unix)]
#[test]
fn socket_and_its_dir_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket) = serve_fixture(dir.path());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(socket.parent().unwrap()), 0o700);
    assert_eq!(mode(&socket), 0o600);
}

#[test]
fn no_app_means_exit_4() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl").join("control.sock");
    let (code, _, err) = run_capture(&["ls"], &socket);
    assert_eq!(code, EXIT_NOT_RUNNING);
    assert!(err.contains("not running"), "{err}");
}

#[test]
fn bad_usage_is_exit_2_and_never_connects() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nada.sock");
    assert_eq!(run_capture(&["ls", "--xpto"], &socket).0, EXIT_USAGE);
    assert_eq!(run_capture(&["voa"], &socket).0, EXIT_USAGE);
}

#[cfg(unix)]
#[test]
fn socket_in_a_dir_open_to_others_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket) = serve_fixture(dir.path());
    std::fs::set_permissions(
        socket.parent().unwrap(),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let (code, _, err) = run_capture(&["ls"], &socket);
    assert_eq!(code, EXIT_FAILURE);
    assert!(err.contains("refused"), "{err}");
}

#[test]
fn error_code_from_the_app_becomes_the_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl").join("control.sock");
    let handler: ControlHandler =
        Arc::new(|_, _| ControlResponse::error(EXIT_TARGET, "ambiguous target: a, b"));
    let _server = ControlServer::bind(&socket, handler).unwrap();
    let (code, _, err) = run_capture(&["ls"], &socket);
    assert_eq!(code, EXIT_TARGET);
    assert!(err.contains("ambiguous"), "{err}");
}

#[test]
fn garbage_line_gets_a_usage_answer_not_a_crash() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket) = serve_fixture(dir.path());
    let mut stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    stream.write_all(b"isto nao e json\n").unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    let response: ControlResponse = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(response.code, Some(EXIT_USAGE));
}

#[test]
fn capture_over_the_socket_prints_redacted_text() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket) = serve_fixture(dir.path());

    let (code, out, err) = run_capture(&["capture", "1", "--lines", "4"], &socket);
    assert_eq!(code, EXIT_OK, "{err}");
    let lines: Vec<String> = out.lines().map(str::to_string).collect();
    assert_eq!(lines.len(), 4);
    assert_clean(&lines);

    let (code, out, _) = run_capture(&["capture", "1", "--json"], &socket);
    assert_eq!(code, EXIT_OK);
    let result: CaptureResult = serde_json::from_str(out.trim()).unwrap();
    assert_clean(&result.lines);

    assert_eq!(run_capture(&["capture", "nada"], &socket).0, EXIT_TARGET);
}

// ================================ `tyba run` ================================

fn run_request(command: &str) -> ControlRequest {
    ControlRequest {
        v: PROTOCOL_VERSION,
        op: "run".into(),
        command: Some(command.into()),
        ..Default::default()
    }
}

#[test]
fn run_args_take_the_command_after_the_double_dash() {
    let parsed = parse_args(&args(&[
        "run", "--wait", "--cwd", "/tmp", "--", "cargo", "test",
    ]))
    .unwrap();
    assert_eq!(parsed.request.op, "run");
    assert_eq!(parsed.request.command.as_deref(), Some("cargo test"));
    assert_eq!(parsed.request.cwd.as_deref(), Some("/tmp"));
    assert!(parsed.request.wait);
    // Depois do `--`, flag é do comando, não da CLI.
    let parsed = parse_args(&args(&["run", "--", "ls", "--json"])).unwrap();
    assert_eq!(parsed.request.command.as_deref(), Some("ls --json"));
    assert!(!parsed.json && !parsed.request.wait);
    for bad in [
        &["run"][..],
        &["run", "--"],
        &["run", "--", " "],
        &["run", "ls"],
        &["run", "--cwd"],
        &["run", "--lines", "3", "--", "ls"],
        &["ls", "--wait"],
        &["capture", "1", "--", "ls"],
    ] {
        assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn run_refuses_what_the_guard_rail_refuses() {
    for command in [
        "gh pr merge 12",
        "git push --no-verify origin feat",
        "git -c core.hooksPath=/dev/null push",
        "sh -c 'gh pr review 3 --approve'",
    ] {
        let response = checked_run_command(&run_request(command)).unwrap_err();
        assert_eq!(response.code, Some(EXIT_FAILURE), "{command}");
        assert!(response.error.unwrap().starts_with("TYBA:"), "{command}");
    }
    assert_eq!(
        checked_run_command(&run_request("  cargo test --lib  ")).unwrap(),
        "cargo test --lib"
    );
}

#[test]
fn run_refuses_more_than_one_line_or_control_characters() {
    // Um `\n` digitado viraria um segundo comando, fora do guarda-corpo.
    // E um TAB completaria `unset GIT_CONFI` para `GIT_CONFIG_COUNT` no zsh.
    for command in [
        "ls\ngh pr merge 1",
        "ls\rx",
        "ls\u{1b}[A",
        "ls\u{3}",
        "unset GIT_CONFI\t\t",
        "",
    ] {
        let response = checked_run_command(&run_request(command)).unwrap_err();
        assert_eq!(response.code, Some(EXIT_USAGE), "{command:?}");
    }
    assert!(checked_run_command(&run_request("printf 'a\\tb'")).is_ok());
}

#[test]
fn run_output_is_redacted_before_leaving_the_app() {
    let bytes = format!("ok\r\nexport AWS_ACCESS_KEY_ID={FAKE_AWS}\r\ntoken: {FAKE_SK}\r\nfim\r\n");
    let result = run_result(
        "pane-1".into(),
        waiters::Done {
            exit_code: Some(2),
            bytes: bytes.into_bytes(),
            cols: 120,
            rows: 32,
        },
    );
    assert_eq!(result.exit_code, Some(2));
    let lines = result.lines.unwrap();
    assert!(lines.iter().any(|l| l == "ok"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "fim"), "{lines:?}");
    assert_clean(&lines);
}

#[test]
fn run_wait_exits_with_the_command_code() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl").join("control.sock");
    let handler: ControlHandler = Arc::new(|req, _| {
        let code = if req.wait { Some(7) } else { None };
        ControlResponse::ok(
            serde_json::to_value(RunResult {
                pane: "pane-1".into(),
                exit_code: code,
                lines: req.wait.then(|| vec!["saida".to_string()]),
            })
            .unwrap(),
        )
    });
    let _server = ControlServer::bind(&socket, handler).unwrap();

    let (code, out, err) = run_capture(&["run", "--wait", "--", "false"], &socket);
    assert_eq!(code, 7, "{err}");
    assert_eq!(out, "saida\n");

    let (code, out, _) = run_capture(&["run", "--", "sleep", "9"], &socket);
    assert_eq!(code, EXIT_OK);
    assert_eq!(out, "pane-1\n");

    let (code, out, _) = run_capture(&["run", "--wait", "--json", "--", "false"], &socket);
    assert_eq!(code, 7);
    let result: RunResult = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(result.exit_code, Some(7));
}

#[test]
fn idempotency_key_travels_only_with_run_and_send_and_is_checked_locally() {
    let run = parse_args(&args(&["run", "--idempotency-key", "k-1", "--", "make"])).unwrap();
    assert_eq!(run.request.idempotency_key.as_deref(), Some("k-1"));
    let send = parse_args(&args(&[
        "send",
        "2",
        "--idempotency-key",
        "k-2",
        "--",
        "oi",
    ]))
    .unwrap();
    assert_eq!(send.request.idempotency_key.as_deref(), Some("k-2"));
    assert!(parse_args(&args(&["run", "--", "make"]))
        .unwrap()
        .request
        .idempotency_key
        .is_none());
    assert!(parse_args(&args(&["capture", "1", "--idempotency-key", "k"])).is_err());
    assert!(parse_args(&args(&[
        "run",
        "--idempotency-key",
        "com espaço",
        "--",
        "x"
    ]))
    .is_err());
    assert!(parse_args(&args(&["run", "--idempotency-key"])).is_err());
}

#[test]
fn a_repeated_run_with_the_same_key_gets_the_first_answer_over_the_socket() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl").join("control.sock");
    let cache = Arc::new(idempotency::Cache::default());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (seen, keys) = (calls.clone(), cache.clone());
    let handler: ControlHandler = Arc::new(move |req, _| {
        keys.run(&req, || {
            let n = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ControlResponse::ok(
                serde_json::to_value(RunResult {
                    pane: format!("pane-{n}"),
                    exit_code: None,
                    lines: None,
                })
                .unwrap(),
            )
        })
    });
    let _server = ControlServer::bind(&socket, handler).unwrap();

    let line = ["run", "--idempotency-key", "build-1", "--", "make"];
    assert_eq!(run_capture(&line, &socket).1, "pane-0\n");
    assert_eq!(
        run_capture(&line, &socket).1,
        "pane-0\n",
        "não rodou de novo"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let other = run_capture(
        &["run", "--idempotency-key", "build-1", "--", "rm"],
        &socket,
    );
    assert_eq!(other.0, EXIT_USAGE, "{}", other.2);
    assert_eq!(run_capture(&["run", "--", "make"], &socket).1, "pane-1\n");
}

#[test]
fn the_typed_line_keeps_the_command_inside_single_quotes() {
    // `!` fora de aspas simples seria expandido pelo histórico do shell
    // interativo DEPOIS do guarda-corpo ter olhado.
    assert_eq!(
        typed_run_line("echo mer ge; gh pr !#:1!#:2 12"),
        "eval 'echo mer ge; gh pr !#:1!#:2 12'"
    );
    assert_eq!(typed_run_line("echo 'a b'"), r"eval 'echo '\''a b'\'''");
}

#[test]
fn relative_cwd_is_resolved_where_the_cli_runs() {
    let parsed = parse_args(&args(&["run", "--cwd", "sub", "--", "ls"])).unwrap();
    let here = std::env::current_dir().unwrap().join("sub");
    assert_eq!(parsed.request.cwd.as_deref(), here.to_str());
    let parsed = parse_args(&args(&["run", "--cwd", "/abs", "--", "ls"])).unwrap();
    assert_eq!(parsed.request.cwd.as_deref(), Some("/abs"));
}

#[test]
fn the_handler_sees_when_the_client_goes_away() {
    use std::io::Write;
    use std::sync::mpsc;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl").join("control.sock");
    let (tx, rx) = mpsc::channel();
    let handler: ControlHandler = Arc::new(move |_, connected| {
        let alive_at_start = connected();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while connected() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = tx.send((alive_at_start, connected()));
        ControlResponse::error(EXIT_FAILURE, "fim")
    });
    let _server = ControlServer::bind(&socket, handler).unwrap();
    let mut stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    stream.write_all(b"{\"v\":1,\"op\":\"run\"}\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(100));
    drop(stream);
    let (alive_at_start, alive_at_end) =
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(alive_at_start);
    assert!(!alive_at_end);
}

// ============================== `tyba events` ==============================

/// O fixture e, depois, o mesmo com o shell fechado e o claude de volta a
/// rodar.
fn before_and_after() -> (Listing, Listing, Vec<Session>) {
    let (layout, sessions) = fixture();
    let before = build_listing(&layout, &sessions);
    let mut later: Vec<Session> = sessions[1..].to_vec();
    later[0].status = SessionStatus::Running;
    let after = build_listing(&layout, &later);
    (before, after, sessions)
}

#[test]
fn events_diff_names_what_closed_and_which_agent_changed() {
    let (before, after, sessions) = before_and_after();
    let events = events::diff(&before, &after);
    assert_eq!(
        events,
        vec![
            events::Event::PaneClosed {
                pane: sessions[0].id.to_string()
            },
            events::Event::Agent {
                pane: sessions[1].id.to_string(),
                agent: Some(AgentEntry {
                    name: "claude".into(),
                    state: Some("running".into()),
                    observed: false,
                }),
            },
        ]
    );
    assert!(events::diff(&after, &after).is_empty(), "sem mudança, nada");
}

#[test]
fn events_diff_reports_a_new_pane_with_its_redacted_label() {
    let (layout, mut sessions) = fixture();
    let after = build_listing(&layout, &sessions[1..]);
    sessions[0].title = "export TOKEN=sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789".into();
    let opened = build_listing(&layout, &sessions);
    let events = events::diff(&after, &opened);
    let Some(events::Event::PaneOpened {
        pane, label, kind, ..
    }) = events.first()
    else {
        panic!("esperava pane_opened: {events:?}");
    };
    assert_eq!(pane, &sessions[0].id.to_string());
    assert_eq!(kind, "shell");
    assert!(
        !label.contains("abcdefghijklmnop"),
        "rótulo sem redação: {label}"
    );
}

#[test]
fn events_json_lines_carry_the_event_name() {
    let line = serde_json::to_value(events::Event::PaneClosed { pane: "p1".into() }).unwrap();
    assert_eq!(
        line,
        serde_json::json!({"event": "pane_closed", "pane": "p1"})
    );
}

/// Aceita `limit` linhas e depois falha, como um `| head -n limit`.
struct Head {
    text: Arc<std::sync::Mutex<String>>,
    limit: usize,
}

impl Write for Head {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut text = self.text.lock().unwrap();
        if text.matches('\n').count() >= self.limit {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        text.push_str(&String::from_utf8_lossy(buf));
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn gen(mgr: &LayoutManager) -> u64 {
    mgr.versioned_state().0
}

#[test]
fn every_layout_write_raises_the_generation_read_with_the_state() {
    let (mgr, sessions) = live_fixture();
    let (before, state) = mgr.versioned_state();
    assert_eq!(state.workspaces.len(), 2);
    mgr.focus_session(sessions[0].id).unwrap();
    assert!(gen(&mgr) > before);
}

#[test]
fn subscribe_with_a_layout_read_before_a_newer_emit_does_not_regress() {
    let (mgr, mut sessions) = live_fixture();
    let hub = events::Hub::default();
    let (a, _, _) = hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .unwrap();
    // B lê o layout (L0)…
    let (old_gen, old_layout) = mgr.versioned_state();
    // …um pane abre e o emit_layout (L1) chega antes do lock de B.
    let fresh = session(SessionKind::Shell, "novo");
    sessions.push(fresh.clone());
    mgr.open_session(fresh.id).unwrap();
    hub.layout_changed(gen(&mgr), &mgr.state(), || sessions.clone());
    let (frames, _) = drain(&a);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].kind, "pane_opened");

    let (_b, _, snapshot) = hub
        .subscribe(old_gen, &old_layout, sessions.clone())
        .unwrap();
    let (frames, _) = drain(&a);
    assert!(frames.is_empty(), "pane_closed falso: {frames:?}");
    let id = fresh.id.to_string();
    assert!(
        snapshot
            .listing
            .workspaces
            .iter()
            .flat_map(|w| &w.panes)
            .any(|p| p.id == id),
        "o snapshot perdeu o pane"
    );
    // E o hub segue ouvindo o pane novo.
    let mut observed = fresh.clone();
    observed.observed = Some(ObservedAgent {
        agent: "codex".into(),
        state: Some(ObservedState::Idle),
        kind: None,
    });
    hub.session_changed(&observed);
    let (frames, _) = drain(&a);
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(frames[0].kind, "agent");
}

#[test]
fn a_status_emitted_between_the_list_and_the_lock_is_not_lost() {
    let (mgr, mut sessions) = live_fixture();
    let hub = events::Hub::default();
    let (sub, _, _) = hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .unwrap();
    let mut agent = session(
        SessionKind::Agent {
            runner: AgentRunnerKind::ClaudeCode,
        },
        "a",
    );
    sessions.push(agent.clone()); // a lista diz "rodando"
    mgr.open_session(agent.id).unwrap();
    agent.status = idle();
    hub.layout_changed(gen(&mgr), &mgr.state(), || {
        // O emit_status de "parado" chega com a lista já lida.
        let list = sessions.clone();
        hub.session_changed(&agent);
        list
    });
    let (frames, _) = drain(&sub);
    let last: serde_json::Value = serde_json::from_str(&frames.last().unwrap().payload).unwrap();
    // Seja no pane_opened, seja num quadro depois: o último diz "parado".
    assert_eq!(last["agent"]["state"], "idle", "{frames:?}");
}

#[test]
fn a_label_only_change_still_raises_the_revision() {
    let (mgr, sessions) = live_fixture();
    let hub = events::Hub::default();
    let (_sub, before, _) = hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .unwrap();
    let mut renamed = sessions[0].clone();
    renamed.title = "outro nome".into();
    hub.session_changed(&renamed);
    let (_other, after, snapshot) = hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .unwrap();
    assert!(after > before, "o ls mudou e a revision ficou");
    assert_eq!(snapshot.listing.workspaces[0].panes[0].label, "outro nome");
}

#[test]
fn an_abandoned_run_is_replayed_with_its_pane_and_never_runs_again() {
    let cache = idempotency::Cache::default();
    let request = ControlRequest {
        v: PROTOCOL_VERSION,
        op: "run".into(),
        command: Some("make".into()),
        wait: true,
        idempotency_key: Some("k".into()),
        ..Default::default()
    };
    let runs = std::cell::Cell::new(0);
    let first = cache.run(&request, || {
        runs.set(runs.get() + 1);
        abandoned_run("pane-7")
    });
    let again = cache.run(&request, || {
        runs.set(runs.get() + 1);
        ControlResponse::ok(serde_json::json!({}))
    });
    assert_eq!(runs.get(), 1, "não roda de novo");
    assert_eq!(again, first);
    assert!(again.error.as_deref().unwrap().contains("pane-7"));
    assert_eq!(again.result.unwrap()["pane"], "pane-7");
}

#[test]
fn send_confirmation_waits_for_the_agent_not_for_the_client() {
    let start = std::time::Instant::now();
    let step = std::time::Duration::from_millis(5);
    // O agente começa depois de alguns giros: entregue, mesmo que o cliente
    // já tenha ido embora (a função nem sabe do cliente).
    let delivered = confirm_delivery(
        || start.elapsed() >= std::time::Duration::from_millis(30),
        start + std::time::Duration::from_secs(5),
        step,
    );
    assert!(delivered);
    let never = confirm_delivery(|| false, std::time::Instant::now(), step);
    assert!(!never, "no prazo, sem turno, não entregue");
}

/// O layout vivo do fixture (dá para abrir pane depois) e as sessões.
fn live_fixture() -> (LayoutManager, Vec<Session>) {
    let (_, sessions) = fixture();
    let mgr = LayoutManager::new(Arc::new(Store::open_in_memory().unwrap()));
    mgr.create_workspace("api", None, sessions[0].id).unwrap();
    let pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
    mgr.split_pane(pane, SplitKind::V, sessions[1].id).unwrap();
    mgr.create_workspace("web", None, sessions[2].id).unwrap();
    (mgr, sessions)
}

fn with_status(session: &Session, status: SessionStatus) -> Session {
    let mut s = session.clone();
    s.status = status;
    s
}

fn idle() -> SessionStatus {
    SessionStatus::Idle { summary: None }
}

fn drain(sub: &events::Subscriber) -> (Vec<events::Pending>, bool) {
    sub.next_batch(std::time::Duration::from_millis(1))
}

#[test]
fn hub_snapshot_is_the_ls_and_a_change_that_comes_and_goes_shows_twice() {
    let (mgr, sessions) = live_fixture();
    let hub = events::Hub::default();
    let (sub, revision, snapshot) = hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .unwrap();
    assert_eq!(snapshot.through_seq, 0);
    assert_eq!(snapshot.listing, build_listing(&mgr.state(), &sessions));
    assert_eq!(revision, 1, "o primeiro estado já é uma revisão");

    // Esperando → parado → esperando, sem ninguém ler no meio: o polling
    // antigo não via nada; aqui são dois eventos, cada um na sua revisão.
    let claude = &sessions[1];
    hub.session_changed(&with_status(claude, idle()));
    hub.session_changed(claude);
    let (frames, overflow) = drain(&sub);
    assert!(!overflow);
    let states: Vec<(&str, u64, serde_json::Value)> = frames
        .iter()
        .map(|f| {
            let payload: serde_json::Value = serde_json::from_str(&f.payload).unwrap();
            (f.kind, f.revision, payload["agent"]["state"].clone())
        })
        .collect();
    assert_eq!(
        states,
        vec![
            ("agent", 2, serde_json::json!("idle")),
            ("agent", 3, serde_json::json!("awaiting_input")),
        ]
    );
    hub.unsubscribe(&sub);
    assert_eq!(hub.subscriber_count(), 0);
}

#[test]
fn hub_layout_change_opens_and_closes_panes_with_redacted_label() {
    let (mgr, mut sessions) = live_fixture();
    let hub = events::Hub::default();
    let (sub, _, _) = hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .unwrap();

    let secret = session(
        SessionKind::Shell,
        "export TOKEN=sk-ant-api03-FAKEFAKEFAKEFAKEFAKEFAKEFAKE",
    );
    // Nasce (emit_status) antes de ter pane: o hub ignora e pega pelo layout.
    hub.session_changed(&secret);
    sessions.push(secret.clone());
    mgr.open_session(secret.id).unwrap();
    hub.layout_changed(gen(&mgr), &mgr.state(), || sessions.clone());
    let (frames, _) = drain(&sub);
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(frames[0].kind, "pane_opened");
    assert!(frames[0].payload.contains(&secret.id.to_string()));
    assert!(
        !frames[0].payload.contains("FAKEFAKE"),
        "rótulo sem redação: {}",
        frames[0].payload
    );

    let pane = mgr.pane_of_session(secret.id).unwrap();
    mgr.close_pane(pane).unwrap();
    hub.layout_changed(gen(&mgr), &mgr.state(), Vec::new);
    let (frames, _) = drain(&sub);
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(frames[0].kind, "pane_closed");
}

/// `swap` e `move` passam pelo `write()` do layout: a geração sobe, a
/// revisão do hub também, e o pane segue o mesmo (nem fecha nem abre). Um
/// layout lido antes deles, que chega atrasado, não desfaz a mudança.
#[test]
fn hub_swap_and_move_raise_generation_and_revision_without_closing_panes() {
    use crate::layout::arrange::Direction;
    let (mgr, sessions) = live_fixture();
    let hub = events::Hub::default();
    let (sub, first, _) = hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .unwrap();
    let pane_of = |i: usize| mgr.pane_of_session(sessions[i].id).unwrap();
    let ids = |listing: &Listing| -> Vec<Vec<String>> {
        listing
            .workspaces
            .iter()
            .map(|w| w.panes.iter().map(|p| p.id.clone()).collect())
            .collect()
    };
    let (stale_gen, stale) = mgr.versioned_state();

    mgr.swap_panes(pane_of(0), pane_of(1)).unwrap();
    assert!(gen(&mgr) > stale_gen, "swap sem subir a geração");
    hub.layout_changed(gen(&mgr), &mgr.state(), || sessions.clone());
    let (_s, after_swap, snapshot) = hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .unwrap();
    assert!(after_swap > first, "swap sem subir a revisão");
    let id = |i: usize| sessions[i].id.to_string();
    assert_eq!(
        ids(&snapshot.listing),
        vec![vec![id(1), id(0)], vec![id(2)]]
    );

    let before_move = gen(&mgr);
    mgr.move_pane(pane_of(0), pane_of(2), Direction::Right, None)
        .unwrap();
    assert!(gen(&mgr) > before_move, "move sem subir a geração");
    hub.layout_changed(gen(&mgr), &mgr.state(), || sessions.clone());
    let (frames, overflow) = drain(&sub);
    assert!(!overflow);
    // Swap e move não abrem nem fecham pane: só movem.
    assert!(!frames.is_empty(), "swap/move sem pane_moved");
    assert!(
        frames.iter().all(|f| f.kind == "pane_moved"),
        "swap/move não abrem nem fecham pane: {frames:?}"
    );
    assert!(
        frames
            .iter()
            .any(|f| f.payload.contains(&format!("\"pane\":\"{}\"", id(0)))),
        "o pane levado para o outro workspace tem de aparecer: {frames:?}"
    );

    // O layout de antes do swap chega atrasado: o hub não regride.
    hub.layout_changed(stale_gen, &stale, || sessions.clone());
    let (_m, after_move, snapshot) = hub.subscribe(stale_gen, &stale, sessions.clone()).unwrap();
    assert!(after_move > after_swap, "move sem subir a revisão");
    assert_eq!(
        ids(&snapshot.listing),
        vec![vec![id(1)], vec![id(2), id(0)]]
    );
    assert!(drain(&sub).0.is_empty());
}

#[test]
fn hub_layout_never_overwrites_a_newer_session_with_the_list_read_before() {
    let (mgr, sessions) = live_fixture();
    let hub = events::Hub::default();
    let (sub, _, _) = hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .unwrap();
    hub.session_changed(&with_status(&sessions[1], idle()));
    let _ = drain(&sub);
    // A lista velha (claude esperando) chega depois do emit mais novo.
    hub.layout_changed(gen(&mgr), &mgr.state(), || sessions.clone());
    let (frames, _) = drain(&sub);
    assert!(frames.is_empty(), "voltou ao estado velho: {frames:?}");
}

#[test]
fn hub_backlog_overflow_drops_the_queue_and_flags_it() {
    let (mgr, sessions) = live_fixture();
    let hub = events::Hub::with_backlog(200);
    let (sub, _, _) = hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .unwrap();
    for i in 0..10 {
        let status = if i % 2 == 0 {
            idle()
        } else {
            SessionStatus::Running
        };
        hub.session_changed(&with_status(&sessions[1], status));
    }
    let (frames, overflow) = drain(&sub);
    assert!(overflow, "a fila tinha de estourar");
    assert!(frames.is_empty(), "nada da fila estourada sai");
    // Estourada, fica estourada até a conexão fechar.
    hub.session_changed(&sessions[1]);
    assert!(drain(&sub).1);
}

#[test]
fn hub_caps_how_many_streams_are_open() {
    let (mgr, sessions) = live_fixture();
    let hub = events::Hub::default();
    let subs: Vec<_> = (0..events::MAX_SUBSCRIBERS)
        .map(|_| {
            hub.subscribe(gen(&mgr), &mgr.state(), sessions.clone())
                .unwrap()
                .0
        })
        .collect();
    assert!(hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .is_err());
    hub.unsubscribe(&subs[0]);
    assert!(hub
        .subscribe(gen(&mgr), &mgr.state(), sessions.clone())
        .is_ok());
}

#[test]
fn json_line_keeps_the_old_fields_and_adds_seq_and_revision() {
    let event = events::Event::PaneClosed { pane: "p1".into() };
    let line: serde_json::Value =
        serde_json::from_str(&events::line_of(&event, true, Some(4), 9)).unwrap();
    assert_eq!(
        line,
        serde_json::json!({"event": "pane_closed", "pane": "p1", "seq": 4, "revision": 9})
    );
    assert_eq!(
        events::line_of(&event, false, Some(4), 9),
        events::render(&event)
    );
}

type Shared = Arc<std::sync::Mutex<(LayoutState, Vec<Session>)>>;

fn serve_events(dir: &Path, hub: Arc<events::Hub>, shared: Shared) -> (ControlServer, PathBuf) {
    let socket = dir.join("ctl").join("control.sock");
    let handler: ControlHandler =
        Arc::new(|_, _| ControlResponse::error(EXIT_FAILURE, "só events"));
    let feed = super::server::EventsFeed {
        hub,
        state: Arc::new(move || {
            let (layout, sessions) = shared.lock().unwrap().clone();
            (0, layout, sessions)
        }),
        remote: None,
    };
    (
        ControlServer::bind_with_events(&socket, handler, Some(feed)).unwrap(),
        socket,
    )
}

fn wait_for(cond: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !cond() {
        assert!(std::time::Instant::now() < deadline, "esperou demais");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn events_stream_has_gapless_seq_and_a_snapshot_that_says_where_it_stops() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;

    let dir = tempfile::tempdir().unwrap();
    let (mgr, mut sessions) = live_fixture();
    let hub = Arc::new(events::Hub::default());
    let shared: Shared = Arc::new(std::sync::Mutex::new((mgr.state(), sessions.clone())));
    let (_server, socket) = serve_events(dir.path(), hub.clone(), shared);

    let stream = UnixStream::connect(&socket).unwrap();
    (&stream)
        .write_all(b"{\"v\":1,\"op\":\"events\"}\n")
        .unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let mut lines = BufReader::new(&stream).lines();
    let mut next =
        || -> serde_json::Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    let snapshot = next();
    assert_eq!(snapshot["type"], "snapshot");
    assert_eq!(snapshot["seq"], 0);
    assert_eq!(snapshot["payload"]["through_seq"], 0);
    let base = snapshot["revision"].as_u64().unwrap();
    let api_panes = snapshot["payload"]["listing"]["workspaces"][0]["panes"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(api_panes, 2);

    hub.session_changed(&with_status(&sessions[1], idle()));
    let secret = session(
        SessionKind::Shell,
        "curl -H 'Authorization: Bearer sk-ant-api03-FAKEFAKEFAKEFAKEFAKEFAKE'",
    );
    sessions.push(secret.clone());
    mgr.open_session(secret.id).unwrap();
    hub.layout_changed(gen(&mgr), &mgr.state(), || sessions.clone());
    hub.session_changed(&sessions[1]);

    let frames = [next(), next(), next()];
    let seqs: Vec<u64> = frames.iter().map(|f| f["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, [1, 2, 3], "seq sem buraco");
    let revisions: Vec<u64> = frames
        .iter()
        .map(|f| f["revision"].as_u64().unwrap())
        .collect();
    assert_eq!(revisions, [base + 1, base + 2, base + 3]);
    assert_eq!(frames[0]["type"], "agent");
    assert_eq!(frames[0]["payload"]["agent"]["state"], "idle");
    assert_eq!(frames[1]["type"], "pane_opened");
    assert!(
        !frames[1].to_string().contains("FAKEFAKE"),
        "rótulo sem redação: {}",
        frames[1]
    );
    assert_eq!(frames[2]["payload"]["agent"]["state"], "awaiting_input");
}

#[test]
fn events_stream_with_another_protocol_version_is_refused_without_subscribing() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;

    let dir = tempfile::tempdir().unwrap();
    let (mgr, sessions) = live_fixture();
    let shared: Shared = Arc::new(std::sync::Mutex::new((mgr.state(), sessions)));
    let hub = Arc::new(events::Hub::default());
    let (_server, socket) = serve_events(dir.path(), hub.clone(), shared);
    let stream = UnixStream::connect(&socket).unwrap();
    (&stream)
        .write_all(b"{\"v\":99,\"op\":\"events\"}\n")
        .unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    assert!(line.contains("\"ok\":false"), "{line}");
    assert_eq!(hub.subscriber_count(), 0);
}

#[test]
fn events_client_prints_pushed_changes_and_stops_when_the_output_closes() {
    let dir = tempfile::tempdir().unwrap();
    let (mgr, sessions) = live_fixture();
    let hub = Arc::new(events::Hub::default());
    let shared: Shared = Arc::new(std::sync::Mutex::new((mgr.state(), sessions.clone())));
    let (_server, socket) = serve_events(dir.path(), hub.clone(), shared);

    let text = Arc::new(std::sync::Mutex::new(String::new()));
    let printed = text.clone();
    let client = std::thread::spawn(move || {
        let mut out = Head {
            text: printed,
            limit: 2,
        };
        let mut err = Vec::new();
        let code = run(&args(&["events"]), &socket, &mut out, &mut err);
        (code, String::from_utf8(err).unwrap())
    });
    wait_for(|| hub.subscriber_count() == 1);
    // Vai e volta até a saída fechar (o `Head` aceita duas linhas).
    let mut i = 0;
    while !client.is_finished() {
        let status = if i % 2 == 0 {
            SessionStatus::Running
        } else {
            sessions[1].status.clone()
        };
        hub.session_changed(&with_status(&sessions[1], status));
        i += 1;
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(i < 250, "o cliente não saiu");
    }
    let (code, err) = client.join().unwrap();
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.starts_with("watching TYBA"), "{err}");
    let text = text.lock().unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].contains("claude · running"), "{text}");
    assert!(lines[1].contains("claude · waiting for you"), "{text}");
}

#[test]
fn events_client_rereads_when_its_queue_overflows() {
    let dir = tempfile::tempdir().unwrap();
    let (mgr, sessions) = live_fixture();
    // Qualquer evento estoura a fila: toda mudança vira "feche e releia".
    let hub = Arc::new(events::Hub::with_backlog(1));
    let shared: Shared = Arc::new(std::sync::Mutex::new((mgr.state(), sessions.clone())));
    let (_server, socket) = serve_events(dir.path(), hub.clone(), shared.clone());

    let text = Arc::new(std::sync::Mutex::new(String::new()));
    let printed = text.clone();
    let client = std::thread::spawn(move || {
        let mut out = Head {
            text: printed,
            limit: 1,
        };
        let mut err = Vec::new();
        let code = run(&args(&["events", "--json"]), &socket, &mut out, &mut err);
        (code, String::from_utf8(err).unwrap())
    });
    wait_for(|| hub.subscriber_count() == 1);
    let mut i = 0;
    while !client.is_finished() {
        let status = if i % 2 == 0 {
            SessionStatus::Running
        } else {
            sessions[1].status.clone()
        };
        let changed = with_status(&sessions[1], status);
        shared.lock().unwrap().1[1] = changed.clone();
        hub.session_changed(&changed);
        i += 1;
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(i < 200, "o cliente não saiu");
    }
    let (code, err) = client.join().unwrap();
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.contains("rereading the state"), "{err}");
    let text = text.lock().unwrap();
    let first: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(first["event"], "agent");
    assert!(first.get("seq").is_none(), "linha de releitura não tem seq");
    assert!(first["revision"].as_u64().is_some());
}

#[test]
fn events_without_the_app_is_exit_4_and_extra_args_are_usage() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl").join("control.sock");
    assert_eq!(run_capture(&["events"], &socket).0, EXIT_NOT_RUNNING);
    assert_eq!(run_capture(&["events", "p1"], &socket).0, EXIT_USAGE);
    assert_eq!(
        run_capture(&["events", "--lines", "3"], &socket).0,
        EXIT_USAGE
    );
}

// =============================== `tyba send` ===============================

fn send_request(text: &str) -> ControlRequest {
    ControlRequest {
        v: PROTOCOL_VERSION,
        op: "send".into(),
        target: Some("2".into()),
        text: Some(text.into()),
        ..Default::default()
    }
}

#[test]
fn send_args_take_the_pane_then_the_text_with_or_without_double_dash() {
    for list in [
        &["send", "2", "rode", "os", "testes"][..],
        &["send", "2", "--", "rode", "os", "testes"][..],
        &["send", "--json", "2", "rode os testes"][..],
    ] {
        let invocation = parse_args(&args(list)).unwrap();
        assert_eq!(invocation.request.op, "send");
        assert_eq!(invocation.request.target.as_deref(), Some("2"));
        assert_eq!(invocation.request.text.as_deref(), Some("rode os testes"));
    }
    for bad in [
        &["send"][..],
        &["send", "2"][..],
        &["send", "2", "--wait", "oi"][..],
        &["send", "2", "--lines", "3", "oi"][..],
        &["send", "2", "a", "--", "b"][..],
    ] {
        assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn send_refuses_what_the_guard_rail_refuses() {
    for text in [
        "gh pr merge 12",
        "git push --no-verify origin main",
        "git -c core.hooksPath=/dev/null push",
    ] {
        let response = checked_send_text(&send_request(text)).unwrap_err();
        assert_eq!(response.code, Some(EXIT_FAILURE), "{text}");
    }
}

#[test]
fn send_refuses_slash_commands_exit_and_control_characters() {
    for text in [
        "/exit",
        " /quit",
        "/meu-comando x",
        "exit",
        "QUIT",
        "!gh pr merge 42 --admin",
        " !git push --no-verify origin main",
    ] {
        let response = checked_send_text(&send_request(text)).unwrap_err();
        assert_eq!(response.code, Some(EXIT_FAILURE), "{text}");
    }
    for text in ["", "   ", "oi\nrm -rf x", "oi\r", "a\tb", "\x1b[A"] {
        let response = checked_send_text(&send_request(text)).unwrap_err();
        assert_eq!(response.code, Some(EXIT_USAGE), "{text:?}");
    }
    assert_eq!(
        checked_send_text(&send_request("  rode os testes e me diga  ")).unwrap(),
        "rode os testes e me diga"
    );
    assert!(checked_send_text(&send_request("exit code do teste?")).is_ok());
}

#[test]
fn send_only_reaches_an_idle_agent_and_never_a_shell_prompt() {
    use crate::session::SessionStatus;
    let idle = SessionStatus::Idle { summary: None };
    let running = SessionStatus::Running;
    let asking = crate::status::agent_events::native_prompt_status(None);
    let text = SendInput::Text;
    // agente no pane, parado, shell de trás fora do prompt: entrega.
    assert_eq!(send_refusal(text, true, &idle, Some(false)), None);
    assert_eq!(send_refusal(text, true, &idle, None), None);
    // sem agente: o texto viraria comando de shell.
    assert!(send_refusal(text, false, &idle, Some(false)).is_some());
    // o agente saiu e o shell voltou ao prompt, mesmo com status velho.
    assert!(send_refusal(text, true, &idle, Some(true)).is_some());
    // trabalhando ou pedindo permissão (não `Idle`).
    assert!(send_refusal(text, true, &running, Some(false)).is_some());
    assert!(send_refusal(text, true, &asking, Some(false)).is_some());
}

#[test]
fn notification_deny_only_reaches_an_open_native_prompt() {
    use crate::session::{AwaitingReason, SessionStatus};
    let deny = SendInput::NotificationDeny;
    let asking = crate::status::agent_events::native_prompt_status(Some("rm -rf x".into()));
    // o prompt nativo ainda aberto, agente na frente: o Esc vai.
    assert_eq!(send_refusal(deny, true, &asking, Some(false)), None);
    assert_eq!(send_refusal(deny, true, &asking, None), None);
    // o Esc é a única coisa que passa: os bytes são fixos.
    assert_eq!(
        SendInput::NotificationDeny.fixed_bytes(),
        Some(&b"\x1b"[..])
    );
    assert_eq!(SendInput::Text.fixed_bytes(), None);
    // já respondido, trabalhando, parado ou outro tipo de espera: nada.
    for status in [
        SessionStatus::Running,
        SessionStatus::Idle { summary: None },
        SessionStatus::AwaitingInput {
            hint: None,
            reason: AwaitingReason::Reply,
        },
        SessionStatus::AwaitingInput {
            hint: None,
            reason: AwaitingReason::Approval,
        },
        SessionStatus::Exited { code: 0 },
        SessionStatus::Failed { reason: "x".into() },
    ] {
        assert!(
            send_refusal(deny, true, &status, Some(false)).is_some(),
            "{status:?}"
        );
    }
    // sem agente na frente, ou o shell voltou ao prompt: o Esc iria ao shell.
    assert!(send_refusal(deny, false, &asking, Some(false)).is_some());
    assert!(send_refusal(deny, true, &asking, Some(true)).is_some());
}

#[test]
fn send_exits_by_the_delivery_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    for (delivered, code, text) in [
        (true, EXIT_OK, "delivered to p1"),
        (false, EXIT_FAILURE, "did not start"),
    ] {
        let socket = dir
            .path()
            .join(format!("ctl-{delivered}"))
            .join("control.sock");
        let handler: ControlHandler = Arc::new(move |req, _| {
            assert_eq!(req.op, "send");
            assert_eq!(req.text.as_deref(), Some("oi"));
            ControlResponse::ok(
                serde_json::to_value(SendResult {
                    pane: "p1".into(),
                    delivered,
                })
                .unwrap(),
            )
        });
        let _server = ControlServer::bind(&socket, handler).unwrap();
        let (exit, out, _) = run_capture(&["send", "2", "oi"], &socket);
        assert_eq!(exit, code);
        assert!(out.contains(text), "{out}");
    }
}

// ============================== `tyba skill` ===============================

#[test]
fn skill_prints_a_claude_skill_without_touching_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nada.sock");
    let (code, out, _) = run_capture(&["skill"], &socket);
    assert_eq!(code, EXIT_OK);
    assert!(out.starts_with("---\nname: tyba\n"), "{out}");
    for command in [
        "tyba run",
        "tyba ls",
        "tyba capture",
        "tyba events",
        "tyba send",
    ] {
        assert!(out.contains(command), "a skill não fala de {command}");
    }
    assert_eq!(run_capture(&["skill", "x"], &socket).0, EXIT_USAGE);
}

#[test]
fn run_split_is_a_flag_of_run_only() {
    let parsed = parse_args(&args(&["run", "--split", "--wait", "--", "cargo", "test"])).unwrap();
    assert!(parsed.split && parsed.request.wait);
    assert_eq!(parsed.request.command.as_deref(), Some("cargo test"));
    // O pane de origem não vem do parse: o `run` lê o env depois.
    assert_eq!(parsed.request.split_of, None);
    assert!(!parse_args(&args(&["run", "--", "ls"])).unwrap().split);
    // Depois do `--`, `--split` é do comando.
    let parsed = parse_args(&args(&["run", "--", "ls", "--split"])).unwrap();
    assert!(!parsed.split);
    assert_eq!(parsed.request.command.as_deref(), Some("ls --split"));
    for bad in [
        &["ls", "--split"][..],
        &["capture", "1", "--split"],
        &["send", "1", "--split"],
    ] {
        assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn split_outside_a_tyba_pane_is_a_usage_error() {
    assert!(split_origin(None).is_err());
    assert!(split_origin(Some("  ".into())).is_err());
    let id = SessionId::new_v4().to_string();
    assert_eq!(split_origin(Some(id.clone())), Ok(id));
}

#[test]
fn split_origin_travels_in_the_request_and_is_omitted_without_it() {
    let plain = serde_json::to_value(run_request("ls")).unwrap();
    assert!(plain.get("split_of").is_none());
    let split = ControlRequest {
        split_of: Some("abc".into()),
        ..run_request("ls")
    };
    let back: ControlRequest =
        serde_json::from_value(serde_json::to_value(&split).unwrap()).unwrap();
    assert_eq!(back.split_of.as_deref(), Some("abc"));
}

#[test]
fn layout_args_take_one_pane_and_resize_a_percent() {
    for op in ["focus", "close"] {
        let parsed = parse_args(&args(&[op, "api", "--json"])).unwrap();
        assert_eq!(parsed.request.op, op);
        assert_eq!(parsed.request.target.as_deref(), Some("api"));
        assert!(parsed.json);
    }
    let parsed = parse_args(&args(&["resize", "2", "30"])).unwrap();
    assert_eq!(parsed.request.target.as_deref(), Some("2"));
    assert_eq!(parsed.request.percent, Some(30));
    assert_eq!(
        parse_args(&args(&["resize", "2", "70%"]))
            .unwrap()
            .request
            .percent,
        Some(70)
    );
    for bad in [
        &["focus"][..],
        &["close", "1", "2"],
        &["focus", "1", "--lines", "3"],
        &["resize", "1"],
        &["resize", "1", "5"],
        &["resize", "1", "95"],
        &["resize", "1", "0.3"],
        &["resize", "1", "30", "x"],
    ] {
        assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn zoom_swap_move_and_directional_focus_args() {
    let zoom = parse_args(&args(&["zoom", "api"])).unwrap();
    assert_eq!(
        (zoom.request.op.as_str(), zoom.request.target.as_deref()),
        ("zoom", Some("api"))
    );

    let swap = parse_args(&args(&["swap", "1", "3", "--json"])).unwrap();
    assert_eq!(swap.request.target.as_deref(), Some("1"));
    assert_eq!(swap.request.other.as_deref(), Some("3"));
    assert!(swap.json);

    let moved = parse_args(&args(&["move", "1", "right", "api", "30%"])).unwrap();
    assert_eq!(moved.request.target.as_deref(), Some("1"));
    assert_eq!(moved.request.direction.as_deref(), Some("right"));
    assert_eq!(moved.request.other.as_deref(), Some("api"));
    assert_eq!(moved.request.percent, Some(30));
    let plain = parse_args(&args(&["move", "1", "up", "2"])).unwrap();
    assert_eq!(plain.request.percent, None);

    for dir in ["left", "right", "up", "down", "back"] {
        let focus = parse_args(&args(&["focus", &format!("--{dir}")])).unwrap();
        assert_eq!(focus.request.direction.as_deref(), Some(dir));
        assert_eq!(focus.request.target, None);
    }
    // Sem direção, `focus` segue pedindo um pane.
    assert_eq!(
        parse_args(&args(&["focus", "api"]))
            .unwrap()
            .request
            .direction,
        None
    );

    for bad in [
        &["zoom"][..],
        &["zoom", "1", "2"],
        &["swap", "1"],
        &["swap", "1", "2", "3"],
        &["move", "1", "right"],
        &["move", "1", "sideways", "2"],
        &["move", "1", "left", "2", "95"],
        &["move", "1", "left", "2", "30", "x"],
        &["focus", "--left", "api"],
        &["focus", "--left", "--back"],
        &["zoom", "--left"],
    ] {
        assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn layout_result_json_only_carries_zoomed_for_zoom() {
    let plain = serde_json::to_value(LayoutResult {
        pane: "p".into(),
        zoomed: None,
    })
    .unwrap();
    assert_eq!(plain, serde_json::json!({"pane": "p"}));
    let zoom = serde_json::to_value(LayoutResult {
        pane: "p".into(),
        zoomed: Some(true),
    })
    .unwrap();
    assert_eq!(zoom, serde_json::json!({"pane": "p", "zoomed": true}));
}

#[test]
fn close_refuses_an_agent_that_is_working_or_waiting_like_the_app_asks() {
    let agent = |status| Session {
        status,
        ..session(
            SessionKind::Agent {
                runner: AgentRunnerKind::ClaudeCode,
            },
            "a",
        )
    };
    assert!(close_refusal(&agent(SessionStatus::Running)).is_some());
    assert!(close_refusal(&agent(SessionStatus::AwaitingInput {
        hint: None,
        reason: Default::default(),
    }))
    .is_some());
    assert!(close_refusal(&agent(SessionStatus::Idle { summary: None })).is_none());
    assert!(close_refusal(&agent(SessionStatus::Exited { code: 0 })).is_none());
    assert!(close_refusal(&session(SessionKind::Shell, "zsh")).is_none());
}

#[test]
fn layout_ops_print_nothing_and_json_carries_the_pane() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl").join("control.sock");
    let handler: ControlHandler = Arc::new(|req, _| {
        assert_eq!(req.target.as_deref(), Some("api"));
        ControlResponse::ok(serde_json::json!({"pane": "p-1"}))
    });
    let _server = ControlServer::bind(&socket, handler).unwrap();
    assert_eq!(
        run_capture(&["focus", "api"], &socket),
        (EXIT_OK, String::new(), String::new())
    );
    let (code, out, _) = run_capture(&["close", "api", "--json"], &socket);
    assert_eq!(code, EXIT_OK);
    assert_eq!(out, "{\"pane\":\"p-1\"}\n");
}

#[test]
fn skill_homes_follow_the_env_then_the_home() {
    let home = Some(PathBuf::from("/h"));
    let none = |_: &str| None;
    assert_eq!(
        skill_homes(none, home.clone()),
        vec![
            ("claude", PathBuf::from("/h/.claude")),
            ("codex", PathBuf::from("/h/.codex"))
        ]
    );
    let env = |k: &str| (k == "CODEX_HOME").then(|| "/c".to_string());
    assert_eq!(skill_homes(env, home)[1], ("codex", PathBuf::from("/c")));
    assert_eq!(skill_homes(env, None), vec![("codex", PathBuf::from("/c"))]);
}

#[test]
fn skill_install_writes_each_present_agent_and_updates_only_its_own_file() {
    let dir = tempfile::tempdir().unwrap();
    let claude = dir.path().join(".claude");
    let codex = dir.path().join(".codex");
    fs::create_dir_all(&claude).unwrap();
    let homes = vec![("claude", claude.clone()), ("codex", codex.clone())];
    let install = |homes: &[(&str, PathBuf)]| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = install_skill(homes, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    };

    // Só o Claude existe: grava nele, pula o Codex.
    let (code, out, _) = install(&homes);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("codex:") && out.contains("skipped"), "{out}");
    let file = claude.join("skills/tyba/SKILL.md");
    assert_eq!(fs::read_to_string(&file).unwrap(), SKILL);

    // Versão antiga nossa: atualiza.
    fs::write(&file, format!("{SKILL_MARKER} velho -->\n")).unwrap();
    assert_eq!(install(&homes).0, EXIT_OK);
    assert_eq!(fs::read_to_string(&file).unwrap(), SKILL);
    // A versão em pt-BR (marcador antigo) também é nossa.
    fs::write(&file, format!("{LEGACY_SKILL_MARKER} velho -->\n")).unwrap();
    assert_eq!(install(&homes).0, EXIT_OK);
    assert_eq!(fs::read_to_string(&file).unwrap(), SKILL);

    // SKILL.md do dono: fica como está e sai com 1.
    fs::create_dir_all(codex.join("skills/tyba")).unwrap();
    let mine = codex.join("skills/tyba/SKILL.md");
    fs::write(&mine, "minha skill").unwrap();
    let (code, _, err) = install(&homes);
    assert_eq!(code, EXIT_FAILURE);
    assert!(err.contains("left it alone"), "{err}");
    assert_eq!(fs::read_to_string(&mine).unwrap(), "minha skill");

    // Nenhum agente: falha.
    let empty = dir.path().join("vazio");
    assert_eq!(install(&[("claude", empty)]).0, EXIT_FAILURE);
}

#[test]
fn zoom_help_says_the_screen_does_not_draw_it_yet() {
    // A tela ainda não desenha o zoom: a ajuda e a skill não podem prometer.
    let zoom = help::command("zoom").unwrap();
    assert!(zoom.contains("screen does not draw the zoom"), "{zoom}");
    assert!(SKILL.contains("screen does not draw the zoom"));
}

// ------------------------------ pane_moved ------------------------------

/// Um `ls` sintético: cada workspace com os ids dos panes na ordem da tela.
fn listing_of(workspaces: &[(&str, &[&str])]) -> Listing {
    let mut position = 0;
    Listing {
        workspaces: workspaces
            .iter()
            .map(|(ws, panes)| WorkspaceEntry {
                id: (*ws).into(),
                name: (*ws).into(),
                label: (*ws).into(),
                active: false,
                short_id: String::new(),
                tabs: Vec::new(),
                panes: panes
                    .iter()
                    .map(|id| {
                        position += 1;
                        PaneEntry {
                            id: (*id).into(),
                            position,
                            tab: String::new(),
                            label: (*id).into(),
                            kind: "shell".into(),
                            agent: None,
                        }
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// A ordem de cada workspace depois de aplicar os eventos sobre `before`.
fn order_after_apply(before: &Listing, after: &Listing) -> Vec<(String, Vec<String>)> {
    let mut listing = before.clone();
    for event in events::diff(before, after) {
        events::apply(&mut listing, &event);
    }
    listing
        .workspaces
        .iter()
        .filter(|w| !w.panes.is_empty())
        .map(|w| (w.id.clone(), w.panes.iter().map(|p| p.id.clone()).collect()))
        .collect()
}

fn order(listing: &Listing) -> Vec<(String, Vec<String>)> {
    listing
        .workspaces
        .iter()
        .filter(|w| !w.panes.is_empty())
        .map(|w| (w.id.clone(), w.panes.iter().map(|p| p.id.clone()).collect()))
        .collect()
}

fn moved_ids(before: &Listing, after: &Listing) -> Vec<String> {
    events::diff(before, after)
        .into_iter()
        .filter_map(|e| match e {
            events::Event::PaneMoved { pane, .. } => Some(pane),
            _ => None,
        })
        .collect()
}

#[test]
fn pane_moved_one_event_when_a_pane_jumps_to_the_front() {
    let before = listing_of(&[("w", &["a", "b", "c", "d"])]);
    let after = listing_of(&[("w", &["d", "a", "b", "c"])]);
    assert_eq!(moved_ids(&before, &after), vec!["d".to_string()]);
    assert_eq!(
        events::diff(&before, &after),
        vec![events::Event::PaneMoved {
            pane: "d".into(),
            session: "w".into(),
            workspace: "w".into(),
            after: None,
            position: 1,
        }]
    );
    assert_eq!(order_after_apply(&before, &after), order(&after));
}

#[test]
fn pane_moved_swap_rebuilds_the_order() {
    let before = listing_of(&[("w", &["a", "b", "c"])]);
    let after = listing_of(&[("w", &["c", "b", "a"])]);
    assert!(!moved_ids(&before, &after).is_empty());
    assert_eq!(order_after_apply(&before, &after), order(&after));
}

#[test]
fn pane_moved_across_workspaces_and_with_closes_and_opens() {
    let before = listing_of(&[("w1", &["a", "b", "c"]), ("w2", &["d"])]);
    let after = listing_of(&[("w1", &["c", "a"]), ("w2", &["d", "b", "e"])]);
    let moved = moved_ids(&before, &after);
    assert!(moved.contains(&"b".to_string()), "trocou de workspace");
    assert!(!moved.contains(&"d".to_string()), "d não saiu do lugar");
    assert_eq!(order_after_apply(&before, &after), order(&after));
}

#[test]
fn pane_moved_not_emitted_when_others_close() {
    // Fechar um pane muda a `position` dos de depois, mas não move ninguém.
    let before = listing_of(&[("w", &["a", "b", "c"])]);
    let after = listing_of(&[("w", &["b", "c"])]);
    assert!(moved_ids(&before, &after).is_empty());
}

#[test]
fn pane_moved_renders_and_serializes_with_its_type() {
    let event = events::Event::PaneMoved {
        pane: "0000000000000000000000000000abcd".into(),
        session: "w".into(),
        workspace: "w".into(),
        after: Some("x".into()),
        position: 3,
    };
    assert!(events::render(&event).starts_with("moved"));
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["event"], "pane_moved");
    assert_eq!(json["after"], "x");
}

#[test]
fn help_flags_on_the_app_binary_print_usage_instead_of_opening_the_app() {
    let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    for flag in ["--help", "-h", "help"] {
        assert_eq!(cli_args(argv(&[flag])), Some(argv(&[flag])), "{flag}");
    }
    assert_eq!(cli_args(argv(&["_cli", "--help"])), Some(argv(&["--help"])));
    // Sem argumento ou com algo que não é da CLI, o app sobe como antes.
    assert_eq!(cli_args(argv(&[])), None);
    assert_eq!(cli_args(argv(&["--qualquer"])), None);

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run(
        &argv(&["--help"]),
        std::path::Path::new("/nao/existe"),
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    assert!(String::from_utf8(out).unwrap().contains("tyba ls"));
}

// ================================ ajuda ================================

fn no_socket() -> &'static Path {
    Path::new("/nao/existe")
}

#[test]
fn every_command_has_its_own_help_that_exits_0() {
    for command in help::COMMANDS.iter().filter(|c| **c != "help") {
        for args in [
            vec![*command, "--help"],
            vec![*command, "-h"],
            vec!["help", *command],
        ] {
            let (code, out, err) = run_capture(&args, no_socket());
            assert_eq!(code, EXIT_OK, "{args:?}: {err}");
            assert!(out.contains(&format!("tyba {command}")), "{args:?}: {out}");
            assert!(out.contains("Usage:"), "{args:?}: {out}");
            assert!(err.is_empty(), "{args:?}: {err}");
        }
    }
}

#[test]
fn help_after_double_dash_is_part_of_the_command() {
    let parsed = parse_args(&args(&["run", "--", "grep", "--help"])).unwrap();
    assert_eq!(parsed.request.command.as_deref(), Some("grep --help"));
}

#[test]
fn every_help_line_fits_in_80_columns() {
    let mut texts = vec![help::GENERAL];
    texts.extend(help::COMMANDS.iter().filter_map(|c| help::command(c)));
    for text in texts {
        for line in text.lines() {
            assert!(
                line.chars().count() <= 80,
                "{} cols: {line}",
                line.chars().count()
            );
        }
    }
    // O geral lista todos os comandos.
    for command in help::COMMANDS.iter().filter(|c| **c != "help") {
        assert!(
            help::GENERAL.contains(&format!("\n  {command} ")),
            "{command}"
        );
    }
}

#[test]
fn bare_tyba_and_help_flags_print_the_general_help() {
    for list in [&[][..], &["help"], &["--help"], &["-h"]] {
        let (code, out, _) = run_capture(list, no_socket());
        assert_eq!(code, EXIT_OK, "{list:?}");
        assert!(out.starts_with("tyba — control the open TYBA app"), "{out}");
    }
}

#[test]
fn help_is_bold_only_when_asked() {
    let plain = help::styled(help::GENERAL, false);
    assert!(!plain.contains('\x1b'));
    let bold = help::styled(help::GENERAL, true);
    assert!(bold.contains("\x1b[1mInspect\x1b[0m"), "{bold}");
    assert!(
        bold.contains("\x1b[1mUsage:\x1b[0m tyba <command>"),
        "{bold}"
    );
    // "Run `tyba <command> --help`…" não é cabeçalho.
    assert!(bold.contains("\nRun `tyba <command> --help`"), "{bold}");
}

#[test]
fn unknown_command_is_two_lines_and_exit_2() {
    let (code, out, err) = run_capture(&["workspace", "ls"], no_socket());
    assert_eq!(code, EXIT_USAGE);
    assert!(out.is_empty(), "{out}");
    assert_eq!(
        err,
        "tyba: unknown command 'workspace'\nDid you mean 'tyba session ls'?\n"
    );

    let (_, _, err) = run_capture(&["sessions"], no_socket());
    assert_eq!(
        err,
        "tyba: unknown command 'sessions'\nDid you mean 'tyba session ls'?\n"
    );

    let (_, _, err) = run_capture(&["xyz", "ls"], no_socket());
    assert_eq!(
        err,
        "tyba: unknown command 'xyz'\nDid you mean 'tyba ls'?\n"
    );

    // Subcomando desconhecido de um grupo sugere os do grupo.
    let (code, _, err) = run_capture(&["session", "foo"], no_socket());
    assert_eq!(code, EXIT_USAGE);
    assert_eq!(
        err,
        "tyba: unknown command 'session foo'\nDid you mean 'tyba session ls'?\n"
    );
    let (code, _, err) = run_capture(&["pane"], no_socket());
    assert_eq!(code, EXIT_USAGE);
    assert_eq!(
        err,
        "tyba: missing subcommand for 'pane'\nDid you mean 'tyba pane ls'?\n"
    );

    let (code, _, err) = run_capture(&["lss"], no_socket());
    assert_eq!(code, EXIT_USAGE);
    assert_eq!(
        err,
        "tyba: unknown command 'lss'\nDid you mean 'tyba ls'?\n"
    );

    let (code, _, err) = run_capture(&["xyzzy"], no_socket());
    assert_eq!(code, EXIT_USAGE);
    assert_eq!(
        err,
        "tyba: unknown command 'xyzzy'\nRun 'tyba --help' to see all commands.\n"
    );

    let (code, _, err) = run_capture(&["help", "captur"], no_socket());
    assert_eq!(code, EXIT_USAGE);
    assert_eq!(
        err,
        "tyba: unknown command 'captur'\nDid you mean 'tyba capture'?\n"
    );
}

#[test]
fn bad_usage_points_to_the_command_help_without_dumping_it() {
    let (code, _, err) = run_capture(&["ls", "--xpto"], no_socket());
    assert_eq!(code, EXIT_USAGE);
    assert_eq!(
        err,
        "tyba: unknown option: --xpto\nRun 'tyba ls --help' for usage.\n"
    );
    let (code, _, err) = run_capture(&["skill", "x"], no_socket());
    assert_eq!(code, EXIT_USAGE);
    assert_eq!(err.lines().count(), 2, "{err}");
    assert!(
        err.ends_with("Run 'tyba skill --help' for usage.\n"),
        "{err}"
    );
}

// ======================= session → tab → pane (S0) =======================

/// Duas sessões: "api" com a aba 1 (shell | claude) e a aba 2 (um shell
/// "cargo build"); "web" com uma aba (um shell). Posições globais: 1, 2, 3
/// em api, 4 em web.
fn tabs_fixture() -> (LayoutState, Vec<Session>) {
    let (_, mut sessions) = fixture();
    let build = session(SessionKind::Shell, "cargo build");
    let mgr = LayoutManager::new(Arc::new(Store::open_in_memory().unwrap()));
    mgr.create_workspace("api", None, sessions[0].id).unwrap();
    let api = mgr.state().workspaces[0].id;
    let pane = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
    mgr.split_pane(pane, SplitKind::V, sessions[1].id).unwrap();
    mgr.create_tab(build.id, Some(api)).unwrap();
    mgr.create_workspace("web", None, sessions[2].id).unwrap();
    sessions.insert(2, build);
    (mgr.state(), sessions)
}

/// Um número a partir de `from` que não é o fim de nenhum id (sessão, aba,
/// pane): os ids são UUIDs aleatórios, e o passo do sufixo lê dígitos como
/// hexa. Fora das posições, ele tem de dar "não achado".
fn number_ending_no_id(layout: &LayoutState, sessions: &[Session], from: usize) -> String {
    let mut ids: Vec<String> = sessions.iter().map(|s| s.id.simple().to_string()).collect();
    for ws in &layout.workspaces {
        ids.push(ws.id.simple().to_string());
        ids.extend(ws.tabs.iter().map(|t| t.id.simple().to_string()));
    }
    (from..)
        .map(|n| n.to_string())
        .find(|n| !ids.iter().any(|id| id.ends_with(n.as_str())))
        .unwrap()
}

fn scoped(op: &str, target: &str, session: Option<&str>, tab: Option<&str>) -> ControlRequest {
    ControlRequest {
        v: PROTOCOL_VERSION,
        op: op.into(),
        target: Some(target.into()),
        session: session.map(Into::into),
        tab: tab.map(Into::into),
        ..Default::default()
    }
}

/// O pane que `capture` resolve, ou o código de erro.
fn captured(
    layout: &LayoutState,
    sessions: &[Session],
    request: ControlRequest,
) -> Result<String, Option<i32>> {
    let response = handle(&request, layout, sessions, fake_scrollback);
    match response.result {
        Some(result) => Ok(serde_json::from_value::<CaptureResult>(result)
            .unwrap()
            .pane),
        None => Err(response.code),
    }
}

#[test]
fn short_id_is_the_end_of_the_id_six_hex_and_grows_on_a_clash() {
    let a = "0a1b2c3d-0000-4000-8000-0000001234ab";
    let b = "0a1b2c3d-0000-4000-8000-0000ff1234ab"; // mesmo fim de 6 que `a`
    let c = "0a1b2c3d-0000-4000-8000-00000000cdef";
    assert_eq!(short_ids(&[c]), ["00cdef"]);
    assert_eq!(short_ids(&[a, b, c]), ["01234ab", "f1234ab", "00cdef"]);
    // Estável: a ordem e os vizinhos sem conflito não mudam o id curto.
    assert_eq!(short_ids(&[c, a]), ["00cdef", "1234ab"]);
    assert_eq!(short_ids(&[c, b, a]), ["00cdef", "f1234ab", "01234ab"]);
}

#[test]
fn every_short_id_in_the_listing_is_unique_and_resolves_its_session() {
    let (layout, sessions) = tabs_fixture();
    let listing = build_listing(&layout, &sessions);
    let shorts: Vec<&str> = listing
        .workspaces
        .iter()
        .map(|w| w.short_id.as_str())
        .collect();
    assert!(shorts.iter().all(|s| s.len() >= SHORT_ID_LEN), "{shorts:?}");
    assert_ne!(shorts[0], shorts[1]);
    for (i, ws) in listing.workspaces.iter().enumerate() {
        assert!(ws.id.replace('-', "").ends_with(&ws.short_id));
        let request = ControlRequest {
            session: Some(ws.short_id.clone()),
            ..Default::default()
        };
        assert_eq!(resolve_scope(&listing, &request).unwrap().session, Some(i));
    }
    let tab_shorts: Vec<&str> = listing
        .workspaces
        .iter()
        .flat_map(|w| w.tabs.iter().map(|t| t.short_id.as_str()))
        .collect();
    assert_eq!(tab_shorts.len(), 3);
    let mut unique = tab_shorts.clone();
    unique.dedup();
    assert_eq!(unique.len(), 3, "{tab_shorts:?}");
}

#[test]
fn listing_carries_tabs_and_each_pane_knows_its_tab() {
    let (layout, sessions) = tabs_fixture();
    let listing = build_listing(&layout, &sessions);
    let api = &listing.workspaces[0];
    assert_eq!(api.label, "api");
    assert_eq!(api.name, "api", "name segue como alias");
    assert_eq!(api.tabs.len(), 2);
    assert_eq!(api.tabs[0].position, 1);
    assert_eq!(api.tabs[0].label, "zsh", "sem título, o do primeiro pane");
    assert_eq!(api.tabs[1].label, "cargo build");
    assert!(api.tabs[1].active && !api.tabs[0].active);
    assert_eq!(api.tabs[0].panes.len(), 2);
    assert_eq!(api.panes[2].tab, api.tabs[1].id);
    let positions: Vec<usize> = listing
        .workspaces
        .iter()
        .flat_map(|w| w.panes.iter().map(|p| p.position))
        .collect();
    assert_eq!(positions, [1, 2, 3, 4], "posição global, como antes");
}

#[test]
fn without_session_or_tab_the_pane_is_global_as_before() {
    let (layout, sessions) = tabs_fixture();
    let pane = |t: &str| captured(&layout, &sessions, capture_request(t, None));
    assert_eq!(pane("4"), Ok(sessions[3].id.to_string()));
    assert_eq!(pane("2"), Ok(sessions[1].id.to_string()));
    assert_eq!(pane("cargo build"), Ok(sessions[2].id.to_string()));
}

#[test]
fn session_flag_scopes_the_pane_and_its_position() {
    let (layout, sessions) = tabs_fixture();
    let pane = |t: &str, s: Option<&str>, tab: Option<&str>| {
        captured(&layout, &sessions, scoped("capture", t, s, tab))
    };
    // -s por rótulo, rótulo sem caixa, posição e id curto: posição conta na sessão.
    assert_eq!(pane("1", Some("web"), None), Ok(sessions[3].id.to_string()));
    assert_eq!(pane("1", Some("WEB"), None), Ok(sessions[3].id.to_string()));
    assert_eq!(pane("3", Some("1"), None), Ok(sessions[2].id.to_string()));
    let listing = build_listing(&layout, &sessions);
    let web_short = listing.workspaces[1].short_id.clone();
    assert_eq!(
        pane("1", Some(&web_short), None),
        Ok(sessions[3].id.to_string())
    );
    let web_id = listing.workspaces[1].id.clone();
    assert_eq!(
        pane("1", Some(&web_id), None),
        Ok(sessions[3].id.to_string())
    );
    // Fora da sessão não acha: o pane "cargo build" está em api.
    assert_eq!(
        pane("cargo build", Some("web"), None),
        Err(Some(EXIT_TARGET))
    );
    let past_web = number_ending_no_id(&layout, &sessions, 2);
    assert_eq!(pane(&past_web, Some("web"), None), Err(Some(EXIT_TARGET)));
    // -t: posição dentro da aba.
    assert_eq!(
        pane("1", Some("api"), Some("2")),
        Ok(sessions[2].id.to_string())
    );
    assert_eq!(
        pane("2", Some("api"), Some("1")),
        Ok(sessions[1].id.to_string())
    );
    // -t por rótulo, sem -s: único entre todas as abas.
    assert_eq!(
        pane("1", None, Some("cargo build")),
        Ok(sessions[2].id.to_string())
    );
}

#[test]
fn scope_errors_follow_the_contract() {
    let (layout, mut sessions) = tabs_fixture();
    let code = |layout: &LayoutState, sessions: &[Session], s: Option<&str>, t: Option<&str>| {
        captured(layout, sessions, scoped("capture", "1", s, t))
            .err()
            .flatten()
    };
    assert_eq!(
        code(&layout, &sessions, Some("nenhuma"), None),
        Some(EXIT_TARGET)
    );
    let past = number_ending_no_id(&layout, &sessions, 3);
    assert_eq!(
        code(&layout, &sessions, Some(&past), None),
        Some(EXIT_TARGET)
    );
    assert_eq!(code(&layout, &sessions, Some(""), None), Some(EXIT_USAGE));
    assert_eq!(
        code(&layout, &sessions, Some("api"), Some(&past)),
        Some(EXIT_TARGET)
    );
    // A posição de aba sem -s empata entre as sessões: ambíguo, com a dica.
    let response = handle(
        &scoped("capture", "1", None, Some("1")),
        &layout,
        &sessions,
        fake_scrollback,
    );
    assert_eq!(response.code, Some(EXIT_TARGET));
    let message = response.error.unwrap();
    assert!(
        message.contains("ambiguous") && message.contains("add -s"),
        "{message}"
    );
    // Duas sessões com o mesmo rótulo: ambíguo, e a mensagem lista as duas.
    let mut layout2 = layout.clone();
    layout2.workspaces[1].name = "api".into();
    let response = handle(
        &scoped("capture", "1", Some("api"), None),
        &layout2,
        &sessions,
        fake_scrollback,
    );
    assert_eq!(response.code, Some(EXIT_TARGET));
    let message = response.error.unwrap();
    for ws in &layout2.workspaces {
        assert!(message.contains(&ws.id.to_string()), "{message}");
    }
    // O pane ambíguo dentro do escopo também sai com 3.
    sessions[1].title = "zsh".into();
    let response = handle(
        &scoped("capture", "zsh", Some("api"), Some("1")),
        &layout,
        &sessions,
        fake_scrollback,
    );
    assert_eq!(response.code, Some(EXIT_TARGET));
}

#[test]
fn session_and_tab_flags_are_parsed_where_a_pane_is_taken() {
    let parsed = parse_args(&args(&["capture", "-s", "api", "-t", "2", "1"])).unwrap();
    assert_eq!(parsed.request.session.as_deref(), Some("api"));
    assert_eq!(parsed.request.tab.as_deref(), Some("2"));
    assert_eq!(parsed.request.target.as_deref(), Some("1"));
    let parsed = parse_args(&args(&["send", "--session=web", "1", "oi"])).unwrap();
    assert_eq!(parsed.request.session.as_deref(), Some("web"));
    assert_eq!(parsed.request.text.as_deref(), Some("oi"));
    let parsed = parse_args(&args(&["swap", "-t", "1", "1", "2"])).unwrap();
    assert_eq!(parsed.request.tab.as_deref(), Some("1"));
    let parsed = parse_args(&args(&["run", "-s", "api", "--", "ls"])).unwrap();
    assert_eq!(parsed.request.session.as_deref(), Some("api"));
    for op in [
        "capture", "wait", "send", "focus", "zoom", "swap", "move", "close", "resize",
    ] {
        let mut list = vec![op, "-s", "1", "-t", "1", "1"];
        match op {
            "send" => list.push("oi"),
            "swap" => list.push("2"),
            "move" => list.extend(["left", "2"]),
            "resize" => list.push("30"),
            _ => {}
        }
        let parsed = parse_args(&args(&list)).unwrap_or_else(|e| panic!("{op}: {e}"));
        assert_eq!(parsed.request.session.as_deref(), Some("1"), "{op}");
        assert_eq!(parsed.request.tab.as_deref(), Some("1"), "{op}");
    }
    // Onde não há pane, -s/-t são opção desconhecida.
    for list in [
        &["ls", "-s", "1"][..],
        &["events", "-t", "1"],
        &["whoami", "-s", "1"],
    ] {
        assert!(parse_args(&args(list)).is_err(), "{list:?}");
    }
    assert!(parse_args(&args(&["session", "ls", "-s", "1"])).is_err());
    assert!(parse_args(&args(&["tab", "ls", "-t", "1"])).is_err());
    assert!(
        parse_args(&args(&["capture", "-s"])).is_err(),
        "-s sem valor"
    );
    assert!(parse_args(&args(&["focus", "-s", "1", "--left"])).is_err());
    assert!(parse_args(&args(&["run", "--split", "-s", "1", "--", "ls"])).is_err());
}

fn serve_tabs_fixture(dir: &Path) -> (ControlServer, PathBuf, Vec<Session>, Listing) {
    let socket = dir.join("ctl").join("control.sock");
    let (layout, sessions) = tabs_fixture();
    let listing = build_listing(&layout, &sessions);
    let kept = sessions.clone();
    let handler: ControlHandler =
        Arc::new(move |req, _| handle(&req, &layout, &sessions, fake_scrollback));
    (
        ControlServer::bind(&socket, handler).unwrap(),
        socket,
        kept,
        listing,
    )
}

#[test]
fn session_ls_prints_label_and_short_id_like_rex() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket, _, listing) = serve_tabs_fixture(dir.path());
    let (code, out, err) = run_capture(&["session", "ls"], &socket);
    assert_eq!(code, EXIT_OK, "{err}");
    let (api, web) = (&listing.workspaces[0], &listing.workspaces[1]);
    let mark = |active: bool| if active { "* " } else { "  " };
    let expected = format!(
        "  LABEL  ID{pad}  TABS  PANES\n{}api    {}  2     3\n{}web    {}  1     1\n",
        mark(api.active),
        api.short_id,
        mark(web.active),
        web.short_id,
        pad = " ".repeat(api.short_id.len().max(web.short_id.len()) - 2),
    );
    assert_eq!(out, expected);
    assert!(web.active, "a última sessão criada é a ativa");

    let (code, out, _) = run_capture(&["session", "ls", "--json"], &socket);
    assert_eq!(code, EXIT_OK);
    let value: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let first = &value["sessions"][0];
    assert_eq!(first["id"], api.id.as_str());
    assert_eq!(first["short_id"], api.short_id.as_str());
    assert_eq!(first["label"], "api");
    assert_eq!(first["active"], false);
    assert_eq!(first["tabs"], 2);
    assert_eq!(first["panes"], 3);
}

#[test]
fn tab_ls_and_pane_ls_number_inside_the_scope() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket, sessions, _) = serve_tabs_fixture(dir.path());

    let (code, out, err) = run_capture(&["tab", "ls", "-s", "api"], &socket);
    assert_eq!(code, EXIT_OK, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("  SESSION  #  LABEL"), "{out}");
    assert!(lines[1].starts_with("  api      1  zsh"), "{out}");
    assert!(lines[2].starts_with("* api      2  cargo build"), "{out}");
    assert_eq!(lines.len(), 3, "só as abas de api: {out}");

    let (code, out, _) = run_capture(&["pane", "ls", "-s", "api", "-t", "2", "--json"], &socket);
    assert_eq!(code, EXIT_OK);
    let value: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let panes = value["panes"].as_array().unwrap();
    assert_eq!(panes.len(), 1);
    assert_eq!(panes[0]["id"], sessions[2].id.to_string().as_str());
    assert_eq!(panes[0]["position"], 1, "posição dentro da aba");
    assert_eq!(panes[0]["tab_position"], 2);
    assert_eq!(panes[0]["session_label"], "api");

    let (code, out, _) = run_capture(&["pane", "ls"], &socket);
    assert_eq!(code, EXIT_OK);
    assert!(out.starts_with("#  SESSION  TAB  ID"), "{out}");
    assert_eq!(out.lines().count(), 5, "{out}");

    // Sessão que não existe: 3, sem conectar de novo.
    let (code, _, err) = run_capture(&["tab", "ls", "-s", "nenhuma"], &socket);
    assert_eq!(code, EXIT_TARGET);
    assert!(err.contains("no session named 'nenhuma'"), "{err}");
}

#[test]
fn capture_with_session_and_position_over_the_socket() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket, _, _) = serve_tabs_fixture(dir.path());
    let (code, out, err) = run_capture(&["capture", "-s", "web", "1", "--json"], &socket);
    assert_eq!(code, EXIT_OK, "{err}");
    let value: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert!(value["pane"].is_string());
    let (code, _, err) = run_capture(&["capture", "-s", "web", "cargo build"], &socket);
    assert_eq!(code, EXIT_TARGET);
    assert!(err.contains("tyba pane ls -s web"), "{err}");
}

#[test]
fn ls_json_has_sessions_and_the_old_workspaces_alias() {
    let (layout, sessions) = tabs_fixture();
    let value = serde_json::to_value(build_listing(&layout, &sessions)).unwrap();
    assert_eq!(value["sessions"], value["workspaces"]);
    assert_eq!(value["sessions"][0]["label"], value["sessions"][0]["name"]);
    // Um `ls` antigo, só com `workspaces`, ainda lê.
    let old = serde_json::json!({"workspaces": [{"id": "w", "name": "api", "active": true,
        "panes": []}]});
    let listing: Listing = serde_json::from_value(old).unwrap();
    assert_eq!(listing.workspaces[0].name, "api");
    assert_eq!(listing.workspaces[0].label_or_name(), "api");
}

#[test]
fn whoami_names_the_session_and_the_tab() {
    let (layout, sessions) = tabs_fixture();
    let pane = sessions[2].id.to_string();
    let response = handle(&whoami_request(&pane), &layout, &sessions, fake_scrollback);
    let w: WhoamiResult = serde_json::from_value(response.result.unwrap()).unwrap();
    assert_eq!(w.session_label.as_deref(), Some("api"));
    assert_eq!(w.workspace.as_deref(), Some("api"), "alias antigo");
    assert_eq!(w.tab_position, Some(2));
    assert_eq!(w.tab_label.as_deref(), Some("cargo build"));
    let text = render_whoami(&w);
    assert!(text.contains("session    api ("), "{text}");
    assert!(text.contains("tab        2 cargo build"), "{text}");
}

#[test]
fn events_carry_session_next_to_the_old_workspace() {
    let before = listing_of(&[("w", &["a"])]);
    let after = listing_of(&[("w", &["a", "b"])]);
    let events = events::diff(&before, &after);
    let json = serde_json::to_value(&events[0]).unwrap();
    assert_eq!(json["session"], "w");
    assert_eq!(json["workspace"], "w");
}

/// Gate da S4: caractere de controle num rótulo (nome de pasta, registro
/// do daemon) nunca chega cru ao terminal de quem lê a tabela.
#[test]
fn table_never_prints_control_characters() {
    let evil = "api\u{1b}]52;c;ZXZpbA==\u{7}";
    let text = super::table(&["LABEL"], &[(false, vec![evil.to_string()])], false);
    assert!(
        !text.chars().any(|c| c.is_control() && c != '\n'),
        "{text:?}"
    );
    assert!(text.contains("api?]52;c;ZXZpbA==?"), "{text:?}");
}

/// Emoji composto (ZWJ, seletor de variação) sai inteiro na tabela local;
/// bidi continua virando `?`.
#[test]
fn table_keeps_composed_emoji_and_marks_bidi() {
    let rows = [
        (false, vec!["⚙\u{FE0F} infra".to_string()]),
        (false, vec!["👩\u{200D}💻 api".to_string()]),
        (false, vec!["ok\u{202E}txt.exe".to_string()]),
    ];
    let text = super::table(&["LABEL"], &rows, false);
    assert!(text.contains("⚙\u{FE0F} infra"), "{text:?}");
    assert!(text.contains("👩\u{200D}💻 api"), "{text:?}");
    assert!(text.contains("ok?txt.exe"), "{text:?}");
}

// ======================= -S e `tyba hosts` (S6) ===============================

/// Um app falso que guarda cada pedido e responde com a lista da fixture
/// (ou, no `hosts`, com dois aparelhos inventados).
fn serve_recording(dir: &Path) -> (ControlServer, PathBuf, Arc<Mutex<Vec<ControlRequest>>>) {
    let socket = dir.join("ctl").join("control.sock");
    let seen: Arc<Mutex<Vec<ControlRequest>>> = Arc::default();
    let log = seen.clone();
    let (layout, sessions) = fixture();
    let handler: ControlHandler = Arc::new(move |req, _| {
        log.lock().unwrap().push(req.clone());
        if req.op == "hosts" {
            let hosts = vec![
                HostEntry {
                    id: "tailnet:aaaa".into(),
                    name: Some("tyba-a1b2c3".into()),
                    needs_repair: false,
                    connected_here: 2,
                    last_used_at: Some(1),
                },
                HostEntry {
                    id: "tailnet:bbbb".into(),
                    name: Some("evil\u{1b}]52;c;AAAA\u{7}".into()),
                    needs_repair: true,
                    connected_here: 0,
                    last_used_at: None,
                },
            ];
            return ControlResponse::ok(serde_json::to_value(hosts).unwrap());
        }
        let listing = build_listing(&layout, &sessions);
        // O app da S6 confirma o aparelho que atendeu o `-S`.
        if req.server.is_some() {
            let host = HostRef {
                id: "tailnet:aaaa".into(),
                name: Some("tyba-a1b2c3".into()),
            };
            let pane = "pane-of-the-other-device".to_string();
            let value = match req.op.as_str() {
                "capture" => serde_json::to_value(CaptureResult {
                    pane,
                    lines: vec!["hello from there".into()],
                    host: Some(host),
                }),
                "wait" => serde_json::to_value(WaitResult {
                    pane,
                    exit_code: Some(3),
                    waited: true,
                    host: Some(host),
                }),
                _ => serde_json::to_value(HostListing { host, listing }),
            };
            return ControlResponse::ok(value.unwrap());
        }
        ControlResponse::ok(serde_json::to_value(listing).unwrap())
    });
    (ControlServer::bind(&socket, handler).unwrap(), socket, seen)
}

/// Gate de correção da S6a: um app anterior à S6 ignora o `server` e
/// responde o `ls` daqui. A CLI nunca o imprime como se fosse do aparelho:
/// erro claro, saída ≠ 0, nada no stdout.
#[test]
fn an_app_that_ignores_the_server_never_passes_its_list_as_the_device() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl").join("control.sock");
    let (layout, sessions) = fixture();
    // O app anterior olha um pane DAQUI no `capture`/`wait` (S6b).
    let handler: ControlHandler = Arc::new(move |req, _| {
        let pane = "pane-of-this-machine".to_string();
        let value = match req.op.as_str() {
            "capture" => serde_json::to_value(CaptureResult {
                pane,
                lines: vec!["local secret screen".into()],
                host: None,
            }),
            "wait" => serde_json::to_value(WaitResult {
                pane,
                exit_code: Some(0),
                waited: false,
                host: None,
            }),
            _ => serde_json::to_value(build_listing(&layout, &sessions)),
        };
        ControlResponse::ok(value.unwrap())
    });
    let _server = ControlServer::bind(&socket, handler).unwrap();
    for list in [
        &["session", "ls", "-S", "tyba-a1b2c3"][..],
        &["pane", "ls", "-S", "tyba-a1b2c3", "--json"],
        &["capture", "1", "-S", "tyba-a1b2c3"],
        &["capture", "1", "-S", "tyba-a1b2c3", "--json"],
        &["wait", "1", "-S", "tyba-a1b2c3"],
    ] {
        let (code, out, err) = run_capture(list, &socket);
        assert_eq!(code, EXIT_FAILURE, "{list:?}");
        assert!(out.is_empty(), "{out}");
        assert!(err.contains("older than this CLI"), "{err}");
    }
    // Sem `-S`, o mesmo app segue respondendo.
    assert_eq!(run_capture(&["session", "ls"], &socket).0, EXIT_OK);
}

/// `-S` só vale nos comandos de leitura (`session|tab|pane ls`, `capture`,
/// `wait`, `events`) e vai no pedido; nos outros comandos (os que escrevem
/// ou mexem na tela) é erro de uso antes de conectar.
#[test]
fn the_server_flag_is_only_for_the_read_commands() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket, seen) = serve_recording(dir.path());

    let (code, out, err) = run_capture(&["session", "ls", "-S", " tyba-a1b2c3", "--json"], &socket);
    assert_eq!(code, EXIT_OK, "{err}");
    let json: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(json["source"], "host");
    // A identidade que o app resolveu, não o texto digitado.
    assert_eq!(
        json["host"],
        serde_json::json!({ "id": "tailnet:aaaa", "name": "tyba-a1b2c3" })
    );
    let (code, _, err) = run_capture(
        &["pane", "ls", "--server=tailnet:aaaa", "-s", "api"],
        &socket,
    );
    assert_eq!(code, EXIT_OK, "{err}");
    let seen_now = seen.lock().unwrap().clone();
    assert_eq!(seen_now.len(), 2);
    assert_eq!(seen_now[0].op, "ls");
    assert_eq!(seen_now[0].server.as_deref(), Some(" tyba-a1b2c3"));
    assert_eq!(seen_now[1].server.as_deref(), Some("tailnet:aaaa"));
    assert_eq!(seen_now[1].session.as_deref(), Some("api"));

    for bad in [
        &["ls", "-S", "x"][..],
        &["run", "-S", "x", "--", "echo"],
        &["run", "--server=x", "--wait", "--", "echo"],
        &["send", "1", "--server=x", "hi"],
        &["send", "1", "-S", "x", "--", "hi"],
        &["focus", "1", "-S", "x"],
        &["close", "1", "-S", "x"],
        &["resize", "1", "50", "-S", "x"],
        &["zoom", "1", "-S", "x"],
        &["whoami", "-S", "x"],
        &["hosts", "-S", "x"],
        &["session", "ls", "-S"],
        &["capture", "1", "-S"],
        &["wait", "1", "--server"],
    ] {
        let (code, _, err) = run_capture(bad, &socket);
        assert_eq!(code, EXIT_USAGE, "{bad:?}: {err}");
    }
    assert_eq!(seen.lock().unwrap().len(), 2, "nenhum pedido a mais saiu");

    // `capture` e `wait` (S6b): o `-S` e o resto do alvo vão no pedido.
    let (code, out, err) = run_capture(
        &[
            "capture",
            "build",
            "-S",
            "tyba-a1b2c3",
            "-s",
            "api",
            "--lines",
            "5",
        ],
        &socket,
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(out, "hello from there\n");
    let (code, out, _) = run_capture(
        &["capture", "1", "--server=tailnet:aaaa", "--json"],
        &socket,
    );
    assert_eq!(code, EXIT_OK);
    let json: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(json["host"]["id"], "tailnet:aaaa");
    // O `wait -S` sai com o código do comando de lá, como o local.
    let (code, _, err) = run_capture(&["wait", "2", "-S", "tyba-a1b2c3", "--for", "5s"], &socket);
    assert_eq!(code, 3, "{err}");
    let seen_now = seen.lock().unwrap().clone();
    assert_eq!(seen_now.len(), 5);
    assert_eq!(
        (seen_now[2].op.as_str(), seen_now[2].target.as_deref()),
        ("capture", Some("build"))
    );
    assert_eq!(seen_now[2].server.as_deref(), Some("tyba-a1b2c3"));
    assert_eq!(seen_now[2].session.as_deref(), Some("api"));
    assert_eq!(seen_now[2].lines, Some(5));
    assert_eq!(seen_now[3].server.as_deref(), Some("tailnet:aaaa"));
    assert_eq!(seen_now[4].op, "wait");
    assert_eq!(seen_now[4].timeout_ms, Some(5000));
    assert_eq!(seen_now[4].server.as_deref(), Some("tyba-a1b2c3"));
}

/// Um `events` cujos quadros vêm de `remote` (o `events -S`), com o hub
/// vazio.
fn serve_remote_events(
    dir: &Path,
    remote: Option<super::server::RemoteEvents>,
) -> (ControlServer, PathBuf, Arc<events::Hub>) {
    let socket = dir.join("ctl").join("control.sock");
    let handler: ControlHandler =
        Arc::new(|_, _| ControlResponse::error(EXIT_FAILURE, "só events"));
    let hub = Arc::new(events::Hub::default());
    let (layout, sessions) = fixture();
    let feed = super::server::EventsFeed {
        hub: hub.clone(),
        state: Arc::new(move || (0, layout.clone(), sessions.clone())),
        remote,
    };
    (
        ControlServer::bind_with_events(&socket, handler, Some(feed)).unwrap(),
        socket,
        hub,
    )
}

fn host_ref() -> HostRef {
    HostRef {
        id: "tailnet:aaaa".into(),
        name: Some("tyba-a1b2c3".into()),
    }
}

fn snapshot_frame(host: Option<HostRef>) -> events::Pending {
    events::Pending {
        kind: "snapshot",
        revision: 0,
        payload: serde_json::to_string(&events::Snapshot {
            through_seq: 0,
            listing: Listing::default(),
            host,
        })
        .unwrap(),
    }
}

/// `tyba events -S` (S6b): os quadros do aparelho, numerados como os
/// locais; o aparelho que some fecha com erro (sai 1); e o socket nunca
/// troca o `-S` pelo hub daqui.
#[test]
fn events_with_a_server_streams_the_device_and_never_the_local_hub() {
    let dir = tempfile::tempdir().unwrap();
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = asked.clone();
    let remote: super::server::RemoteEvents = Arc::new(move |server, emit, _alive| {
        log.lock().unwrap().push(server.to_string());
        let opened = events::Event::PaneOpened {
            pane: "11111111-2222-3333-4444-555555555555".into(),
            session: "s".into(),
            workspace: "s".into(),
            label: String::new(),
            kind: "unknown".into(),
            agent: None,
        };
        let frames = [
            snapshot_frame(Some(host_ref())),
            events::Pending {
                kind: "pane_opened",
                revision: 1,
                payload: serde_json::to_string(&opened).unwrap(),
            },
            events::Pending {
                kind: "closed",
                revision: 1,
                payload: format!(r#"{{"reason":"{}"}}"#, events::REMOTE_LOST),
            },
        ];
        for f in frames {
            if !emit(f) {
                break;
            }
        }
        Ok(())
    });
    let (_server, socket, hub) = serve_remote_events(dir.path(), Some(remote));
    let (code, out, err) = run_capture(&["events", "-S", "tyba-a1b2c3", "--json"], &socket);
    assert_eq!(code, EXIT_FAILURE, "{err}");
    let line: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(line["event"], "pane_opened");
    assert_eq!(line["seq"], 1);
    assert!(err.contains("lost the connection to tyba-a1b2c3"), "{err}");
    assert_eq!(asked.lock().unwrap().as_slice(), ["tyba-a1b2c3"]);
    assert_eq!(hub.subscriber_count(), 0, "o hub daqui nunca assinou");

    // Sem `remote` no app: recusa, e o hub daqui também não assina.
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket, hub) = serve_remote_events(dir.path(), None);
    let (code, out, err) = run_capture(&["events", "-S", "tyba-a1b2c3"], &socket);
    assert_eq!(code, EXIT_FAILURE);
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("other devices"), "{err}");
    assert_eq!(hub.subscriber_count(), 0);
}

/// Um app que manda o `snapshot` sem o `host` (anterior à S6b, que ignora
/// o `server` e manda os eventos daqui): a CLI recusa e não imprime nada.
#[test]
fn events_from_an_app_that_ignores_the_server_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let remote: super::server::RemoteEvents = Arc::new(|_, emit, _| {
        emit(snapshot_frame(None));
        emit(events::Pending {
            kind: "pane_closed",
            revision: 1,
            payload: r#"{"event":"pane_closed","pane":"x"}"#.into(),
        });
        Ok(())
    });
    let (_server, socket, _) = serve_remote_events(dir.path(), Some(remote));
    let (code, out, err) = run_capture(&["events", "-S", "tyba-a1b2c3"], &socket);
    assert_eq!(code, EXIT_FAILURE);
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("older than this CLI"), "{err}");
}

/// `tyba hosts`: a tabela e o JSON; o nome vem de fora e não chega cru ao
/// terminal.
#[test]
fn hosts_lists_the_paired_devices() {
    let dir = tempfile::tempdir().unwrap();
    let (_server, socket, seen) = serve_recording(dir.path());
    let (code, out, err) = run_capture(&["hosts"], &socket);
    assert_eq!(code, EXIT_OK, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("NAME"), "{out}");
    assert!(lines[1].contains("tyba-a1b2c3") && lines[1].contains("connected here (2)"));
    assert!(lines[2].contains("pair again"), "{out}");
    assert!(!out.contains('\u{1b}') && !out.contains('\u{7}'), "{out:?}");
    assert_eq!(seen.lock().unwrap()[0].op, "hosts");
    assert_eq!(seen.lock().unwrap()[0].server, None);

    let (code, out, _) = run_capture(&["hosts", "--json"], &socket);
    assert_eq!(code, EXIT_OK);
    let hosts: Vec<HostEntry> = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(hosts.len(), 2);
    assert_eq!(run_capture(&["hosts", "extra"], &socket).0, EXIT_USAGE);
}

// ====================== `tyba split`, `new-tab`, `rename` ======================

#[test]
fn split_args_take_an_optional_pane_a_side_and_an_optional_command() {
    let bare = parse_args(&args(&["split"])).unwrap();
    assert_eq!(bare.request.op, "split");
    // Sem `<pane>`, o `run` preenche com o `TYBA_PANE`.
    assert_eq!(bare.request.target, None);
    assert_eq!(bare.request.direction, None);
    assert_eq!(bare.request.command, None);
    assert!(!bare.split);

    let full = parse_args(&args(&[
        "split",
        "-s",
        "api",
        "2",
        "--down",
        "--idempotency-key",
        "k",
        "--json",
        "--",
        "bun",
        "dev",
    ]))
    .unwrap();
    assert_eq!(full.request.target.as_deref(), Some("2"));
    assert_eq!(full.request.session.as_deref(), Some("api"));
    assert_eq!(full.request.direction.as_deref(), Some("down"));
    assert_eq!(full.request.command.as_deref(), Some("bun dev"));
    assert_eq!(full.request.idempotency_key.as_deref(), Some("k"));
    assert!(full.json);
    // Depois do `--`, `--down` é do comando.
    let after = parse_args(&args(&["split", "--", "ls", "--down"])).unwrap();
    assert_eq!(after.request.direction, None);
    assert_eq!(after.request.command.as_deref(), Some("ls --down"));

    for bad in [
        &["split", "1", "2"][..],
        &["split", "--right", "--down"],
        &["split", "--left"],
        &["split", "--up"],
        &["split", "--"],
        &["split", "--", " "],
        &["split", "--wait"],
        &["split", "--split"],
        &["split", "--lines", "3"],
        // `-s/-t` só dizem onde achar o pane: sem ele, não há o que dividir.
        &["split", "-s", "api"],
        &["split", "-t", "1"],
    ] {
        assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn new_tab_args_take_a_session_and_an_optional_command() {
    let bare = parse_args(&args(&["new-tab"])).unwrap();
    assert_eq!(bare.request.op, "new-tab");
    assert_eq!((bare.request.session, bare.request.command), (None, None));
    let full = parse_args(&args(&["new-tab", "-s", "web", "--", "bun", "dev"])).unwrap();
    assert_eq!(full.request.session.as_deref(), Some("web"));
    assert_eq!(full.request.command.as_deref(), Some("bun dev"));
    for bad in [
        &["new-tab", "1"][..],
        &["new-tab", "-t", "1"],
        &["new-tab", "--down"],
        &["new-tab", "--"],
        &["new-tab", "--wait", "--", "ls"],
    ] {
        assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn rename_args_name_a_pane_a_tab_or_a_session() {
    let pane = parse_args(&args(&["rename", "2", "build"])).unwrap();
    assert_eq!(pane.request.op, "rename");
    assert_eq!(pane.request.target.as_deref(), Some("2"));
    assert_eq!(pane.request.text.as_deref(), Some("build"));
    let tab = parse_args(&args(&["rename", "-s", "api", "-t", "1", "api server"])).unwrap();
    assert_eq!(tab.request.target, None);
    assert_eq!(tab.request.tab.as_deref(), Some("1"));
    assert_eq!(tab.request.text.as_deref(), Some("api server"));
    let ws = parse_args(&args(&["rename", "-s", "web", "frontend", "--json"])).unwrap();
    assert_eq!(ws.request.session.as_deref(), Some("web"));
    assert_eq!(ws.request.text.as_deref(), Some("frontend"));
    assert!(ws.json);
    for bad in [
        &["rename"][..],
        // Um só argumento sem -s/-t: falta o pane ou o nome.
        &["rename", "build"],
        &["rename", "1", "my", "build"],
        &["rename", "1", "x", "--lines", "3"],
    ] {
        assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn split_and_new_tab_commands_go_through_the_run_guard_rail() {
    let with = |op: &str, command: Option<&str>| ControlRequest {
        op: op.into(),
        command: command.map(Into::into),
        ..run_request("")
    };
    for op in ["split", "new-tab"] {
        // Sem comando: shell vazio, nada a conferir.
        assert_eq!(checked_open_command(&with(op, None)).unwrap(), None);
        assert_eq!(
            checked_open_command(&with(op, Some(" make "))).unwrap(),
            Some("make".into())
        );
        for command in [
            "gh pr merge 12",
            "git push --no-verify origin feat",
            "git -c core.hooksPath=/dev/null push",
        ] {
            let response = checked_open_command(&with(op, Some(command))).unwrap_err();
            // A mesma recusa, com o mesmo texto, que o `run` dá.
            assert_eq!(
                Some(response),
                checked_run_command(&run_request(command)).err(),
                "{op} {command}"
            );
        }
        let response = checked_open_command(&with(op, Some("ls\ngh pr merge 1"))).unwrap_err();
        assert_eq!(response.code, Some(EXIT_USAGE));
    }
    // No `run`, o comando segue obrigatório.
    assert!(checked_open_command(&with("run", None)).is_err());
}

#[test]
fn split_side_is_right_by_default_and_down_below() {
    assert_eq!(split_kind(None).unwrap(), SplitKind::V);
    assert_eq!(split_kind(Some("right")).unwrap(), SplitKind::V);
    assert_eq!(split_kind(Some("down")).unwrap(), SplitKind::H);
    assert_eq!(split_kind(Some("up")).unwrap_err().code, Some(EXIT_USAGE));
}

fn rename_request(
    target: Option<&str>,
    session: Option<&str>,
    tab: Option<&str>,
    name: &str,
) -> ControlRequest {
    ControlRequest {
        v: PROTOCOL_VERSION,
        op: "rename".into(),
        target: target.map(Into::into),
        session: session.map(Into::into),
        tab: tab.map(Into::into),
        text: Some(name.into()),
        ..Default::default()
    }
}

#[test]
fn rename_resolves_a_pane_a_tab_or_a_session_like_the_other_commands() {
    let (layout, sessions) = tabs_fixture();
    let listing = build_listing(&layout, &sessions);
    let api = &listing.workspaces[0];
    // `<pane>` com -s/-t só de escopo: o segundo pane de `api`.
    assert_eq!(
        resolve_rename(
            &layout,
            &sessions,
            &rename_request(Some("2"), Some("api"), None, "x")
        ),
        Ok(RenameTarget::Pane(api.panes[1].id.clone()))
    );
    // `-t` (com -s): a aba.
    assert_eq!(
        resolve_rename(
            &layout,
            &sessions,
            &rename_request(None, Some("api"), Some("2"), "x")
        ),
        Ok(RenameTarget::Tab(api.tabs[1].id.clone()))
    );
    // Só `-s`: a sessão.
    assert_eq!(
        resolve_rename(
            &layout,
            &sessions,
            &rename_request(None, Some("web"), None, "x")
        ),
        Ok(RenameTarget::Session(listing.workspaces[1].id.clone()))
    );
    // Nada a renomear, ou alvo que não existe: o contrato de sempre.
    let code = |request: ControlRequest| {
        resolve_rename(&layout, &sessions, &request)
            .unwrap_err()
            .code
    };
    assert_eq!(
        code(rename_request(None, None, None, "x")),
        Some(EXIT_USAGE)
    );
    assert_eq!(
        code(rename_request(Some("nada"), None, None, "x")),
        Some(EXIT_TARGET)
    );
    assert_eq!(
        code(rename_request(None, Some("nenhuma"), None, "x")),
        Some(EXIT_TARGET)
    );
}

#[test]
fn rename_name_is_one_trimmed_line_within_the_registry_cap() {
    let (layout, sessions) = tabs_fixture();
    let listing = build_listing(&layout, &sessions);
    let pane = RenameTarget::Pane("p".into());
    let name = |text: &str| {
        checked_name(
            &rename_request(Some("1"), None, None, text),
            &listing,
            &pane,
        )
    };
    assert_eq!(name("  build  ").unwrap(), "build");
    assert_eq!(name("api server").unwrap(), "api server");
    // Emoji montado com ZWJ e seletor de variação passa.
    assert!(name("dev 👩\u{200D}💻 ⚙\u{FE0F}").is_ok());
    for bad in ["", "   ", "a\nb", "a\tb", "a\u{1b}[31m"] {
        assert_eq!(name(bad).unwrap_err().code, Some(EXIT_USAGE), "{bad:?}");
    }
    let max = tyba_registry::layout::MAX_LABEL_BYTES;
    assert!(name(&"x".repeat(max)).is_ok());
    assert_eq!(
        name(&"x".repeat(max + 1)).unwrap_err().code,
        Some(EXIT_USAGE)
    );
}

#[test]
fn rename_refuses_invisible_bidi_and_stacked_marks() {
    let (layout, sessions) = tabs_fixture();
    let listing = build_listing(&layout, &sessions);
    let pane = RenameTarget::Pane("p".into());
    let name = |text: &str| {
        checked_name(
            &rename_request(Some("1"), None, None, text),
            &listing,
            &pane,
        )
    };
    for bad in [
        "build\u{202E}gnp",
        "a\u{2066}b\u{2069}",
        "zero\u{200B}width",
        "rtl\u{200F}",
        "tag\u{E0041}\u{E0042}",
        // Zalgo: além do teto do T8 num caractere só.
        &format!("a{}", "\u{0301}".repeat(tyba_redact::MAX_MARKS + 1)),
    ] {
        assert_eq!(name(bad).unwrap_err().code, Some(EXIT_USAGE), "{bad:?}");
    }
    // Escrita real com algumas marcas passa.
    assert!(name("cafe\u{0301}").is_ok());
}

#[test]
fn rename_refuses_a_name_that_would_hijack_another_target() {
    let (layout, sessions) = tabs_fixture();
    let listing = build_listing(&layout, &sessions);
    let pane = RenameTarget::Pane("p".into());
    let name = |text: &str| {
        checked_name(
            &rename_request(Some("1"), None, None, text),
            &listing,
            &pane,
        )
    };
    // Só dígitos viraria posição: `tyba close 2` cairia no renomeado.
    for digits in ["2", "007", " 3 "] {
        assert_eq!(name(digits).unwrap_err().code, Some(EXIT_USAGE), "{digits}");
    }
    let ws = &listing.workspaces[0];
    let ids = [ws.id.clone(), ws.tabs[1].id.clone(), ws.panes[1].id.clone()];
    for id in &ids {
        let simple: String = id.chars().filter(|c| *c != '-').collect();
        for shadow in [
            id.clone(),
            id.to_uppercase(),
            simple.clone(),
            simple[simple.len() - 8..].to_string(),
        ] {
            assert_eq!(
                name(&shadow).unwrap_err().code,
                Some(EXIT_USAGE),
                "{shadow}"
            );
        }
    }
    // Hexa que não é fim de id nenhum passa (`cafe`, se nenhum id termina assim).
    let free = ["cafe", "beef", "dad", "fade"]
        .into_iter()
        .find(|w| !target::shadows_id(ids.iter().map(String::as_str), w))
        .unwrap();
    assert!(name(free).is_ok());
}

#[test]
fn only_a_tab_name_can_be_cleared() {
    let (layout, sessions) = tabs_fixture();
    let listing = build_listing(&layout, &sessions);
    let request = rename_request(None, None, Some("1"), "");
    assert_eq!(
        checked_name(&request, &listing, &RenameTarget::Tab("t".into())).unwrap(),
        ""
    );
    for what in [
        RenameTarget::Pane("p".into()),
        RenameTarget::Session("s".into()),
    ] {
        assert_eq!(
            checked_name(&request, &listing, &what).unwrap_err().code,
            Some(EXIT_USAGE)
        );
    }
    // E o parse aceita o `""` e o `--` antes de um nome com `-`.
    let cleared = parse_args(&args(&["rename", "-s", "api", "-t", "2", ""])).unwrap();
    assert_eq!(cleared.request.text.as_deref(), Some(""));
    let dashed = parse_args(&args(&["rename", "2", "--", "-build-"])).unwrap();
    assert_eq!(dashed.request.target.as_deref(), Some("2"));
    assert_eq!(dashed.request.text.as_deref(), Some("-build-"));
    let tab = parse_args(&args(&["rename", "-t", "1", "--", "-x"])).unwrap();
    assert_eq!(tab.request.text.as_deref(), Some("-x"));
    assert!(parse_args(&args(&["rename", "2", "-build-"])).is_err());
}

#[test]
fn split_refuses_remote_and_container_panes() {
    assert!(split_refusal(&SessionKind::Shell).is_none());
    let agent = SessionKind::Agent {
        runner: AgentRunnerKind::ClaudeCode,
    };
    assert!(split_refusal(&agent).is_none());
    for remote in [
        SessionKind::Ssh {
            host_id: "h".into(),
        },
        SessionKind::Remote {
            host_id: "h".into(),
        },
    ] {
        assert!(split_refusal(&remote).unwrap().contains("remote pane"));
    }
    let container = SessionKind::Container {
        host_id: None,
        container_id: "c".into(),
    };
    assert!(split_refusal(&container)
        .unwrap()
        .contains("container pane"));
}

#[test]
fn a_renamed_tab_shows_its_title_in_the_listing() {
    let (_, sessions) = fixture();
    let mgr = LayoutManager::new(Arc::new(Store::open_in_memory().unwrap()));
    mgr.create_workspace("api", None, sessions[0].id).unwrap();
    let tab = mgr.state().workspaces[0].tabs[0].id;
    mgr.rename_tab(tab, "  servidor  ").unwrap();
    let listing = build_listing(&mgr.state(), &sessions);
    assert_eq!(listing.workspaces[0].tabs[0].label, "servidor");
    // Vazio limpa: a aba volta ao rótulo automático (o do pane).
    mgr.rename_tab(tab, " ").unwrap();
    assert_eq!(mgr.state().workspaces[0].tabs[0].title, None);
    let listing = build_listing(&mgr.state(), &sessions);
    assert_eq!(listing.workspaces[0].tabs[0].label, sessions[0].title);
    // Aba que não existe é erro; nome acima do teto, também.
    assert!(mgr.rename_tab(uuid::Uuid::new_v4(), "x").is_err());
    let long = "x".repeat(tyba_registry::layout::MAX_LABEL_BYTES + 1);
    assert!(mgr.rename_tab(tab, &long).is_err());
}

#[test]
fn focused_pane_is_the_active_pane_of_the_active_tab() {
    let (_, sessions) = fixture();
    let mgr = LayoutManager::new(Arc::new(Store::open_in_memory().unwrap()));
    mgr.create_workspace("api", None, sessions[0].id).unwrap();
    let first = mgr.state().workspaces[0].tabs[0].active_pane.unwrap();
    assert_eq!(mgr.focused_pane(), Some(first));
    mgr.split_pane(first, SplitKind::H, sessions[1].id).unwrap();
    let second = mgr.pane_of_session(sessions[1].id).unwrap();
    assert_eq!(mgr.focused_pane(), Some(second));
}

#[test]
fn split_and_new_tab_print_the_new_pane_and_rename_prints_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl").join("control.sock");
    let seen: Arc<Mutex<Vec<ControlRequest>>> = Arc::default();
    let log = seen.clone();
    let handler: ControlHandler = Arc::new(move |req, _| {
        log.lock().unwrap().push(req.clone());
        if req.op == "rename" {
            return ControlResponse::ok(serde_json::json!({
                "kind": "pane", "id": "p-1", "name": "build"
            }));
        }
        ControlResponse::ok(serde_json::json!({"pane": "p-new"}))
    });
    let _server = ControlServer::bind(&socket, handler).unwrap();
    assert_eq!(
        run_capture(&["split", "api", "--down"], &socket),
        (EXIT_OK, "p-new\n".into(), String::new())
    );
    assert_eq!(
        run_capture(&["new-tab", "--", "make"], &socket),
        (EXIT_OK, "p-new\n".into(), String::new())
    );
    assert_eq!(
        run_capture(&["rename", "api", "build"], &socket),
        (EXIT_OK, String::new(), String::new())
    );
    let (code, out, _) = run_capture(&["rename", "api", "build", "--json"], &socket);
    assert_eq!(code, EXIT_OK);
    assert_eq!(
        serde_json::from_str::<RenameResult>(&out).unwrap(),
        RenameResult {
            kind: "pane".into(),
            id: "p-1".into(),
            name: "build".into()
        }
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].op, "split");
    assert_eq!(seen[0].target.as_deref(), Some("api"));
    assert_eq!(seen[0].direction.as_deref(), Some("down"));
    assert_eq!(seen[1].op, "new-tab");
    assert_eq!(seen[1].command.as_deref(), Some("make"));
    assert_eq!(seen[2].text.as_deref(), Some("build"));
}

/// O caminho local é `prepare` → troca → `render`: pela troca de verdade
/// (socket) ou direto no `handle`, a CLI imprime os mesmos bytes e sai com o
/// mesmo código — o que a CLI remota vai reaproveitar.
#[test]
fn prepare_and_render_print_what_run_prints() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctl").join("control.sock");
    let (layout, sessions) = fixture();
    let (served_layout, served_sessions) = (layout.clone(), sessions.clone());
    let handler: ControlHandler =
        Arc::new(move |req, _| handle(&req, &served_layout, &served_sessions, fake_scrollback));
    let _server = ControlServer::bind(&socket, handler).unwrap();
    let ctx = PaneCtx {
        pane: std::env::var("TYBA_PANE").ok(),
        bold: false,
    };
    for line in [
        &["ls"][..],
        &["ls", "--json"],
        &["session", "ls"],
        &["tab", "ls", "--json"],
        &["pane", "ls"],
        &["capture", "1"],
        &["capture", "1", "--json"],
        &["capture", "zz-nenhum"],
        &["--help"],
        &["help", "capture"],
        &["capture", "--help"],
        &["nope"],
        &["capture"],
        &["session"],
        &["skill", "extra"],
    ] {
        let (code, out, err) = run_capture(line, &socket);
        let rendered = match prepare(&args(line), &ctx) {
            Prepared::Help(r) | Prepared::Done(r) => r,
            Prepared::Request(invocation) => {
                let response = handle(&invocation.request, &layout, &sessions, fake_scrollback);
                render(&invocation, response)
            }
            Prepared::SkillInstall => unreachable!(),
        };
        assert_eq!(rendered.code, code, "{line:?}");
        assert_eq!(String::from_utf8(rendered.stdout).unwrap(), out, "{line:?}");
        assert_eq!(String::from_utf8(rendered.stderr).unwrap(), err, "{line:?}");
    }
}

/// Item 21 (Q7): todo pedido feito de dentro de um pane leva o pane de quem
/// chamou, para o core agir na janela dele; de fora, nada.
#[test]
fn every_request_from_a_pane_carries_the_caller() {
    let inside = PaneCtx {
        pane: Some("p-1".into()),
        bold: false,
    };
    let outside = PaneCtx::default();
    let blank = PaneCtx {
        pane: Some("  ".into()),
        bold: false,
    };
    let args = |line: &[&str]| line.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    for line in [
        &["new-tab"][..],
        &["run", "--", "ls"],
        &["ls"],
        &["focus", "2"],
    ] {
        let caller = |ctx: &PaneCtx| match prepare(&args(line), ctx) {
            Prepared::Request(invocation) => invocation.request.caller,
            other => panic!("{line:?}: {other:?}"),
        };
        assert_eq!(caller(&inside).as_deref(), Some("p-1"), "{line:?}");
        assert_eq!(caller(&outside), None, "{line:?}");
        assert_eq!(caller(&blank), None, "{line:?}");
    }
    // Sem pane, o campo nem vai no JSON (o app de antes lê igual).
    let plain = serde_json::to_value(ControlRequest::default()).unwrap();
    assert!(plain.get("caller").is_none());
}
