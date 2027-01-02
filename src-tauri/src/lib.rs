pub mod accept_loop;
pub mod account_profile;
pub mod agent;
pub mod app_icon;
pub mod approvals;
pub mod blocks;
pub mod boot;
pub mod cli;
pub mod cli_install;
pub mod clipboard_paste;
pub mod completion;
pub mod config;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod daemon;
pub mod diag;
pub mod docker;
pub mod editor;
pub mod error;
pub mod files;
pub mod forge;
pub mod history;
pub mod hook_ipc;
pub mod launch_config;
pub mod layout;
pub mod lsp;
pub mod menu;
pub mod notifications;
pub mod orbit;
pub mod parked;
pub mod permissions;
pub mod profile;
pub mod pty;
pub mod quit;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod remote;
pub mod repo;
pub mod repo_config;
pub mod rich_input;
pub mod sandbox;
pub mod services;
pub mod session;
pub mod shell_path;
pub mod snippet;
pub mod splash;
pub mod ssh;
pub mod stats;
pub mod status;
pub mod tailnet;
#[cfg(all(test, unix))]
pub(crate) mod test_exec;
pub mod theme;
pub mod update;
pub mod user_config;
pub mod worktree;

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use tauri::{AppHandle, Emitter, Listener, Manager, State};

use approvals::{ApprovalRequest, Decision, SharedApprovals};
use error::AppError;
use pty::SharedPtyPool;
use session::store::Store;
use session::{
    CreateSessionOpts, Session, SessionId, SessionKind, SessionStatus, SharedSessionManager,
};

struct AppState {
    store: Arc<Store>,
    pty_pool: SharedPtyPool,
    sessions: SharedSessionManager,
    approvals: SharedApprovals,
    themes: theme::SharedThemes,
    /// `~/.tyba/config.toml`: tema, fonte e atalhos. Ver [`config`].
    config: config::SharedConfig,
    layout: layout::SharedLayout,
    docker: docker::SharedDocker,
    docker_logs: Arc<docker::logs::LogsManager>,
    repos: repo::SharedRepoWatcher,
    files: files::SharedFiles,
    remote_files: files::remote::SharedRemoteFiles,
    lsp: lsp::SharedLsp,
    managed_lsp: lsp::managed::SharedManaged,
    repo_reconcile: std::sync::mpsc::Sender<()>,
    rich_input_submit: parking_lot::Mutex<()>,
    /// O que o dono anda digitando em cada sessão: a conversa do Orbit não
    /// cola por cima (ver `orbit::talk::OwnerKeys`).
    owner_input: orbit::talk::OwnerInput,
    worktree_files: rich_input::FilesCache,
    hook_servers: Arc<agent::session::HookServerRegistry>,
    subagents: agent::subagents::SharedSubagents,
    /// O palpite de tela segurado em "trabalhando" enquanto há subagente
    /// ativo (sintoma 3 do bug dos subagentes em background).
    observed_hold: Arc<status::observed_hold::ObservedHold>,
    agent_prober: agent::process_probe::SharedAgentProber,
    disk_observer: agent::disk_observer::SharedDiskObserver,
    tunnel_states: crate::ssh::tunnel::SharedTunnelStates,
    /// O canal próprio de cada Host (regras 20, 24 e 25).
    host_queries: crate::ssh::query::SharedHostQueries,
    /// Um "Conectar" em voo por Host: clique repetido não abre outra sessão.
    connect_gate: crate::ssh::connect_gate::SharedConnectGate,
    /// O último `ssh` digitado avisado por shell: autoriza a troca no pane.
    typed_seen: crate::ssh::typed_swap::SeenBook,
    /// Fecha em `false` e abre quando a thread de boot termina. Ver [`boot`].
    boot: Arc<boot::BootGate>,
    /// Serviços e portas: TERMs pendentes e o chip de portas por sessão.
    services: services::SharedServices,
}

/// Resposta que separa "carregou e está vazio" de "ainda não carregou".
///
/// Sem isto a UI leria a lista vazia do meio do boot como estado final e
/// desenharia "nenhuma sessão" por cima de vinte sessões que estão voltando.
#[derive(serde::Serialize)]
struct Loaded<T> {
    ready: bool,
    value: T,
}

impl<T> Loaded<T> {
    /// `ready` é lido **antes** do valor, e a ordem é a decisão. Se o boot
    /// terminar entre as duas leituras, o pior caso aqui é anunciar `false` com
    /// dado que já era bom — o front reconsulta e nada se perde. Na ordem
    /// inversa o pior caso seria anunciar `true` carregando o estado de antes do
    /// boot, e aí a UI trata como final o que era transitório.
    fn read(state: &AppState, value: impl FnOnce() -> T) -> Self {
        let ready = state.boot.is_ready();
        Self {
            ready,
            value: value(),
        }
    }
}

/// Teto para quem escreve antes do boot terminar. Não é um tempo esperado: é o
/// limite acima do qual preferimos agir com estado incompleto a deixar o clique
/// do usuário pendurado.
const BOOT_WAIT: Duration = Duration::from_secs(10);

/// A recusa de quem precisa do estado carregado para agir sem estragar nada.
/// O usuário reclica; a alternativa é tratar "ainda não li" como "não existe".
const BOOT_NOT_READY: &str = "o app ainda está carregando; tente de novo em instantes";

/// Segura o comando até a thread de boot terminar, e devolve se ela terminou.
///
/// **A ordem em relação às leituras é o contrato.** Antes do `mark_ready`,
/// `state.sessions` e `state.layout` estão vazios porque nada foi carregado
/// ainda — não porque não haja nada. Quem lê antes desta espera lê "ainda não
/// li" e não tem como distinguir de "não existe"; quem decide a partir disso
/// duplica workspace, apaga worktree que tem dono, ou reescreve o layout salvo
/// por cima de uma memória vazia.
///
/// `false` significa que o teto de [`BOOT_WAIT`] estourou com o portão ainda
/// fechado. Quem escreve a partir de uma leitura de estado tem de tratar esse
/// caso à parte — ver [`BOOT_NOT_READY`].
///
/// `spawn_blocking` porque a espera é condvar bloqueante: num worker do runtime
/// ela dormiria até [`BOOT_WAIT`] segurando os outros comandos assíncronos. O
/// portão entra por valor para não haver empréstimo atravessando o `.await`.
async fn wait_for_boot(boot: Arc<boot::BootGate>) -> bool {
    tauri::async_runtime::spawn_blocking(move || boot.wait_ready(BOOT_WAIT))
        .await
        // Join que falhou é portão que não se sabe: `false` é a resposta
        // conservadora, e quem chama recusa em vez de agir no escuro.
        .unwrap_or(false)
}

/// As sessões que estão dentro de algum pane, em qualquer workspace ou tab.
fn pane_bound_sessions(layout: &layout::LayoutState) -> std::collections::HashSet<SessionId> {
    fn walk(node: &layout::PaneNode, out: &mut std::collections::HashSet<SessionId>) {
        match node {
            layout::PaneNode::Leaf { session_id, .. } => {
                out.insert(*session_id);
            }
            layout::PaneNode::Split { first, second, .. } => {
                walk(first, out);
                walk(second, out);
            }
        }
    }

    let mut out = std::collections::HashSet::new();
    for workspace in &layout.workspaces {
        for tab in &workspace.tabs {
            if let Some(root) = &tab.root {
                walk(root, &mut out);
            }
        }
    }
    out
}

/// O worktree das sessões presas a um pane, viva ou encerrada.
///
/// O worktree de um agente continua em disco depois que a sessão morre — é o
/// ponto do modelo, e é lá que o dono revisa o diff. Sem raiz observada ele não
/// ganhava `RepoSnapshot`, e o chip de branch ficava sem o que mostrar: não
/// porque o repositório sumiu, mas porque ninguém tinha olhado.
///
/// **O corte é o pane, não "toda sessão encerrada".** A tabela `sessions` cresce
/// monotonicamente no modo `Resume` (o padrão), e `restore` devolve todas: com o
/// corte por status, cada agente já encerrado viraria uma raiz nova, cada raiz um
/// watcher de FS mais `branch`/`status`/`ahead_behind` a cada evento — custo que
/// só cresce, num core que disputa CPU com os agentes. E o corte não perde nada
/// visível: o chip mostra a sessão ATIVA, e sessão ativa é sempre sessão num
/// pane.
///
/// Vale para a sessão viva também, de propósito. O caminho do `process_cwd`
/// abaixo já resolve o mesmo worktree enquanto o agente vive; registrar pelos
/// dois lados faz a raiz não sumir no instante em que ele termina, e o watcher
/// não é derrubado para ser recriado igual no reconcile seguinte.
fn session_worktree_roots(
    sessions: &[Session],
    bound: &std::collections::HashSet<SessionId>,
) -> std::collections::HashSet<std::path::PathBuf> {
    touchable_worktrees(sessions, bound)
        // `toplevel` é a checagem de existência, e é de propósito que não haja
        // um `is_dir()` antes: worktree removido — na mão ou pelo `gc_orphans` —
        // faz o `git` falhar, o caminho é descartado e nada aparece na tela. A
        // única retentativa é a cadência da própria reconciliação.
        .filter_map(repo::toplevel)
        .collect()
}

/// Os worktrees que a reconciliação pode mandar o `git` visitar.
///
/// **O `git` daqui bloqueia a thread `repo-reconcile`**: `repo::toplevel` faz
/// shell-out e espera no `output()`, e num mount NFS/SMB morto o processo fica
/// em I/O ininterrompível — sem diálogo para clicar e sem timeout para estourar.
/// A thread não volta, e o `EVENT_RECONCILED` para de sair para todos os
/// repositórios, não só para o do caminho ruim.
///
/// Por isso a pergunta é `may_hang_shared_thread`, e **não** a `reopen_policy`
/// que o `resume_startup` usa. As duas classificam caminho pelo texto e
/// compartilham a lista de prefixos, mas foram calibradas por custos opostos: lá
/// adiar à toa perde uma aba, e por isso `/mnt/c` (o disco do Windows no WSL)
/// passa; aqui adiar à toa perde o chip de branch de um repositório até o tick
/// seguinte, e tocar errado perde o de todos, para sempre. Reusar a política do
/// arranque aqui já foi exatamente esse bug.
fn touchable_worktrees<'a>(
    sessions: &'a [Session],
    bound: &'a std::collections::HashSet<SessionId>,
) -> impl Iterator<Item = &'a std::path::Path> {
    sessions
        .iter()
        .filter(|session| bound.contains(&session.id))
        .filter_map(|session| session.worktree.as_ref())
        .map(|worktree| worktree.path.as_path())
        .filter(|path| !session::cwd::may_hang_shared_thread(path))
}

/// Roda inteira na thread `repo-reconcile`, e os três blocos abaixo fazem
/// shell-out de `git`.
///
/// Só o dos worktrees de sessão filtra caminho antes de tocar. Os outros dois —
/// a raiz que o dono escolheu para o workspace e o cwd de um shell vivo —
/// continuam expostos a um mount morto, de propósito: ali o chip perdido é o do
/// repositório principal, e adiar `/mnt/c` cobraria isso de todo usuário de WSL
/// no caso saudável, que é o comum. Fechar a classe inteira é tirar o `git` de
/// dentro desta thread, não alongar a lista de prefixos.
fn watched_repo_roots(state: &AppState) -> std::collections::HashSet<std::path::PathBuf> {
    let layout = state.layout.state();
    let mut roots: std::collections::HashSet<std::path::PathBuf> = layout
        .workspaces
        .iter()
        .filter_map(|w| w.repo_root.as_deref())
        .map(|root| session::expand_home(std::path::Path::new(root)))
        .filter_map(|root| repo::toplevel(&root))
        .collect();

    let sessions = state.sessions.list();
    roots.extend(session_worktree_roots(
        &sessions,
        &pane_bound_sessions(&layout),
    ));

    for session in sessions {
        if !matches!(session.status, SessionStatus::Running) {
            continue;
        }
        let Some(cwd) = session_foreground_cwd(state, session.id) else {
            continue;
        };
        if let Some(root) = repo::toplevel(&cwd) {
            roots.insert(root);
        }
    }
    roots
}

fn reconcile_repo_watchers(app: &AppHandle) {
    let state = app.state::<AppState>();
    let roots = watched_repo_roots(&state);
    state.repos.set_roots(app, roots);
    let _ = app.emit(repo::EVENT_RECONCILED, state.repos.snapshots());
}

/// Liga o produtor do palpite de tela: sessão sem hook — shell, ssh, container —
/// ganha um observador que avalia manifesto na thread do próprio PTY e escreve
/// em `Session.observed`.
///
/// Instalado no `setup`, antes do boot: a restauração de sessões já sobe PTY, e
/// uma fábrica instalada depois deixaria essas sessões sem observador para
/// sempre. É também o único lugar onde as quatro peças coexistem — registro,
/// `SessionManager`, `AppHandle` e prober —, e por isso a fábrica mora aqui e
/// não no `PtyPool`.
fn install_screen_observers(
    app: &AppHandle,
    pty_pool: &SharedPtyPool,
    sessions: &SharedSessionManager,
    store: &Arc<session::store::Store>,
    prober: &agent::process_probe::SharedAgentProber,
    observed_hold: &Arc<status::observed_hold::ObservedHold>,
    manifests_dir: &std::path::Path,
) {
    // Uma varredura só, no boot: reler o disco a cada avaliação colocaria IO no
    // caminho quente do PTY. Trocar manifesto exige reabrir o app.
    let registry = Arc::new(status::registry::ManifestRegistry::load(manifests_dir));

    // Daqui para baixo é só adaptador: cada `Arc` traduz uma peça do Tauri para
    // a assinatura que o `ObserverDeps` pede. A montagem em si mora no
    // `status::observer`, onde teste alcança — ver `ObserverDeps`.
    let probe_prober = Arc::clone(prober);
    let observed_app = app.clone();
    let observed_sessions = Arc::clone(sessions);
    let observed_hold = Arc::clone(observed_hold);
    let observed_store = Arc::clone(store);
    let notify_app = app.clone();
    let notify_sessions = Arc::clone(sessions);
    let notify_store = Arc::clone(store);

    let deps = status::observer::ObserverDeps {
        registry,
        // Leitura do que o prober JÁ sabe. Quem varre a árvore de processos é o
        // poll de 2 s; aqui só se consulta o resultado dele, senão a identidade
        // custaria uma varredura por avaliação.
        process: Arc::new(move |id| {
            probe_prober
                .detected(id)
                .and_then(|detected| agent::runner_binary(&detected.kind))
                .map(str::to_string)
        }),
        observed: Arc::new(move |id, observed| {
            let working = matches!(
                observed.as_ref().and_then(|o| o.state),
                Some(session::ObservedState::Running)
            );
            observed_hold.screen(id, observed, |shown, held| {
                observed_sessions.set_observed(&observed_app, id, shown);
                observed_sessions.set_subagents_working(&observed_app, id, held);
            });
            // Fatia 5: o claude cru que pediu permissão voltou a trabalhar —
            // o "pedindo" do plugin sai.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if working {
                agent::session::plugin_ask_settled(
                    &observed_app,
                    &observed_sessions,
                    &observed_store,
                    id,
                );
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let _ = (working, &observed_store);
        }),
        // O palpite sai pelo mesmo `notify_native` do agente com hook — mesma
        // checagem de foco, mesma redação, mesma leitura de preferência.
        notify: Arc::new(move |id, kind, body| {
            agent::session::notify_native(
                &notify_app,
                &notify_sessions,
                &notify_store,
                kind,
                id,
                body,
            );
        }),
        scheduler: status::observed_notify::sleeping_scheduler(),
    };

    pty_pool.set_screen_observers(Arc::new(move |id, kind| {
        status::observer::observer_for(&deps, id, kind)
    }));
}

/// Entrega C — gêmeo de `install_screen_observers`: liga o scanner de auth
/// de runtime ao `PtyPool`. `Some` só pra `SessionKind::Agent` cujo runner
/// tem tabela não-vazia (`AuthWatch::new`/`patterns_for` — R10 do contrato
/// de cobertura: hoje só Claude Code, Codex e Custom ficam sem scanner).
///
/// Instalado no `setup`, junto do palpite de tela: as mesmas duas peças que
/// faltam pro `PtyPool` (`AppHandle`, `SharedSessionManager`) só coexistem
/// aqui — ver o comentário de `install_screen_observers`.
fn install_auth_watchers(
    app: &AppHandle,
    pty_pool: &SharedPtyPool,
    sessions: &SharedSessionManager,
) {
    let watch_app = app.clone();
    let watch_sessions = Arc::clone(sessions);
    pty_pool.set_auth_watchers(Arc::new(move |id, kind| {
        let SessionKind::Agent { runner } = kind else {
            return None;
        };
        agent::auth_watch::AuthWatch::new(
            watch_app.clone(),
            Arc::clone(&watch_sessions),
            id,
            runner,
        )
    }));
}

/// O modo prompt que o shell reporta vai ao banco a cada troca: é o que o
/// religar do daemon repõe quando o `633;P` já saiu do anel.
fn install_prompt_mode_recorder(app: &AppHandle, pty_pool: &SharedPtyPool) {
    let app = app.clone();
    pty_pool.set_prompt_mode_recorder(Arc::new(move |id, on| {
        app.try_state::<AppState>()
            .is_some_and(|state| state.store.set_shell_prompt_mode(id, on).unwrap_or(false))
    }));
}

/// O `ssh` digitado num shell local: a sessão de shell ganha a detecção, e o
/// login confirmado vira o aviso `ssh-typed://detected`. Só informa — nada é
/// injetado no PTY, e nada da saída do servidor é guardado.
fn install_typed_ssh(app: &AppHandle, pty_pool: &SharedPtyPool) {
    let app = app.clone();
    pty_pool.set_typed_ssh(Arc::new(move |id, kind| {
        if !matches!(kind, SessionKind::Shell) {
            return None;
        }
        let app = app.clone();
        Some(pty::TypedSshPipe {
            tracker: Default::default(),
            on_detect: Box::new(move |detected| {
                let state = app.state::<AppState>();
                let hosts = state.store.load_hosts().unwrap_or_default();
                let prefs = crate::ssh::typed_prefs::load(&state.store);
                if let Some(event) = crate::ssh::typed::DetectedEvent::build(
                    id.to_string(),
                    detected,
                    &hosts,
                    &prefs,
                ) {
                    state.typed_seen.record(
                        id,
                        crate::ssh::typed_swap::Seen {
                            destination: event.destination.clone(),
                            open: event.open,
                        },
                    );
                    let _ = app.emit(crate::ssh::typed::EVENT_DETECTED, event);
                }
            }),
        })
    }));
}

/// Um tick do poll de detecção de agente: monta a lista de shells vivos com seu
/// `leader_pid`, sonda a árvore de processos e emite só as sessões que mudaram.
/// Quando não há shell aberto, nem varre os processos — custo zero (só um par de
/// locks curtos), como manda o performance-first.
fn poll_agent_probers(app: &AppHandle) {
    let state = app.state::<AppState>();
    let shells: Vec<(SessionId, u32)> = state
        .sessions
        .shell_ids()
        .into_iter()
        .filter_map(|id| state.pty_pool.leader_pid(id).map(|pid| (id, pid)))
        .collect();
    let rows = if shells.is_empty() {
        Vec::new()
    } else {
        agent::process_probe::snapshot()
    };
    let changes = state.agent_prober.reconcile(&shells, &rows);
    // O agente hospedado num nó Terminal saiu (o shell segue): o nó deixa de
    // dizer `hostedAgent`.
    if let Some(runs) = app.try_state::<orbit::run::SharedRuns>() {
        let prober = &state.agent_prober;
        runs.hosted_agent_tick(
            &|session| {
                SessionId::parse_str(session)
                    .ok()
                    .is_some_and(|id| prober.detected(id).is_some())
            },
            approvals::now_ms(),
        );
        // O claude digitado no Terminal pede permissão, pergunta ou fecha o
        // turno na sessão do shell. Fim de turno só com o agente de pé: o
        // shell parado no prompt não espera ninguém.
        runs.terminal_attention(
            &|session| {
                let id = SessionId::parse_str(session).ok()?;
                let attention = orbit::agent::waiting_you(Some(&state.sessions.get(id)?.status))?;
                (attention.reason != orbit::agent::WaitReason::TurnEnd
                    || prober.detected(id).is_some())
                .then_some(attention)
            },
            approvals::now_ms(),
        );
    }
    let leader_by_session: std::collections::HashMap<SessionId, u32> =
        shells.iter().copied().collect();
    let changed: std::collections::HashSet<SessionId> = changes.iter().map(|(id, _)| *id).collect();
    for (session_id, detected) in &changes {
        // Um agente subiu no shell: o convite de retomar a conversa de antes
        // do restart perdeu o sentido (ou acabou de ser aceito).
        if detected.is_some() {
            state.sessions.clear_shell_resume_offer(app, *session_id);
        } else {
            // O agente saiu da árvore do shell, com ou sem `SessionEnd`
            // (`kill -9`): o aviso de conta diferente da pasta sai com ele.
            state.sessions.clear_agent_exited(app, *session_id);
        }
        // O binário mudou: a outra entrada da identidade de tela acabou de
        // mudar sem que a tela tenha mexido. Sem esta cutucada, a thread
        // emissora segue bloqueada no `recv` e o agente que subiu numa tela
        // parada nunca chega à lista — era a discordância entre a faixa âmbar
        // (que nasce aqui) e o quadro de agentes (que nasce da tela).
        state.pty_pool.nudge_screen(*session_id);
        drive_disk_observer(
            app,
            &state,
            &leader_by_session,
            *session_id,
            detected.as_ref(),
        );
    }
    // Detecção estável não re-emite: uma sessão cujo transcript ainda não existia
    // na transição da F1 (janela de startup do claude) jamais ganharia observer.
    // Re-tenta a cada poll enquanto o agente segue detectado — inclusive com
    // bind forte: o vínculo é com a conversa, e `/clear`/`/resume` trocam de
    // transcript sem trocar de processo (M2 do claude-monitor).
    for session_id in leader_by_session.keys().copied() {
        if changed.contains(&session_id) {
            continue;
        }
        if let Some(detected) = state.agent_prober.detected(session_id) {
            drive_disk_observer(app, &state, &leader_by_session, session_id, Some(&detected));
        }
    }
    // A pasta do pane com agente vem do processo, não só do `OSC 7`: o
    // `cd x && claude` numa linha só não passa pelo `precmd`. Uma leitura por
    // DETECÇÃO (o agente apareceu ou trocou de pid), nunca a cada tick, e só
    // com o agente na frente do terminal e rodando: suspenso ou em segundo
    // plano, ele desfaria o `cd` que o shell fez depois (ver `pty::pane_cwd`).
    for (session_id, detected) in &changes {
        let Some(agent) = detected else {
            continue;
        };
        let Some(leader) = leader_by_session.get(session_id) else {
            continue;
        };
        if !pty::offers_process_cwd(
            agent_group_in_front(&state, *session_id, agent.pid),
            repo::process_stopped(agent.pid),
        ) {
            continue;
        }
        if let Some(dir) = foreground_cwd(Some(agent.pid), Some(*leader)) {
            state.pty_pool.offer_process_cwd(app, *session_id, &dir);
        }
    }
    let live: std::collections::HashSet<SessionId> = leader_by_session.keys().copied().collect();
    state
        .disk_observer
        .retain_live(app, &state.subagents, &live);
    // O fim (ou o começo) de um subagente não mexe na tela: reavalia aqui o
    // palpite segurado, senão o "trabalhando" ficaria preso até a tela mudar.
    for session_id in &live {
        state.observed_hold.refresh(*session_id, |shown, held| {
            state.sessions.set_observed(app, *session_id, shown);
            state.sessions.set_subagents_working(app, *session_id, held);
        });
    }
    state.observed_hold.retain(&live);
    for (session_id, detected) in changes {
        let _ = app.emit(
            agent::process_probe::EVENT_CHANGED,
            agent_payload(session_id, detected),
        );
    }
}

/// O grupo de processos do agente é o da frente do terminal do pane? `None`
/// quando não dá para conferir (Windows, pid morto, terminal remoto).
#[cfg(unix)]
fn agent_group_in_front(state: &AppState, id: SessionId, pid: u32) -> Option<bool> {
    let group = unsafe { libc::getpgid(pid as libc::pid_t) };
    let group = u32::try_from(group).ok().filter(|g| *g > 0)?;
    Some(state.pty_pool.foreground_group(id)? == group)
}

#[cfg(not(unix))]
fn agent_group_in_front(_state: &AppState, _id: SessionId, _pid: u32) -> Option<bool> {
    None
}

/// O payload de detecção de uma sessão. Track C (tech-spec §7): derivado do
/// env do PID detectado a cada leitura — nunca armazenado (§5 da spec,
/// decisão 5). `(false, false)` quando não há agente nenhum.
fn agent_payload(
    session_id: SessionId,
    detected: Option<agent::process_probe::DetectedAgent>,
) -> agent::process_probe::AgentDetectedPayload {
    let (hosting, jailed) = detected
        .as_ref()
        .map(|d| agent::process_probe::hosting_markers(d.pid))
        .unwrap_or((false, false));
    let suggest_plugin = detected
        .as_ref()
        .is_some_and(|d| wants_plugin_chip(&d.kind, hosting) && plugin_suggested(d.pid));
    agent::process_probe::AgentDetectedPayload {
        session_id,
        detected,
        hosting,
        jailed,
        suggest_plugin,
    }
}

/// Fatia 4 do agente livre: o chip só vale para o claude CRU. O hospedado
/// pelo shim (`TYBA_HOSTED=1`) já fala com o TYBA pelos hooks da sessão, e o
/// hook do plugin sai na primeira linha nele — o plugin não mudaria nada.
fn wants_plugin_chip(kind: &crate::session::AgentRunnerKind, hosting: bool) -> bool {
    matches!(kind, crate::session::AgentRunnerKind::ClaudeCode) && !hosting
}

/// O `CLAUDE_CONFIG_DIR` do claude detectado (do env dele, não do TYBA).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn pane_claude_config_dir(pid: u32) -> Option<String> {
    agent::process_probe::env_var(pid, "CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty())
}

/// O plugin do TYBA falta no config do Claude deste claude.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn plugin_suggested(pid: u32) -> bool {
    std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .is_some_and(|home| {
            agent::claude_plugin::suggest_install(&home, pane_claude_config_dir(pid).as_deref())
        })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn plugin_suggested(_pid: u32) -> bool {
    false
}

/// Depois de instalar ou desinstalar o plugin, cada pane com agente recebe o
/// payload de novo: é o que faz o chip sumir (ou voltar) sem esperar o
/// agente mudar.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn reemit_agent_payloads(app: &AppHandle) {
    let state = app.state::<AppState>();
    for session_id in state.sessions.shell_ids() {
        if let Some(detected) = state.agent_prober.detected(session_id) {
            let _ = app.emit(
                agent::process_probe::EVENT_CHANGED,
                agent_payload(session_id, Some(detected)),
            );
        }
    }
}

/// M6-B: um evento do plugin do Claude Code. O token tem que ser o de um
/// pane e o peer tem que estar na árvore do shell desse pane; senão o core
/// recusa. O plugin só observa: o evento chega validado e nada é respondido
/// ao Claude (o guarda-corpo do `PreToolUse` é decidido no próprio cliente).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn handle_plugin_event(
    app: &AppHandle,
    peer_pid: u32,
    request: &hook_ipc::channel::ChannelRequest,
) -> hook_ipc::channel::ChannelResponse {
    use hook_ipc::channel::{ChannelResponse, RefusedReason};

    let state = app.state::<AppState>();
    let refused = ChannelResponse::Refused {
        reason: RefusedReason::NoSession,
    };
    let Some(token) = request.token.as_deref() else {
        return refused;
    };
    let shells: Vec<(SessionId, u32)> = state
        .sessions
        .shell_ids()
        .into_iter()
        .filter_map(|id| state.pty_pool.leader_pid(id).map(|pid| (id, pid)))
        .collect();
    let rows = agent::process_probe::snapshot();
    let peer_session = agent::process_probe::find_owning_session(peer_pid, &shells, &rows);
    let Some(session) = agent::claude_plugin::resolve_plugin_event(token, peer_session, |t| {
        state.sessions.session_for_pane_token(t)
    }) else {
        return refused;
    };
    // Fatia 5: o claude cru pedindo permissão marca o pane e avisa. Fora da
    // thread do canal: o hook não espera, e o aviso lê git.
    let event = request.event.as_deref().unwrap_or("");
    match agent::claude_plugin::plugin_signal(event, request.notification_type.as_deref()) {
        agent::claude_plugin::PluginSignal::Asking => {
            let app = app.clone();
            let summary = request.summary.clone().or_else(|| request.tool.clone());
            std::thread::spawn(move || {
                let state = app.state::<AppState>();
                agent::session::plugin_asking(
                    &app,
                    &state.sessions,
                    &state.store,
                    session,
                    summary,
                );
            });
        }
        agent::claude_plugin::PluginSignal::Settled => {
            agent::session::plugin_ask_settled(app, &state.sessions, &state.store, session);
        }
        agent::claude_plugin::PluginSignal::None => {}
    }
    ChannelResponse::Plugin
}

/// A decisão pura de quando o disk observer (F1→F2) entra em ação: só para
/// Claude Code CRU — sem hook —, nunca para uma sessão HOSPEDADA (shim v2,
/// `TYBA_HOSTED=1`). Hospedado já tem `HookServer` de verdade entregando
/// `SubagentStarted`/`SubagentEnded` pelo socket (`prepare_hosted_agent`);
/// sem este corte as duas fontes chamam `SubagentTracker::on_subagent_started`
/// para o MESMO subagente, e `SessionSubagents::promote()` (que não
/// deduplica por `agent_id` fora do slot "Starting" pendente) empilha uma
/// segunda entrada — o "agente iniciado duas vezes" do retest do dono.
/// Codex fica de fora independente de `hosted`: disk-driven pra ele "fica
/// para depois", regra que já valia antes deste fix.
fn wants_disk_observer(kind: &crate::session::AgentRunnerKind, hosted: bool) -> bool {
    matches!(kind, crate::session::AgentRunnerKind::ClaudeCode) && !hosted
}

/// Liga a detecção de processo da F1 ao disk observer da F2. Claude cru num shell
/// ganha captura de subagentes por disco; agente sumido congela o painel. Só
/// Claude Code por ora (Codex disk-driven fica para depois). O cwd do transcript
/// é o do próprio processo do agente, com o líder do shell como reserva.
///
/// Hospedado (shim v2) nunca entra aqui — ver [`wants_disk_observer`]: ele já
/// tem hook de verdade, e ligar o disk observer por cima duplicaria a
/// contagem de subagente iniciado.
fn drive_disk_observer(
    app: &AppHandle,
    state: &AppState,
    leader_by_session: &std::collections::HashMap<SessionId, u32>,
    session_id: SessionId,
    detected: Option<&agent::process_probe::DetectedAgent>,
) {
    let wants = detected.is_some_and(|agent| {
        let hosted = agent::process_probe::hosting_markers(agent.pid).0;
        wants_disk_observer(&agent.kind, hosted)
    });
    match detected.filter(|_| wants) {
        Some(agent) => {
            let cwd = repo::process_cwd(agent.pid).or_else(|| {
                leader_by_session
                    .get(&session_id)
                    .and_then(|pid| repo::process_cwd(*pid))
            });
            if let Some(cwd) = cwd {
                // O registro do próprio Claude (`~/.claude/sessions/<pid>.json`)
                // é o vínculo exato; sem ele, a heurística de sempre.
                // A pasta do Claude é a do perfil da sessão, se houver.
                let claude_dir = crate::ssh::home_dir().map(|home| {
                    let profile = state.sessions.get(session_id).and_then(|s| s.profile);
                    account_profile::claude_dir(profile.as_ref(), &home)
                });
                let exact = claude_dir.as_deref().and_then(|dir| {
                    agent::disk_observer::pid_file_conversation(
                        &agent::disk_observer::claude_sessions_dir(dir),
                        agent.pid,
                        agent.start_ms,
                    )
                });
                let rebound = state.disk_observer.observe(
                    app,
                    &state.subagents,
                    session_id,
                    claude_dir.as_deref(),
                    &cwd,
                    exact.as_deref(),
                    agent.start_ms,
                );
                // Com o registro, a conversa gravada é a dele, já — mesmo antes
                // do transcript existir. Senão um palpite provisório do
                // primeiro tick (registro ainda não escrito) ficaria gravado e
                // viraria convite de retomar a conversa de OUTRO pane.
                if let Some(id) = &exact {
                    state
                        .sessions
                        .set_agent_conversation_id(app, session_id, id, Some(&cwd));
                }
                // A sessão de shell também guarda a conversa que está rodando
                // nela (vai pro SQLite pelo mesmo `set_agent_conversation_id`
                // do caminho com hook): é o que deixa um restart saber qual
                // conversa retomar.
                if rebound && exact.is_none() {
                    if let Some(id) = state.disk_observer.bound_conversation(session_id) {
                        state
                            .sessions
                            .set_agent_conversation_id(app, session_id, &id, Some(&cwd));
                    }
                }
            }
        }
        None => state.disk_observer.stop(app, &state.subagents, session_id),
    }
}

/// Algo da sessão precisa do dono (pedido de aprovação, aviso de agente
/// remoto): se o pane dela está escondido atrás de um zoom, o zoom cai.
pub(crate) fn reveal_for_owner(app: &AppHandle, session: SessionId) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    if state.layout.reveal_session(session).unwrap_or(false) {
        emit_layout(app, &state);
    }
}

fn emit_layout(app: &AppHandle, state: &State<'_, AppState>) {
    let (generation, snapshot) = state.layout.versioned_state();
    // Toda mudança de layout passa aqui: seguidor de logs sem aba morre.
    state
        .docker_logs
        .retain(&layout::open_log_containers(&snapshot));
    // E o shell/logs da tela de Docker, se a tela fechou por qualquer caminho.
    release_docker_screen_sessions(state, &snapshot);
    // O `tyba events` fica sabendo junto com a tela.
    cli::events::hub().layout_changed(generation, &snapshot, || state.sessions.list());
    // O detalhe de subagente desceu para baixo dos panes: a gaveta do rodapé
    // recolhe, senão a cascata da rodada aparece duas vezes (2026-12-28).
    for drawer in state
        .subagents
        .sync_detail_below(generation, &layout::agents_panels_below_own_tab(&snapshot))
    {
        let _ = app.emit(agent::subagents::EVENT_DRAWER_CHANGED, drawer);
    }
    emit_layout_to_windows(app, &state.layout);
    emit_windows(app, &state.layout);
    let _ = state.repo_reconcile.send(());
}

/// As janelas (item 21) a cada janela, com a vista **dela**; grava o que
/// mudou e dá o foco à janela dona que uma ação de fora pediu (Q7).
fn emit_windows(app: &AppHandle, layout: &layout::LayoutManager) {
    layout.save_windows_if_changed();
    let labels = app.webview_windows().into_keys();
    for (label, view) in layout.windows_views(labels) {
        let _ = app.emit_to(
            tauri::EventTarget::webview_window(label),
            layout::EVENT_WINDOWS_CHANGED,
            view,
        );
    }
    if let Some(label) = layout.take_focus_request() {
        focus_window(app, &label);
    }
}

/// Traz a janela `label` para a frente (Q7).
fn focus_window(app: &AppHandle, label: &str) {
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// É janela de layout (lista sessões): nem o splash nem a janelinha das
/// permissões.
fn is_layout_window(label: &str) -> bool {
    label != splash::SPLASH_LABEL && label != permissions::helper::LABEL
}

/// O layout a cada janela, com a sessão ativa **dela** (S3): `emit_to` a
/// janela, e o front ouve só o da própria janela. O estado é lido agora, sob
/// o lock das janelas (nunca um retrato anterior: gate da S3a).
fn emit_layout_to_windows(app: &AppHandle, layout: &layout::LayoutManager) {
    let labels = app.webview_windows().into_keys();
    for (label, view) in layout.states_for_windows(labels) {
        let _ = app.emit_to(
            tauri::EventTarget::webview_window(label),
            layout::EVENT_CHANGED,
            view,
        );
    }
}

/// O que acontece com uma janela e mexe na sessão ativa dela (S3).
enum WindowSignal {
    Focused(String),
    Destroyed(String),
    /// O aviso do sistema da sessão clicado trouxe a janela para a frente
    /// (item 21, Q7: a janela dona ganha foco).
    Clicked(String, SessionId),
    /// O dono fechou a janela sem que fosse preciso perguntar: as sessões
    /// dela vão para a primeira janela que sobrou (item 21).
    Closing(String),
}

/// Foco e fechamento de janela vão a uma fila só, tratada em ordem por uma
/// thread (gate da S3a): dois focos seguidos nunca se cruzam, e o
/// fechamento nunca passa à frente de um foco da mesma janela. Fora da main
/// thread: com o registro no daemon, a troca de sessão ativa espera a
/// gravação.
fn follow_window(app: &AppHandle, signal: WindowSignal) {
    static QUEUE: std::sync::OnceLock<std::sync::mpsc::Sender<WindowSignal>> =
        std::sync::OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        let app = app.clone();
        std::thread::Builder::new()
            .name("tyba-window-focus".into())
            .spawn(move || {
                for signal in rx {
                    on_window_signal(&app, signal);
                }
            })
            .expect("failed to spawn window focus thread");
        tx
    });
    let _ = queue.send(signal);
}

fn on_window_signal(app: &AppHandle, signal: WindowSignal) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    match signal {
        WindowSignal::Focused(label) => match state.layout.window_focused(&label) {
            Ok(true) => emit_layout(app, &state),
            // Sem troca, a janela que ganhou foco recebe o layout dela do
            // mesmo jeito (gate da S3a).
            Ok(false) => {
                let _ = app.emit_to(
                    tauri::EventTarget::webview_window(label.as_str()),
                    layout::EVENT_CHANGED,
                    state.layout.state_for_window(&label),
                );
                let _ = app.emit_to(
                    tauri::EventTarget::webview_window(label.as_str()),
                    layout::EVENT_WINDOWS_CHANGED,
                    state.layout.windows_view(&label),
                );
            }
            Err(e) => eprintln!("[tyba] sessão ativa da janela: {e}"),
        },
        WindowSignal::Destroyed(label) => state.layout.window_closed(&label),
        WindowSignal::Closing(label) => match state.layout.close_window(&label, None) {
            Ok(()) => emit_layout(app, &state),
            Err(e) => eprintln!("[tyba] janela fechada: {e}"),
        },
        WindowSignal::Clicked(label, session) => {
            if state.layout.reveal_owner_of(&label, session) {
                emit_windows(app, &state.layout);
            }
        }
    }
}

fn dispose_shells(state: &State<'_, AppState>, ids: &[SessionId]) {
    for id in ids {
        if let Some(s) = state.sessions.get(*id) {
            // A do daemon de um host também: fechar encerra lá (decisão 5).
            if matches!(
                s.kind,
                SessionKind::Shell | SessionKind::Ssh { .. } | SessionKind::Remote { .. }
            ) {
                end_ssh_session_on_host(state, &s);
                state.sessions.dispose(&state.pty_pool, *id);
                REMOTE_MARKS.lock().closed(*id);
            }
        }
    }
}

pub(crate) fn coordinate_subagent_viewer(
    app: &AppHandle,
    session: SessionId,
    coordination: agent::subagents::Coordination,
) {
    // Quadro 4B′: a rodada começou, a gaveta Fila/Agentes da sessão abre
    // sozinha. Ela mora no canto do pane e não disputa slot de layout: abrir
    // sempre dá, e a rodada fica coordenada na primeira chegada. O detalhe
    // do subagente abre junto na lateral (decisão de 2026-12-12), sem tirar
    // o dono de onde está nem tomar o lugar de outro painel.
    let state = app.state::<AppState>();
    state.subagents.mark_coordinated(session);
    if coordination.panel_disarmed {
        return;
    }
    let view = layout::agents_view(session);
    let opened = state
        .layout
        .open_side_view_beside(session, &view)
        .unwrap_or(false);
    // Aba da sessão dividida: o detalhe fica embaixo dos panes e já traz a
    // cascata da rodada; a gaveta não abre por cima dele.
    let below = layout::agents_panels_below_own_tab(&state.layout.state()).contains(&session);
    if !below && state.subagents.auto_open_drawer(session) {
        let _ = app.emit(
            agent::subagents::EVENT_DRAWER_CHANGED,
            state.subagents.drawer_state(session),
        );
    }
    let already = session_side_view(&state, session).as_deref() == Some(view.as_str());
    if opened || already {
        state.subagents.mark_detail_auto_open(session);
    }
    if opened {
        emit_layout(app, &state);
    }
}

/// Tick do fim da rodada (quadro 4D, revisto em 2026-12-12): o relógio mora
/// no `SubagentTracker`; aqui só se emite a gaveta que recolheu e se fecha o
/// detalhe lateral da rodada, se ainda é ele que está aberto.
fn spawn_agents_panel_closer(app: AppHandle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let state = app.state::<AppState>();
        // O mesmo tick relê quem abriu cada subagente e o nome dele, até o
        // `meta.json` aparecer: no `SubagentStart` ele ainda não existe.
        state
            .subagents
            .refresh_late_parents(&app, approvals::now_ms());
        let due = state.subagents.due_round_closes(approvals::now_ms());
        for (drawer, close) in due {
            let session = drawer.session_id;
            if close.drawer {
                let _ = app.emit(agent::subagents::EVENT_DRAWER_CHANGED, drawer);
            }
            if close.detail
                && state
                    .layout
                    .close_side_view_if(&layout::agents_view(session))
                    .unwrap_or(false)
            {
                emit_layout(&app, &state);
            }
        }
        // Detalhe aberto sem nada a mostrar (tracker sem foco nem rodada):
        // fecha em vez de ficar em "Nenhum subagente em foco.".
        for session in state.layout.agents_side_view_sessions() {
            if !state.subagents.detail_has_subject(session)
                && state
                    .layout
                    .close_side_view_if(&layout::agents_view(session))
                    .unwrap_or(false)
            {
                emit_layout(&app, &state);
            }
        }
    });
}

fn gc_host(state: &State<'_, AppState>, alias: &str) {
    let Ok(install) = crate::ssh::tmux::install_id(&state.store) else {
        return;
    };
    let known: std::collections::HashSet<SessionId> =
        state.sessions.list().into_iter().map(|s| s.id).collect();
    let alias = alias.to_string();
    std::thread::spawn(move || {
        // Roda junto do pane que pede a senha ou a passphrase: sem master, o
        // `tmux ls` em `BatchMode` seria uma recusa a mais no servidor.
        if crate::ssh::command::require_session_if_password(&alias).is_err() {
            return;
        }
        let collected = crate::ssh::tmux::collect_orphans(&alias, &install, &known);
        if !collected.is_empty() {
            eprintln!(
                "{alias}: {} sessão(ões) órfã(s) recolhida(s)",
                collected.len()
            );
        }
    });
}

fn end_ssh_session_on_host(state: &State<'_, AppState>, session: &session::Session) {
    let SessionKind::Ssh { host_id } = &session.kind else {
        return;
    };
    let Ok(hosts) = state.store.load_hosts() else {
        return;
    };
    let Some(alias) = hosts
        .iter()
        .find(|h| &h.id == host_id)
        .map(|h| h.alias.clone())
    else {
        return;
    };
    let Ok(install) = crate::ssh::tmux::install_id(&state.store) else {
        return;
    };
    let name = crate::ssh::tmux::session_name(&install, session.id);
    let tunnels = state
        .store
        .load_session_tunnels(session.id)
        .unwrap_or_default();
    for t in &tunnels {
        state.tunnel_states.forget(&t.id);
    }
    let _ = state.store.remove_session_tunnels(session.id);
    std::thread::spawn(move || {
        for t in &tunnels {
            let _ = crate::ssh::tunnel::close_on_master(&alias, &t.tunnel);
        }
        if crate::ssh::command::require_session_if_password(&alias).is_ok() {
            let _ = crate::ssh::tmux::kill_remote(&alias, &name);
        }
    });
}

fn dispose_all(app: &AppHandle, state: &State<'_, AppState>, ids: &[SessionId]) {
    for id in ids {
        teardown_agent_session(app, state, *id);
        if let Some(s) = state.sessions.get(*id) {
            end_ssh_session_on_host(state, &s);
        }
        state.sessions.dispose(&state.pty_pool, *id);
        REMOTE_MARKS.lock().closed(*id);
    }
}

/// Quanto o `tyba run` espera o shell novo pintar o prompt antes de desistir.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const CLI_RUN_PROMPT_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// Quanto o `tyba send` espera o agente começar o turno (o hook
/// `UserPromptSubmit` tira a sessão do `Idle`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
const CLI_SEND_CONFIRM_WAIT: Duration = Duration::from_secs(10);

/// Os `send` em curso. Um por origem (o `tyba` daqui; cada host remoto) e
/// um por pane: dois no mesmo pane passariam ambos pelo `Idle` e o segundo
/// Enter poderia cair num prompt de permissão aberto pelo turno do
/// primeiro. Por origem, e não um só no app, para um laço de `send` de um
/// host remoto não travar o `tyba send` daqui (revisão do ede81d94, B6).
/// Quem chega com a vaga tomada é recusado, sem fila (fila prenderia as
/// vagas do socket).
#[cfg(any(target_os = "linux", target_os = "macos"))]
static CLI_SEND_BUSY: std::sync::LazyLock<SendSlots> = std::sync::LazyLock::new(SendSlots::default);

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Default)]
struct SendSlots(parking_lot::Mutex<std::collections::HashSet<String>>);

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// As vagas de um `send` (a da origem e a do pane); soltas ao sair.
struct SendSlot<'a> {
    slots: &'a SendSlots,
    keys: [String; 2],
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl SendSlots {
    /// Toma as duas vagas juntas, ou nenhuma.
    fn claim(&self, origin: cli::idempotency::Origin<'_>, pane: &str) -> Option<SendSlot<'_>> {
        let origin = match origin {
            cli::idempotency::Origin::Local => "origin:local".to_string(),
            cli::idempotency::Origin::Relay { host_id } => format!("origin:relay:{host_id}"),
        };
        let keys = [origin, format!("pane:{pane}")];
        let mut busy = self.0.lock();
        if keys.iter().any(|k| busy.contains(k)) {
            return None;
        }
        busy.extend(keys.iter().cloned());
        Some(SendSlot { slots: self, keys })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for SendSlot<'_> {
    fn drop(&mut self) {
        let mut busy = self.slots.0.lock();
        for key in &self.keys {
            busy.remove(key);
        }
    }
}

/// O agente tem de estar NA FRENTE do terminal: suspenso (Ctrl-Z), em
/// segundo plano (`&`) ou atrás de outro programa, o que se escreve iria para
/// o shell — que não tem o hook — ou para o programa da frente. Sessão de
/// agente aberta pelo TYBA não tem shell atrás.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn agent_in_front(state: &AppState, id: SessionId, kind: &SessionKind) -> bool {
    match kind {
        SessionKind::Agent { .. } => true,
        SessionKind::Shell => state.agent_prober.detected(id).is_some_and(|agent| {
            let group = unsafe { libc::getpgid(agent.pid as libc::pid_t) };
            group > 0 && state.pty_pool.foreground_group(id) == Some(group as u32)
        }),
        _ => false,
    }
}

/// "Negar" no aviso do prompt nativo (`notifications::deny_macos`): `Esc` ao
/// PTY, só se a sessão ainda estiver no prompt nativo. O token do aviso já foi
/// trocado pela sessão; o estado é conferido aqui, sob a mesma trava do input
/// rico e com a mesma régua do `tyba send` ([`cli::send_refusal`]).
#[cfg(target_os = "macos")]
fn deny_from_notification(app: &AppHandle, id: SessionId) {
    let input = cli::SendInput::NotificationDeny;
    let Some(bytes) = input.fixed_bytes() else {
        return;
    };
    let state = app.state::<AppState>();
    let _submitting = state.rich_input_submit.lock();
    let Some(session) = state.sessions.get(id) else {
        return;
    };
    let refusal = cli::send_refusal(
        input,
        agent_in_front(&state, id, &session.kind),
        &session.status,
        state.pty_pool.shell_at_prompt(id),
    );
    if let Some(reason) = refusal {
        eprintln!("[tyba] Negar do aviso de {id} ignorado: {reason}");
        return;
    }
    match state.pty_pool.write(id, bytes) {
        Ok(()) => eprintln!("[tyba] Negar do aviso: Esc enviado a {id}"),
        Err(e) => eprintln!("[tyba] Negar do aviso de {id} falhou: {e}"),
    }
}

/// O rótulo do botão "Negar" do aviso, no idioma do app.
#[tauri::command]
fn set_notification_deny_label(label: String) {
    #[cfg(target_os = "macos")]
    notifications::deny_macos::set_label(&label);
    #[cfg(not(target_os = "macos"))]
    let _ = label;
}

/// As sessões como a CLI as vê: sem o pane guardado para o "Desfazer" (não
/// está na tela) e com a pasta que cada pane mostra agora (`OSC 7` ou o
/// processo do agente), não a do spawn.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cli_sessions(state: &AppState) -> Vec<Session> {
    let mut sessions = state.sessions.list();
    sessions.retain(|s| !parked::holds(s.id));
    for s in &mut sessions {
        if let Some(shown) = state.pty_pool.shown_cwd(s.id) {
            s.cwd = Some(std::path::PathBuf::from(shown.cwd));
        }
    }
    sessions
}

/// O app atrás da CLI remota ([`remote::relay::Backend`]): a lista e o
/// despacho do `tyba` local.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct AppRelay(AppHandle);

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl remote::relay::Backend for AppRelay {
    fn snapshot(&self) -> (Vec<Session>, cli::Listing) {
        let state = self.0.state::<AppState>();
        let sessions = cli_sessions(&state);
        let listing = cli::build_listing(&state.layout.state(), &sessions);
        (sessions, listing)
    }

    /// Modo completo só com a flag `[experimental] remote_cli_full` ligada
    /// e para o aparelho do tailnet que pode abrir sessão aqui agora
    /// ([`tailnet::service::relay_mode`]). Flag desligada (o padrão), SSH,
    /// tailnet desligado e todo o resto: restrito, sem consultar o tailnet.
    fn mode(&self, host_id: &str) -> cli::relay_policy::RelayMode {
        use cli::relay_policy::RelayMode;
        let flag = self
            .0
            .state::<AppState>()
            .config
            .get(config::schema::KEY_EXPERIMENTAL_REMOTE_CLI_FULL);
        if !tailnet::service::relay_full_flag(flag.as_deref()) {
            return RelayMode::Scoped;
        }
        match tailnet::commands::service(&self.0) {
            Ok(service) => service.relay_mode(true, host_id),
            Err(_) => RelayMode::Scoped,
        }
    }

    fn dispatch(
        &self,
        request: &cli::ControlRequest,
        origin: cli::idempotency::Origin<'_>,
        connected: &dyn Fn() -> bool,
    ) -> cli::ControlResponse {
        control_dispatch(&self.0, request, connected, origin)
    }
}

/// O backend da CLI remota para o sink do link (`remote::flow::connect_link`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn relay_backend(app: &AppHandle) -> Arc<dyn remote::relay::Backend> {
    Arc::new(AppRelay(app.clone()))
}

/// O despacho de um pedido da CLI: o que o `tyba` local pede
/// (`control.sock`, [`Origin::Local`]) e o que chega pela CLI remota
/// ([`Origin::Relay`], já passado pelo `relay_policy`), pelo mesmo caminho.
/// A origem separa a idempotência e decide onde `split`/`new-tab` abrem.
///
/// [`Origin::Local`]: cli::idempotency::Origin::Local
/// [`Origin::Relay`]: cli::idempotency::Origin::Relay
///
/// Janela separada (item 21, Q7): o `tyba` de dentro de um pane age na
/// janela daquele pane — o que ele abre ou foca muda a tela dela, como um
/// comando vindo do webview dela, sem trazê-la para a frente e sem tirar a
/// vez da janela que o dono está usando. De fora de um pane, a janela da vez,
/// como antes.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn control_dispatch(
    app: &AppHandle,
    request: &cli::ControlRequest,
    connected: &dyn Fn() -> bool,
    origin: cli::idempotency::Origin<'_>,
) -> cli::ControlResponse {
    let state = app.state::<AppState>();
    let Some(window) = caller_window(&state, request) else {
        return control_dispatch_here(app, request, connected, origin);
    };
    let before = state.layout.current_window();
    let response = {
        let _in_window = layout::in_window(&window);
        control_dispatch_here(app, request, connected, origin)
    };
    // A janela da vez volta a ser a que era: a do pane só mudou a tela dela.
    if let Some(before) = before.filter(|b| *b != window) {
        if state.layout.current_window().as_deref() == Some(window.as_str()) {
            match state.layout.window_focused(&before) {
                Ok(true) => emit_layout(app, &state),
                Ok(false) => {}
                Err(e) => eprintln!("[tyba] janela da vez: {e}"),
            }
        }
    }
    response
}

/// A janela do pane de quem chamou a CLI (`caller`, o `TYBA_PANE`), com a
/// janela separada ligada.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn caller_window(state: &AppState, request: &cli::ControlRequest) -> Option<String> {
    if !state.layout.separate_windows() {
        return None;
    }
    let pane = SessionId::parse_str(request.caller.as_deref()?).ok()?;
    state.layout.window_of_session(pane)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn control_dispatch_here(
    app: &AppHandle,
    request: &cli::ControlRequest,
    connected: &dyn Fn() -> bool,
    origin: cli::idempotency::Origin<'_>,
) -> cli::ControlResponse {
    use cli::idempotency::Origin;
    // Defesa em profundidade: a política já recusa, mas um pedido remoto
    // nunca encadeia outro aparelho, não lista os daqui nem renomeia.
    if matches!(origin, Origin::Relay { .. }) && cli::relay_policy::never_dispatched(request) {
        return cli::ControlResponse::error(
            cli::EXIT_FAILURE,
            format!(
                "`tyba {}` is not available from a remote session",
                request.op
            ),
        );
    }
    // S6: um aparelho pareado (`-S`) e os aparelhos
    // (`tyba hosts`), pelo tailnet. Antes de tudo: um
    // pedido com `-S` nunca age aqui (só `ls`, `capture`
    // e `wait`, e só leem o outro lado).
    if let Some(server) = request.server.as_deref() {
        return tailnet::cli::serve(app, request, server, connected);
    }
    if request.op == "hosts" {
        return tailnet::cli::hosts(app);
    }
    // Com `idempotency_key`, repetir devolve a resposta
    // anterior em vez de digitar de novo.
    // `split` e `new-tab` abrem o shell pelo mesmo caminho do
    // `run`, com o mesmo guarda-corpo para o comando.
    if matches!(request.op.as_str(), "run" | "split" | "new-tab") {
        return cli::idempotency::cache().run_for(origin, request, || match origin {
            Origin::Local => cli_run(app, request, connected),
            // O pane novo é do host de quem pediu, nunca um shell daqui.
            Origin::Relay { host_id } => cli_relay_open(app, request, host_id, connected),
        });
    }
    if request.op == "rename" {
        return cli_rename(app, request);
    }
    if request.op == "send" {
        return cli::idempotency::cache().run_for(origin, request, || {
            cli_send(app, request, connected, origin)
        });
    }
    if request.op == "wait" {
        return cli_wait(app, request, connected);
    }
    if matches!(
        request.op.as_str(),
        "focus" | "close" | "resize" | "zoom" | "swap" | "move"
    ) {
        return cli_layout(app, request);
    }
    let state = app.state::<AppState>();
    let sessions = cli_sessions(&state);
    cli::handle(request, &state.layout.state(), &sessions, |id| {
        state.pty_pool.scrollback_rows(id)
    })
}

/// `tyba send <pane> <texto>`: entrega o texto ao agente do pane, como a fila
/// de prompts (colagem, pausa, Enter). Ver [`cli::checked_send_text`] e
/// [`cli::send_refusal`] para o que é recusado; a recusa é conferida de novo
/// antes do Enter.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cli_send(
    app: &AppHandle,
    request: &cli::ControlRequest,
    _connected: &dyn Fn() -> bool,
    origin: cli::idempotency::Origin<'_>,
) -> cli::ControlResponse {
    use cli::{ControlResponse, EXIT_FAILURE};

    let text = match cli::checked_send_text(request) {
        Ok(text) => text,
        Err(response) => return response,
    };
    let state = app.state::<AppState>();
    let pane = match cli::resolve_target(
        &state.layout.state(),
        &state.sessions.list(),
        request,
        request.target.as_deref().unwrap_or(""),
    ) {
        Ok(pane) => pane,
        Err(response) => return response,
    };
    let Some(_busy) = CLI_SEND_BUSY.claim(origin, &pane) else {
        return ControlResponse::error(
            EXIT_FAILURE,
            "another `tyba send` is in progress; try again",
        );
    };
    let Ok(id) = pane.parse::<SessionId>() else {
        return ControlResponse::error(EXIT_FAILURE, "invalid pane");
    };
    let refusal = |state: &AppState| {
        let Some(session) = state.sessions.get(id) else {
            return Some("the pane closed");
        };
        cli::send_refusal(
            cli::SendInput::Text,
            agent_in_front(state, id, &session.kind),
            &session.status,
            state.pty_pool.shell_at_prompt(id),
        )
    };
    let (pastes, strategy) = match rich_input_plan(&state, id) {
        Ok(plan) => plan,
        Err(e) => return ControlResponse::error(EXIT_FAILURE, e),
    };
    let (normalized, _) = rich_input::normalize(&text);
    let payload = match rich_input::plan_injection(&normalized, pastes) {
        Ok(payload) => payload,
        Err(e) => return ControlResponse::error(EXIT_FAILURE, e),
    };
    {
        // A trava do input rico: nem a caixa de texto nem a fila entram no
        // meio da colagem e do Enter.
        let _submitting = state.rich_input_submit.lock();
        if let Some(reason) = refusal(&state) {
            return ControlResponse::error(EXIT_FAILURE, reason);
        }
        if let Err(e) = state.pty_pool.write(id, &payload) {
            return ControlResponse::error(
                EXIT_FAILURE,
                format!("could not write to the pane: {e}"),
            );
        }
        if !strategy.delay.is_zero() {
            std::thread::sleep(strategy.delay);
        }
        // O agente pode ter acordado sozinho na pausa (um bash de fundo
        // acabou) e aberto um prompt: o Enter não vai.
        if let Some(reason) = refusal(&state) {
            return ControlResponse::error(
                EXIT_FAILURE,
                format!("text pasted but not sent: {reason}"),
            );
        }
        if let Err(e) = state.pty_pool.write(id, strategy.submit_bytes) {
            return ControlResponse::error(
                EXIT_FAILURE,
                format!("could not write to the pane: {e}"),
            );
        }
    }
    // O texto já foi enviado: espera o prazo inteiro mesmo com o cliente
    // fora, para a resposta (que a idempotência guarda) ser a verdadeira.
    let delivered = cli::confirm_delivery(
        || {
            !state
                .sessions
                .get(id)
                .is_some_and(|s| matches!(s.status, SessionStatus::Idle { .. }))
        },
        std::time::Instant::now() + CLI_SEND_CONFIRM_WAIT,
        Duration::from_millis(100),
    );
    match serde_json::to_value(cli::SendResult { pane, delivered }) {
        Ok(value) => ControlResponse::ok(value),
        Err(e) => ControlResponse::error(EXIT_FAILURE, e.to_string()),
    }
}

/// `tyba focus|close|resize|zoom|swap|move`: o mesmo que o clique, o × e o
/// arrasto da divisória no app, sobre o pane que o alvo nomeia.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cli_layout(app: &AppHandle, request: &cli::ControlRequest) -> cli::ControlResponse {
    use cli::{ControlResponse, EXIT_FAILURE};

    let state = app.state::<AppState>();
    let respond = |result: Result<cli::LayoutResult, String>| match result
        .and_then(|r| serde_json::to_value(r).map_err(|e| e.to_string()))
    {
        Ok(value) => ControlResponse::ok(value),
        Err(e) => ControlResponse::error(EXIT_FAILURE, e),
    };
    // `focus --<direção>`/`--back`: parte do foco do app, sem alvo.
    if request.op == "focus" {
        if let Some(direction) = request.direction.as_deref() {
            let moved = match direction {
                "back" => state.layout.focus_back(),
                other => match layout::arrange::Direction::parse(other) {
                    Some(dir) => state.layout.focus_direction(dir),
                    None => return ControlResponse::error(cli::EXIT_USAGE, "unknown direction"),
                },
            };
            let pane = match moved {
                Ok(Some(pane)) => pane,
                Ok(None) if direction == "back" => {
                    return ControlResponse::error(
                        EXIT_FAILURE,
                        "there is no previous focus to go back to",
                    )
                }
                Ok(None) => {
                    return ControlResponse::error(EXIT_FAILURE, "no pane in that direction")
                }
                Err(e) => return ControlResponse::error(EXIT_FAILURE, e.to_string()),
            };
            emit_layout(app, &state);
            let session = state.layout.session_of_pane(pane);
            return respond(Ok(cli::LayoutResult {
                pane: session.map(|s| s.to_string()).unwrap_or_default(),
                zoomed: None,
            }));
        }
    }
    let sessions = state.sessions.list();
    // O alvo como o dono digitou → (sessão, pane na tela).
    let locate =
        |target: Option<&str>| -> Result<(String, SessionId, layout::PaneId), ControlResponse> {
            let pane = cli::resolve_target(
                &state.layout.state(),
                &sessions,
                request,
                target.unwrap_or(""),
            )?;
            pane.parse::<SessionId>()
                .ok()
                .and_then(|id| Some((pane.clone(), id, state.layout.pane_of_session(id)?)))
                .ok_or_else(|| {
                    ControlResponse::error(EXIT_FAILURE, "the pane is no longer on screen")
                })
        };
    let (pane, session_id, pane_id) = match locate(request.target.as_deref()) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let mut zoomed = None;
    let done = match request.op.as_str() {
        "focus" => state
            .layout
            .focus_pane(pane_id)
            .map(|()| emit_layout(app, &state))
            .map_err(|e| e.to_string()),
        "close" => {
            let Some(session) = sessions.iter().find(|s| s.id == session_id) else {
                return ControlResponse::error(EXIT_FAILURE, "the pane is no longer on screen");
            };
            match cli::close_refusal(session) {
                Some(reason) => return ControlResponse::error(EXIT_FAILURE, reason),
                None => close_pane_now(app, &state, pane_id),
            }
        }
        "zoom" => match state.layout.toggle_zoom(pane_id) {
            Ok(now) => {
                zoomed = Some(now);
                emit_layout(app, &state);
                Ok(())
            }
            Err(layout::LayoutError::NotASplit(_)) => {
                return ControlResponse::error(
                    EXIT_FAILURE,
                    "the pane is alone in its tab; nothing to zoom",
                )
            }
            Err(e) => Err(e.to_string()),
        },
        "swap" | "move" => {
            let (_, _, other) = match locate(request.other.as_deref()) {
                Ok(found) => found,
                Err(response) => return response,
            };
            let result = if request.op == "swap" {
                state.layout.swap_panes(pane_id, other)
            } else {
                let Some(side) = request
                    .direction
                    .as_deref()
                    .and_then(layout::arrange::Direction::parse)
                else {
                    return ControlResponse::error(
                        cli::EXIT_USAGE,
                        "missing side (left, right, up, down)",
                    );
                };
                let share = request.percent.map(|p| f64::from(p) / 100.0);
                state.layout.move_pane(pane_id, other, side, share)
            };
            match result {
                Ok(()) => {
                    emit_layout(app, &state);
                    Ok(())
                }
                Err(layout::LayoutError::SamePane(_)) => {
                    return ControlResponse::error(EXIT_FAILURE, "both targets are the same pane")
                }
                Err(e) => Err(e.to_string()),
            }
        }
        _ => match request.percent {
            Some(percent) => match state
                .layout
                .set_pane_share(pane_id, f64::from(percent) / 100.0)
            {
                Ok(()) => {
                    emit_layout(app, &state);
                    Ok(())
                }
                Err(layout::LayoutError::NotASplit(_)) => {
                    return ControlResponse::error(
                        EXIT_FAILURE,
                        "the pane is alone in its tab; nothing to resize",
                    )
                }
                Err(e) => Err(e.to_string()),
            },
            None => return ControlResponse::error(cli::EXIT_USAGE, "missing size (10–90)"),
        },
    };
    respond(done.map(|()| cli::LayoutResult { pane, zoomed }))
}

/// `tyba rename`: o rótulo de um pane (o título da sessão de terminal), o
/// título de uma aba ou o nome de uma sessão da barra lateral — o mesmo que o
/// `rename_workspace` do app, no caso da sessão.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cli_rename(app: &AppHandle, request: &cli::ControlRequest) -> cli::ControlResponse {
    use cli::{ControlResponse, RenameTarget, EXIT_FAILURE};

    let state = app.state::<AppState>();
    let (target, name) =
        match cli::checked_rename(&state.layout.state(), &state.sessions.list(), request) {
            Ok(found) => found,
            Err(response) => return response,
        };
    let gone = || ControlResponse::error(cli::EXIT_TARGET, "it is no longer on screen");
    let done = match &target {
        RenameTarget::Pane(id) => match SessionId::parse_str(id) {
            Ok(id) if state.sessions.set_title(app, id, &name) => Ok(()),
            _ => return gone(),
        },
        RenameTarget::Tab(id) => match id.parse::<layout::TabId>() {
            Ok(tab) => state.layout.rename_tab(tab, &name),
            Err(_) => return gone(),
        },
        RenameTarget::Session(id) => match id.parse::<layout::WorkspaceId>() {
            Ok(ws) => state.layout.rename_workspace(ws, &name),
            Err(_) => return gone(),
        },
    };
    // O `LayoutError` fala português (é do app): a CLI responde em inglês.
    match done {
        Ok(()) => {}
        Err(layout::LayoutError::TabNotFound(_) | layout::LayoutError::WorkspaceNotFound(_)) => {
            return gone()
        }
        Err(layout::LayoutError::NameTooLong(max)) => {
            return ControlResponse::error(
                cli::EXIT_USAGE,
                format!("the name is longer than {max} bytes"),
            )
        }
        Err(_) => return ControlResponse::error(EXIT_FAILURE, "TYBA could not save the new name"),
    }
    emit_layout(app, &state);
    match serde_json::to_value(target.result(name)) {
        Ok(value) => ControlResponse::ok(value),
        Err(e) => ControlResponse::error(EXIT_FAILURE, e.to_string()),
    }
}

/// `tyba run [--wait] -- <comando>`: abre uma aba com um shell novo e digita o
/// comando nela, como o dono digitaria. `tyba split` (divide o pane do alvo)
/// e `tyba new-tab` (abre uma aba) passam por aqui também, com o comando
/// opcional: sem ele, o shell abre vazio.
///
/// Guarda-corpo, nesta ordem e sem exceção: o texto passa pelo
/// [`cli::checked_run_command`] (uma linha só, nada que o guarda-corpo fixo
/// recuse); o shell nasce com o `core.hooksPath` do TYBA no env, como uma
/// sessão de agente — sem a pasta de hooks, recusa (fail closed) em vez de
/// abrir um shell sem o pre-push. Só digita com a integração do shell dizendo
/// "prompt pintado, nada rodando".
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cli_run(
    app: &AppHandle,
    request: &cli::ControlRequest,
    connected: &dyn Fn() -> bool,
) -> cli::ControlResponse {
    use cli::{ControlResponse, EXIT_FAILURE};

    let command = match cli::checked_open_command(request) {
        Ok(command) => command,
        Err(response) => return response,
    };
    let split_kind = match request.op.as_str() {
        "split" => match cli::split_kind(request.direction.as_deref()) {
            Ok(kind) => kind,
            Err(response) => return response,
        },
        _ => layout::SplitKind::V,
    };
    if request.op == "new-tab" && request.tab.is_some() {
        return ControlResponse::error(cli::EXIT_USAGE, "`tyba new-tab` takes no -t");
    }
    let state = app.state::<AppState>();
    if !state.boot.wait_ready(BOOT_WAIT) {
        return ControlResponse::error(EXIT_FAILURE, "TYBA is still starting; try again");
    }
    let hooks = match session::ensure_git_hooks() {
        Ok(dir) => dir,
        Err(detail) => {
            return ControlResponse::error(
                EXIT_FAILURE,
                format!("no TYBA pre-push hook ({detail}); refused"),
            )
        }
    };
    let mut env = agent::git_hooks::config_env(|k| std::env::var(k).ok(), &hooks.to_string_lossy());
    // Um `git -c core.hooksPath=…` herdado venceria o nosso: o mesmo corte do
    // agente (`with_hooks`). Vazio = nada para o git ler.
    if let Ok(params) = std::env::var("GIT_CONFIG_PARAMETERS") {
        let kept = agent::git_hooks::strip_hookspath_params(&params).unwrap_or_default();
        env.push(("GIT_CONFIG_PARAMETERS".into(), kept));
    }
    let cwd = request.cwd.as_deref().map(std::path::PathBuf::from);
    if cwd.as_deref().is_some_and(|dir| !dir.is_dir()) {
        return ControlResponse::error(cli::EXIT_USAGE, "--cwd is not a directory");
    }
    // `tyba split`: o pane alvo (com `-s`/`-t` só como escopo dele), como o
    // `focus` o resolve. O `--split` do `run`: o pane de quem chamou.
    let split_of = if request.op == "split" {
        match cli::resolve_target(
            &state.layout.state(),
            &state.sessions.list(),
            request,
            request.target.as_deref().unwrap_or(""),
        ) {
            Ok(pane) => Some(pane),
            Err(response) => return response,
        }
    } else {
        request.split_of.clone()
    };
    // Acha o pane ANTES de criar a sessão — pane que não existe mais não
    // deixa shell órfão para trás.
    let split_origin = match split_of.as_deref() {
        None => None,
        Some(pane) => match SessionId::parse_str(pane)
            .ok()
            .and_then(|id| state.layout.pane_of_session(id))
        {
            Some(origin) => Some(origin),
            None => {
                return ControlResponse::error(
                    cli::EXIT_TARGET,
                    "the pane to split is no longer on screen",
                )
            }
        },
    };
    // O foco volta a quem tinha: no `--split`, o pane de quem chamou; no
    // `tyba split`, o pane em foco antes (pode ser outro, numa outra aba).
    // Com uma aba de tela (Git, PRs, diff) em foco não há pane a devolver: o
    // foco não muda, e o dono não é puxado para a aba do pane dividido.
    let refocus = match request.op.as_str() {
        "split" => state.layout.focused_pane(),
        _ => split_origin,
    };
    // `-s`/`-t`: onde abrir (a sessão da tela, e a aba cujo pane em foco o
    // shell novo divide), achado também ANTES de criar a sessão. No `split`
    // eles só dizem onde achar o pane, já resolvido acima.
    let place = if request.op != "split" && (request.session.is_some() || request.tab.is_some()) {
        let found = cli::resolve_place(&state.layout.state(), &state.sessions.list(), request)
            .and_then(|(ws, tab)| {
                let ws = ws
                    .parse::<layout::WorkspaceId>()
                    .map_err(|_| ControlResponse::error(EXIT_FAILURE, "invalid session id"))?;
                let Some(tab) = tab else {
                    return Ok((ws, None));
                };
                let layout = state.layout.state();
                let pane = layout
                    .workspaces
                    .iter()
                    .flat_map(|w| &w.tabs)
                    .find(|t| t.id.to_string() == tab)
                    .and_then(|t| {
                        let root = t.root.as_ref()?;
                        let mut ids = Vec::new();
                        root.leaf_sessions(&mut ids);
                        let focused = t.active_pane.filter(|p| root.leaf_session(*p).is_some());
                        focused
                            .or_else(|| ids.first().and_then(|s| state.layout.pane_of_session(*s)))
                    });
                match pane {
                    Some(pane) => Ok((ws, Some(pane))),
                    None => Err(ControlResponse::error(
                        cli::EXIT_TARGET,
                        "that tab has no terminal to split; pick another tab or only -s",
                    )),
                }
            });
        match found {
            Ok(place) => Some(place),
            Err(response) => return response,
        }
    } else if request.op != "split" && split_of.is_none() {
        // Item 21 (Q7): sem `-s`/`-t`, de dentro de um pane, a aba nova
        // abre na sessão que a janela daquele pane mostra — não na da janela
        // da vez. Janela do pane vazia: como antes.
        caller_window(&state, request)
            .and_then(|window| state.layout.active_workspace_in(&window))
            .map(|ws| (ws, None))
    } else {
        None
    };
    // A sessão do pane dividido (o pane é a sessão).
    let split_source_id = split_of
        .as_deref()
        .and_then(|pane| SessionId::parse_str(pane).ok());
    let split_source = split_source_id.map(|id| state.sessions.get(id));
    // `tyba split` só divide pane local: o de servidor ou de container
    // ganharia um shell daqui, na home.
    if request.op == "split" {
        if let Some(reason) = split_source
            .as_ref()
            .and_then(|s| s.as_ref())
            .and_then(|s| cli::split_refusal(&s.kind))
        {
            return ControlResponse::error(cli::EXIT_USAGE, reason);
        }
    }
    // `tyba split` herda a pasta viva do pane dividido; sem leitura dela, a
    // raiz do repo da sessão — o mesmo do split do app.
    let cwd = match (request.op.as_str(), split_source_id) {
        ("split", Some(src)) => {
            let repo_root = state
                .layout
                .workspace_of_session(src)
                .and_then(|ws| {
                    state
                        .layout
                        .state()
                        .workspaces
                        .into_iter()
                        .find(|w| w.id == ws)
                })
                .and_then(|w| w.repo_root)
                .map(std::path::PathBuf::from);
            inherited_shell_cwd(cwd.or(repo_root), session_foreground_cwd(&state, src))
        }
        _ => cwd,
    };
    // Redige ANTES de cortar: cortada no meio, a senha de uma URL perde o `@`
    // e o padrão não casa mais — iria crua para o título no banco. Sem
    // comando, o título padrão do shell.
    let title: Option<String> = command
        .as_deref()
        .map(|c| session::redact::redact(c).chars().take(40).collect());
    let handle = app.clone();
    let session = match state.sessions.create_shell_session_as(
        app.clone(),
        &state.pty_pool,
        CreateSessionOpts {
            kind: SessionKind::Shell,
            title,
            cwd,
            cols: 120,
            rows: 32,
            worktree_task: None,
            attach_existing: false,
            shell: None,
            inherit_cwd_from: None,
            initial_prompt: None,
            agent_model: None,
            agent_command: None,
            prepared_worktree: None,
            account_profile: None,
            // `--split`: o modo de perfil de quem chamou (Manual mantém a
            // escolha; Automático resolve pela pasta).
            profile_mode: split_source.map(|origin| session::inherited_mode(origin.as_ref())),
        },
        session::SessionOwner::Grid,
        &env,
        move |id| {
            cli::waiters::cancel(&id.to_string());
            session_exited(&handle, id);
        },
    ) {
        Ok(session) => session,
        Err(e) => return ControlResponse::error(EXIT_FAILURE, e.to_string()),
    };
    let id = session.id;
    let placed = match (split_origin, place) {
        (None, Some((_, Some(pane)))) => state
            .layout
            .split_pane(pane, layout::SplitKind::V, id)
            .map(|_| ())
            .inspect_err(|_| dispose_shells(&state, &[id])),
        (None, Some((ws, None))) => state
            .layout
            .create_tab(id, Some(ws))
            .map(|_| ())
            .inspect_err(|_| dispose_shells(&state, &[id])),
        (None, None) => state.layout.open_session(id),
        // Dividido, e o foco volta a quem tinha: o dono (ou o agente) segue
        // digitando no pane dele, não no shell novo.
        (Some(origin), _) => match state.layout.split_pane(origin, split_kind, id) {
            // Devolver o foco é melhor esforço: o pane novo já existe e não
            // pode virar erro (nem ficar órfão) porque o foco falhou.
            Ok(_) => {
                if let Some(back) = refocus {
                    if let Err(e) = state.layout.focus_pane(back) {
                        eprintln!("[tyba] split: o foco não voltou ({e})");
                    }
                }
                Ok(())
            }
            Err(e) => {
                // O pane sumiu entre achar e dividir: o shell novo não fica
                // rodando fora da tela.
                dispose_shells(&state, &[id]);
                Err(e)
            }
        },
    };
    if let Err(e) = placed {
        return ControlResponse::error(EXIT_FAILURE, e.to_string());
    }
    emit_layout(app, &state);
    let pane = id.to_string();
    // `split`/`new-tab` sem comando: o shell abre vazio, nada a digitar.
    let Some(command) = command else {
        return match serde_json::to_value(cli::RunResult {
            pane,
            exit_code: None,
            lines: None,
        }) {
            Ok(value) => ControlResponse::ok(value),
            Err(e) => ControlResponse::error(EXIT_FAILURE, e.to_string()),
        };
    };

    cli_type_command(&state, id, pane, &command, request.wait, connected)
}

/// O fim do `tyba run`/`split`/`new-tab` com comando: espera o shell novo
/// (`id`, pane `pane`) chegar ao prompt, digita `command` e, com `wait`,
/// espera o bloco fechar.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cli_type_command(
    state: &AppState,
    id: SessionId,
    pane: String,
    command: &str,
    wait: bool,
    connected: &dyn Fn() -> bool,
) -> cli::ControlResponse {
    use cli::{ControlResponse, EXIT_FAILURE};

    let deadline = std::time::Instant::now() + CLI_RUN_PROMPT_WAIT;
    while state.pty_pool.shell_at_prompt(id) != Some(true) {
        if state.pty_pool.hook_expected(id) == Some(false) {
            return ControlResponse::error(
                EXIT_FAILURE,
                "the default shell has no TYBA integration (bash and zsh only)",
            );
        }
        if std::time::Instant::now() >= deadline || !connected() {
            return ControlResponse::error(EXIT_FAILURE, "the new shell never reached the prompt");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    let done = wait.then(|| cli::waiters::register(&pane));
    let withdraw = |done: &Option<(u64, _)>| {
        if let Some((ticket, _)) = done {
            cli::waiters::withdraw(&pane, *ticket);
        }
    };
    // A aba nova tem o foco: o que o dono digitou nela enquanto o shell subia
    // se somaria ao comando. Limpa a linha antes, como o `--resume`.
    let mut line = KILL_LINE.to_vec();
    line.extend_from_slice(b"\x05\x15");
    line.extend_from_slice(cli::typed_run_line(command).as_bytes());
    line.push(b'\r');
    {
        let _submitting = state.rich_input_submit.lock();
        if let Err(e) = state.pty_pool.write(id, &line) {
            withdraw(&done);
            return ControlResponse::error(EXIT_FAILURE, e.to_string());
        }
    }
    let result = match done {
        None => cli::RunResult {
            pane,
            exit_code: None,
            lines: None,
        },
        Some((_, ref rx)) => loop {
            use std::sync::mpsc::RecvTimeoutError;
            match rx.recv_timeout(std::time::Duration::from_millis(500)) {
                Ok(done) => break cli::run_result(pane, done),
                Err(RecvTimeoutError::Disconnected) => {
                    return ControlResponse::error(
                        EXIT_FAILURE,
                        "the terminal closed before the command finished",
                    )
                }
                // Ninguém mais lê (Ctrl-C, timeout do agente): solta a vaga.
                // O comando segue rodando na aba.
                Err(RecvTimeoutError::Timeout) if !connected() => {
                    withdraw(&done);
                    // Já foi digitado: a resposta (que a idempotência guarda)
                    // diz onde, para quem repetir não rodar de novo às cegas.
                    return cli::abandoned_run(&pane);
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        },
    };
    match serde_json::to_value(result) {
        Ok(value) => ControlResponse::ok(value),
        Err(e) => ControlResponse::error(EXIT_FAILURE, e.to_string()),
    }
}

/// `tyba split`/`new-tab` da CLI remota (fatia 6), já passados pelo
/// `relay_policy` (alvo e sessão trocados pelos ids inteiros, visíveis ao
/// host). O pane novo nasce no daemon do host `host_id`
/// ([`create_host_session`]): ao lado do alvo, ou numa aba da sessão de
/// quem chamou, sem tirar o foco de quem digita aqui. Nunca um shell
/// daqui, nunca `run`, e no máximo [`remote::relay::MAX_OPENS`] por janela
/// (cada um é um spawn pela rede).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cli_relay_open(
    app: &AppHandle,
    request: &cli::ControlRequest,
    host_id: &str,
    connected: &dyn Fn() -> bool,
) -> cli::ControlResponse {
    use cli::{ControlResponse, EXIT_FAILURE};

    let split = match request.op.as_str() {
        "split" => true,
        "new-tab" => false,
        op => {
            return ControlResponse::error(
                EXIT_FAILURE,
                format!("`tyba {op}` is not available from a remote session"),
            )
        }
    };
    let command = match cli::checked_open_command(request) {
        Ok(command) => command,
        Err(response) => return response,
    };
    if !split && request.tab.is_some() {
        return ControlResponse::error(cli::EXIT_USAGE, "`tyba new-tab` takes no -t");
    }
    if request.cwd.is_some() {
        return ControlResponse::error(
            cli::EXIT_USAGE,
            "--cwd is not available from a remote session (the pane opens in the home there)",
        );
    }
    let state = app.state::<AppState>();
    if !state.boot.wait_ready(BOOT_WAIT) {
        return ControlResponse::error(EXIT_FAILURE, "TYBA is still starting; try again");
    }
    // Onde, achado ANTES de criar: o pane que sumiu não deixa sessão órfã
    // lá. O alvo do `split` é deste host (a política já resolveu na lista
    // filtrada; conferido de novo aqui).
    let place = if split {
        let kind = match cli::split_kind(request.direction.as_deref()) {
            Ok(kind) => kind,
            Err(response) => return response,
        };
        let target = request.target.as_deref().unwrap_or("");
        let missing = || {
            ControlResponse::error(
                cli::EXIT_TARGET,
                format!("no pane named '{target}' (see `tyba ls`)"),
            )
        };
        let Ok(source) = SessionId::parse_str(target) else {
            return missing();
        };
        let on_host = state
            .sessions
            .get(source)
            .is_some_and(|s| remote::relay::accepts(Some(&s.kind), host_id));
        if !on_host {
            return missing();
        }
        match state.layout.pane_of_session(source) {
            Some(pane) => layout::Placement::Split(pane, kind),
            None => {
                return ControlResponse::error(
                    cli::EXIT_TARGET,
                    "the pane to split is no longer on screen",
                )
            }
        }
    } else {
        match request
            .session
            .as_deref()
            .map(str::parse::<layout::WorkspaceId>)
        {
            // A política sempre fixa a sessão de quem chama (ou a do
            // `-s`): sem ela, a aba cairia na sessão ativa daqui.
            None => {
                return ControlResponse::error(
                    EXIT_FAILURE,
                    "this pane is not on screen in TYBA; use -s to pick a session",
                )
            }
            Some(Ok(ws)) => layout::Placement::Tab(Some(ws)),
            Some(Err(_)) => return ControlResponse::error(EXIT_FAILURE, "invalid session id"),
        }
    };
    // O total de sessões vivas do host tem teto; o ritmo, a janela abaixo.
    if !remote::relay::room_for_another(&cli_sessions(&state), host_id) {
        return ControlResponse::error(
            EXIT_FAILURE,
            "too many open panes from this machine; close some and try again",
        );
    }
    if !remote::relay::take_open(host_id) {
        return ControlResponse::error(
            EXIT_FAILURE,
            "too many new panes from this machine; wait a moment and try again",
        );
    }
    // Só o código do erro volta ao remoto: o detalhe pode trazer texto
    // daqui (caminho, mensagem do ssh).
    let session = match create_host_session(app, host_id, 120, 32) {
        Ok(session) => session,
        Err(e) => {
            return ControlResponse::error(
                EXIT_FAILURE,
                format!("could not open the pane on the server ({})", e.code),
            )
        }
    };
    let id = session.id;
    // Sem mudar a tela daqui: sessão, aba e pane em foco ficam como estavam,
    // mesmo com o dono numa aba sem pane (diff, git, CI).
    if state.layout.place_unfocused(id, place).is_err() {
        // O lugar sumiu entre achar e abrir: a sessão de lá não fica viva
        // fora da tela.
        dispose_shells(&state, &[id]);
        return ControlResponse::error(EXIT_FAILURE, "the place for the new pane is gone");
    }
    emit_layout(app, &state);
    let pane = id.to_string();
    match command {
        None => match serde_json::to_value(cli::RunResult {
            pane,
            exit_code: None,
            lines: None,
        }) {
            Ok(value) => ControlResponse::ok(value),
            Err(e) => ControlResponse::error(EXIT_FAILURE, e.to_string()),
        },
        Some(command) => cli_type_command(&state, id, pane, &command, false, connected),
    }
}

/// `tyba wait <pane> [--for D]`: espera o comando que roda no pane fechar o
/// bloco (`133;D`, a mesma espera do `run --wait`) e responde o código dele.
/// Com o shell já no prompt, responde na hora o código do último comando
/// (`null` se nenhum fechou). Sem a integração do shell não há como saber o
/// fim: recusa em vez de esperar para sempre.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cli_wait(
    app: &AppHandle,
    request: &cli::ControlRequest,
    connected: &dyn Fn() -> bool,
) -> cli::ControlResponse {
    use cli::{ControlResponse, EXIT_FAILURE};
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::{Duration, Instant};

    let state = app.state::<AppState>();
    let sessions = state.sessions.list();
    let pane = match cli::resolve_target(
        &state.layout.state(),
        &sessions,
        request,
        request.target.as_deref().unwrap_or(""),
    ) {
        Ok(pane) => pane,
        Err(response) => return response,
    };
    let Ok(id) = SessionId::parse_str(&pane) else {
        return ControlResponse::error(EXIT_FAILURE, "the pane has no live terminal");
    };
    let respond = |result: cli::WaitResult| match serde_json::to_value(result) {
        Ok(value) => ControlResponse::ok(value),
        Err(e) => ControlResponse::error(EXIT_FAILURE, e.to_string()),
    };
    // Registra ANTES de olhar o prompt: um bloco que fechar entre as duas
    // coisas não se perde.
    let (ticket, rx) = cli::waiters::register(&pane);
    match state.pty_pool.shell_at_prompt(id) {
        Some(true) => {
            cli::waiters::withdraw(&pane, ticket);
            return respond(cli::WaitResult {
                pane,
                exit_code: state.pty_pool.last_exit_code(id),
                waited: false,
                host: None,
            });
        }
        Some(false) if state.pty_pool.hook_expected(id) != Some(false) => {}
        Some(false) => {
            cli::waiters::withdraw(&pane, ticket);
            return ControlResponse::error(
                EXIT_FAILURE,
                "the pane has no TYBA shell integration (bash and zsh only); cannot tell when the command ends",
            );
        }
        None => {
            cli::waiters::withdraw(&pane, ticket);
            return ControlResponse::error(EXIT_FAILURE, "the pane has no live terminal");
        }
    }
    let deadline = request
        .timeout_ms
        .map(|ms| Instant::now() + Duration::from_millis(ms));
    loop {
        let step = deadline.map_or(Duration::from_millis(500), |d| {
            d.saturating_duration_since(Instant::now())
                .min(Duration::from_millis(500))
        });
        match rx.recv_timeout(step) {
            Ok(done) => {
                return respond(cli::WaitResult {
                    pane,
                    exit_code: done.exit_code,
                    waited: true,
                    host: None,
                })
            }
            Err(RecvTimeoutError::Disconnected) => {
                return ControlResponse::error(
                    EXIT_FAILURE,
                    "the terminal closed before the command finished",
                )
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if !connected() {
            cli::waiters::withdraw(&pane, ticket);
            return ControlResponse::error(EXIT_FAILURE, "the caller stopped waiting");
        }
        // O pane morreu sem fechar o bloco (o `cancel` só vem do `run`).
        if state.pty_pool.shell_at_prompt(id).is_none() {
            cli::waiters::withdraw(&pane, ticket);
            return ControlResponse::error(
                EXIT_FAILURE,
                "the terminal closed before the command finished",
            );
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            cli::waiters::withdraw(&pane, ticket);
            return ControlResponse::error(
                cli::EXIT_TIMEOUT,
                format!("the command in pane {pane} is still running; --for timed out"),
            );
        }
    }
}

/// Sessões que o "Encerrar todas as sessões" derrubou (D6): o fim delas não
/// fecha a aba (decisão do dono, 2026-12-01).
#[derive(Default)]
struct EndingAll(parking_lot::Mutex<std::collections::HashSet<SessionId>>);

impl EndingAll {
    // Quem marca é o "Encerrar todas", que só existe com o daemon (macOS e Linux).
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    fn mark(&self, ids: impl IntoIterator<Item = SessionId>) {
        self.0.lock().extend(ids);
    }

    fn take(&self, id: SessionId) -> bool {
        self.0.lock().remove(&id)
    }
}

/// O shell da grade que saiu sozinho (`exit`) fecha a aba: some do layout e
/// do banco. O que o dono encerrou com o "Encerrar todas as sessões" fica na
/// aba mostrando o fim, no banco, e dá para abrir um shell novo nela
/// ([`reopen_shell_tab`]). Devolve se o layout mudou.
fn retire_exited_shell(
    sessions: &session::SessionManager,
    pty_pool: &SharedPtyPool,
    layout: &layout::LayoutManager,
    id: SessionId,
    kind: &SessionKind,
    ended_by_owner: bool,
) -> bool {
    if !matches!(kind, SessionKind::Shell) || ended_by_owner {
        return false;
    }
    sessions.dispose(pty_pool, id);
    let _ = layout.session_disposed(id);
    true
}

/// O que a saída de `id` é, se a sessão é de host (`None`: não é). Com
/// `Some(Dropped | Quit)`, o [`session_exited`] para ali: a aba não vai ao
/// banco como encerrada.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn host_exit_of(pool: &pty::PtyPool, kind: &SessionKind, id: SessionId) -> Option<pty::HostExit> {
    matches!(kind, SessionKind::Remote { .. }).then(|| pool.host_exit(id))
}

fn session_exited(app: &AppHandle, id: SessionId) {
    crate::diag!("session", "sessão {id}: processo saiu");
    // Morreu guardado (desfazer fechamento): o guardado fecha de vez.
    if parked::exited(&parked::BOOK, &ParkHands(app), id) {
        return;
    }
    let state = app.state::<AppState>();
    let Some(session) = state.sessions.get(id) else {
        return;
    };
    // Sessão de host cuja conexão caiu (R2 bloco 5): o processo segue lá. A
    // aba fica, sem entrada, e espera a volta — nada de turno encerrado nem
    // de saída.
    // No ⌘Q (R2 bloco 6) o `detach_daemon` já tirou o handle do pool: a
    // queda que chegou junto não é a saída, e a aba não vai ao banco como
    // encerrada (o boot a religa).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    match host_exit_of(&state.pty_pool, &session.kind, id) {
        Some(pty::HostExit::Dropped(daemon)) => {
            // Caiu no meio do "Desanexar": não há volta a esperar nem `Kill`
            // a mandar — a sessão segue lá, como o dono pediu.
            if REMOTE_MARKS.lock().is_detached(id) {
                // A tela herdada que o `release_dropped` acabou de guardar
                // não vale para o próximo "Abrir".
                state.pty_pool.detach_on_host(id);
                return;
            }
            let (back, decision) = crate::remote::back::Back::dropped(std::time::Instant::now());
            track_host_drop(app, id, Some(daemon), back, decision);
            return;
        }
        // O "Derrubar" do dono de lá (tailnet, gate do T7b): sem religar
        // sozinha; o véu diz que foi derrubada lá e oferece "Reconectar".
        Some(pty::HostExit::Held(daemon)) => {
            if REMOTE_MARKS.lock().is_detached(id) {
                state.pty_pool.detach_on_host(id);
                return;
            }
            state.sessions.mark_dropped_by_owner(id);
            let (back, decision) = crate::remote::back::Back::held(std::time::Instant::now());
            track_host_drop(app, id, Some(daemon), back, decision);
            return;
        }
        Some(pty::HostExit::Quit) => return,
        Some(pty::HostExit::Exited) | None => {}
    }
    // O processo morreu sem `SessionEnd` (crash, SIGKILL): o turno que
    // estava aberto acaba aqui.
    agent::session::close_turn(
        app,
        &state.sessions,
        id,
        agent::turn::TurnOutcome::Interrupted,
        None,
    );
    teardown_agent_session(app, &state, id);
    let ended_by_owner = app.try_state::<EndingAll>().is_some_and(|e| e.take(id));
    if retire_exited_shell(
        &state.sessions,
        &state.pty_pool,
        &state.layout,
        id,
        &session.kind,
        ended_by_owner,
    ) {
        emit_layout(app, &state);
    } else {
        state
            .sessions
            .set_status(app, id, SessionStatus::Exited { code: -1 });
        let _ = state.repo_reconcile.send(());
    }
}

fn ssh_target(state: &AppState, id: SessionId) -> Option<(String, String, String)> {
    let session = state.sessions.get(id)?;
    let SessionKind::Ssh { host_id } = &session.kind else {
        return None;
    };
    let hosts = state.store.load_hosts().ok()?;
    let alias = hosts.iter().find(|h| &h.id == host_id)?.alias.clone();
    let install = crate::ssh::tmux::install_id(&state.store).ok()?;
    let name = crate::ssh::tmux::session_name(&install, id);
    Some((host_id.clone(), alias, name))
}

#[derive(Clone, serde::Serialize)]
struct SessionTunnelPayload {
    session_id: SessionId,
    tunnels: Vec<crate::ssh::tunnel::SessionTunnel>,
}

fn emit_session_tunnels(
    app: &AppHandle,
    id: SessionId,
    tunnels: &[crate::ssh::tunnel::SessionTunnel],
) {
    let _ = app.emit(
        "session-tunnels",
        SessionTunnelPayload {
            session_id: id,
            tunnels: tunnels.to_vec(),
        },
    );
}

fn restore_session_tunnels(app: &AppHandle, id: SessionId, alias: &str) {
    let state = app.state::<AppState>();
    let Ok(mut tunnels) = state.store.load_session_tunnels(id) else {
        return;
    };
    if tunnels.is_empty() {
        return;
    }
    emit_session_tunnels(app, id, &tunnels);
    for t in &mut tunnels {
        t.state = if crate::ssh::tunnel::control_master_available() {
            match crate::ssh::tunnel::open_on_master(alias, &t.tunnel) {
                Ok(()) => crate::ssh::tunnel::TunnelState::Live,
                Err(e) => crate::ssh::tunnel::TunnelState::Error {
                    detail: e.params.get("detail").cloned().unwrap_or(e.code),
                },
            }
        } else {
            crate::ssh::tunnel::TunnelState::Opening
        };
        state.tunnel_states.set(&t.id, t.state.clone());
    }
    emit_session_tunnels(app, id, &tunnels);
}

/// Sobe um Cano com os dois avisos que alimentam a máquina (`session::cano`):
/// o marco de login e a saída com o desfecho.
#[allow(clippy::too_many_arguments)]
fn spawn_cano(
    app: &AppHandle,
    sessions: &SharedSessionManager,
    pty_pool: &SharedPtyPool,
    id: SessionId,
    host_id: String,
    alias: &str,
    cols: u16,
    rows: u16,
    lifecycle: Option<session::cano::CanoLifecycle>,
    plan: crate::ssh::IntegrationPlan,
) -> Result<Session, crate::pty::PtyError> {
    let login_app = app.clone();
    let exit_app = app.clone();
    let home = crate::ssh::home_dir();
    let session = sessions.spawn_ssh(
        app.clone(),
        pty_pool,
        id,
        host_id,
        alias,
        home.as_deref(),
        cols,
        rows,
        lifecycle,
        plan,
        move |id| cano_logged_in(&login_app, id),
        move |id, outcome| cano_exited(&exit_app, id, outcome),
    )?;
    emit_integration(app, id);
    Ok(session)
}

/// O evento `ssh://integration/<sessão>`: é o que a tela renderiza na linha de
/// explicação do pane. Sai do que FICOU gravado, não do que foi pedido — a
/// regra 12 pode ter trocado a decisão por "sessão de antes".
fn emit_integration(app: &AppHandle, id: SessionId) {
    let state = app.state::<AppState>();
    let decidido = state
        .store
        .session_integration(id)
        .ok()
        .flatten()
        .map(|plano| plano.integration)
        .unwrap_or_else(|| {
            crate::ssh::Integration::plain(crate::ssh::IntegrationReason::FromBefore, None)
        });
    let _ = app.emit(&format!("ssh://integration/{id}"), decidido);
}

/// O plano de integração de um Host: a chave dele, e o que o canal próprio
/// conseguiu apurar do servidor — shell (regra 8) e tmux (regra 13), na mesma
/// ida.
///
/// Com a chave desligada nem se pergunta — a resposta não mudaria a decisão, e
/// o probe custa uma conexão. O preço é a persistência ficar `Unknown` ali, que
/// é o que o core de fato sabe: ninguém perguntou.
fn integration_plan(state: &AppState, host: &crate::ssh::Host) -> crate::ssh::IntegrationPlan {
    if !host.integration_enabled {
        return crate::ssh::IntegrationPlan::decide(
            false,
            crate::ssh::remote_rc::RemoteShell::Unsupported("desconhecido".into()),
            crate::ssh::Persistence::Unknown,
        );
    }
    let plan = match state.host_queries.get(&host.id, &host.alias).host_probe() {
        Ok(probe) => {
            crate::diag!("ssh", "{}: sonda do host {probe:?}", host.alias);
            crate::ssh::IntegrationPlan::from_probe(true, probe)
        }
        // Nem houve canal: o motivo é a conexão, não o shell.
        Err(e) => {
            crate::diag!("ssh", "{}: sonda do host falhou: {e:?}", host.alias);
            crate::ssh::IntegrationPlan::unreachable()
        }
    };
    crate::diag!("ssh", "{}: plano de integração {plan:?}", host.alias);
    plan
}

/// Primeira conexão de uma sessão nova (criar sessão, abrir grupo).
fn open_ssh_session(
    app: &AppHandle,
    state: &State<'_, AppState>,
    host: &crate::ssh::Host,
    cols: u16,
    rows: u16,
) -> Result<Session, String> {
    crate::diag!(
        "ssh",
        "{}: abrindo sessão host_id={} integração={}",
        host.alias,
        host.id,
        host.integration_enabled
    );
    let login_app = app.clone();
    let exit_app = app.clone();
    let home = crate::ssh::home_dir();
    let session = state
        .sessions
        .create_ssh_session(
            app.clone(),
            &state.pty_pool,
            host.id.clone(),
            &host.alias,
            home.as_deref(),
            cols,
            rows,
            integration_plan(state, host),
            move |id| cano_logged_in(&login_app, id),
            move |id, outcome| cano_exited(&exit_app, id, outcome),
        )
        .map_err(|e| {
            crate::diag!("ssh", "{}: create_ssh_session falhou: {e}", host.alias);
            e.to_string()
        })?;
    emit_integration(app, session.id);
    gc_host(state, &host.alias);
    Ok(session)
}

fn cano_logged_in(app: &AppHandle, id: SessionId) {
    crate::diag!("ssh", "sessão {id}: login confirmado");
    let state = app.state::<AppState>();
    state.sessions.cano_logged_in(app, id, chrono::Utc::now());
    // Túnel de sessão pede o master, e o master só existe depois do login.
    if let Some((_, alias, _)) = ssh_target(&state, id) {
        let app = app.clone();
        std::thread::spawn(move || restore_session_tunnels(&app, id, &alias));
    }
    // Regra 20: os nomes do servidor, uma vez por conexão, pelo canal próprio —
    // em thread, porque nada disso pode segurar o login.
    let app = app.clone();
    std::thread::spawn(move || {
        load_remote_command_names(&app, id);
        emit_remote_chips(&app, id);
    });
}

/// Os nomes de comando do servidor entram na completação daquela sessão.
///
/// Sem canal (Windows, Host de senha sem master) a lista fica **vazia**, e
/// vazia é o certo: a alternativa seria sugerir os binários da máquina local
/// numa sessão que roda no servidor (regra 25).
///
/// Vazia não conta como lida: o próximo prompt pergunta de novo, e uma falha
/// passageira do login não deixa a sessão sem nomes até o fim.
fn load_remote_command_names(app: &AppHandle, id: SessionId) {
    let state = app.state::<AppState>();
    let key = id.to_string();
    if !crate::completion::binary::needs_remote_names(&key) {
        return;
    }
    let Some((host_id, alias, _)) = ssh_target(&state, id) else {
        return;
    };
    let names = state
        .host_queries
        .get(&host_id, &alias)
        .command_names()
        .map(|n| n.as_ref().clone())
        .unwrap_or_default();
    crate::completion::binary::set_remote_names(&key, names);
}

/// Os chips daquela sessão SSH, vindos do servidor (regra 23).
///
/// Recusado pelo teto de 2 s (regra 24) não vira evento: o chip continua com o
/// que já mostrava, que é mais honesto do que piscar um valor velho.
fn emit_remote_chips(app: &AppHandle, id: SessionId) {
    let state = app.state::<AppState>();
    let Some((host_id, alias, name)) = ssh_target(&state, id) else {
        return;
    };
    if let Some(chips) = state
        .host_queries
        .get(&host_id, &alias)
        .session_chips(id, &name)
    {
        let _ = app.emit(&format!("session://chips/{id}"), chips);
    }
}

fn cano_exited(app: &AppHandle, id: SessionId, outcome: session::cano::CanoOutcome) {
    // Nunca o `tail`: é saída de terminal.
    crate::diag!(
        "ssh",
        "sessão {id}: ssh saiu, {}",
        match &outcome {
            session::cano::CanoOutcome::LoggedIn => "depois do login".to_string(),
            session::cano::CanoOutcome::NotLoggedIn { tail } =>
                format!("sem login ({} bytes de saída, não gravados)", tail.len()),
        }
    );
    let state = app.state::<AppState>();
    if state.sessions.get(id).is_none() {
        return;
    }
    teardown_agent_session(app, &state, id);
    let decision = state
        .sessions
        .cano(app, id, |c| c.exited(&outcome, chrono::Utc::now()));
    run_cano_decision(app.clone(), id, decision);
}

/// As portas do condutor do Cano (`session::cano::conduct`) sobre o app real.
#[derive(Clone)]
struct AppCanoPorts(AppHandle);

impl session::cano::CanoPorts for AppCanoPorts {
    /// `(host_id, alias, nome da SSH Session)`.
    type Target = (String, String, String);

    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now()
    }

    fn target(&self, id: SessionId) -> Option<Self::Target> {
        ssh_target(&self.0.state::<AppState>(), id)
    }

    fn apply(
        &self,
        id: SessionId,
        event: impl FnOnce(&mut session::cano::CanoLifecycle) -> session::cano::CanoDecision,
    ) -> session::cano::CanoDecision {
        self.0.state::<AppState>().sessions.cano(&self.0, id, event)
    }

    fn probe(&self, (_, alias, name): &Self::Target) -> crate::ssh::tmux::Probe {
        // Sem master, Host de senha ou de chave trancada não autentica em
        // `BatchMode`: "não sei", sem gastar uma recusa no servidor.
        if crate::ssh::command::require_session_if_password(alias).is_err() {
            return crate::ssh::tmux::Probe::Unknown;
        }
        let verdict = crate::ssh::tmux::probe(alias, name);
        if verdict == crate::ssh::tmux::Probe::NoTmux {
            eprintln!("{alias}: host sem tmux — sessão sem persistência");
        }
        verdict
    }

    fn background(&self, job: session::cano::Job) {
        std::thread::spawn(job);
    }

    fn after(&self, delay: std::time::Duration, job: session::cano::Job) {
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            job();
        });
    }

    fn respawn(&self, id: SessionId, (host_id, alias, _): Self::Target) -> Result<(), String> {
        let state = self.0.state::<AppState>();
        // Religar não redecide nada: o plano gravado da sessão é quem manda
        // (`plan_for`), e o shell vem dele.
        let plan = crate::ssh::IntegrationPlan::undetected();
        spawn_cano(
            &self.0,
            &state.sessions,
            &state.pty_pool,
            id,
            host_id,
            &alias,
            100,
            30,
            None,
            plan,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    fn dispose(&self, id: SessionId) {
        let state = self.0.state::<AppState>();
        state.sessions.dispose(&state.pty_pool, id);
        let _ = state.layout.session_disposed(id);
        emit_layout(&self.0, &state);
    }
}

fn run_cano_decision(app: AppHandle, id: SessionId, decision: session::cano::CanoDecision) {
    session::cano::conduct(&AppCanoPorts(app), id, decision);
}

#[derive(Clone, serde::Serialize)]
struct SetupResultPayload {
    session_id: SessionId,
    branch: String,
    ok: bool,
    /// Código de saída na falha; `None` no sucesso ou quando o `sh` nem rodou.
    code: Option<i32>,
    /// Saída já redigida (`worktree::run_setup`); na falha, só o fim dela.
    log: String,
}

/// Roda o `.tyba/setup.sh` do worktree em background quando (e só quando)
/// o usuário consentiu com o hash atual do script. Nunca bloqueia a criação.
fn run_setup_if_consented(app: &AppHandle, state: &AppState, session: &Session) {
    let Some(wt) = &session.worktree else { return };
    let Some(script) = worktree::setup_script(&wt.path) else {
        return;
    };
    let repo_key = repo::canonicalize_or(session.repo_root.as_deref().unwrap_or(&wt.path))
        .to_string_lossy()
        .into_owned();
    let allowed = state
        .store
        .setup_consent(&repo_key, &script.hash)
        .ok()
        .flatten();
    if allowed != Some(true) {
        return;
    }
    let app = app.clone();
    let path = wt.path.clone();
    let env = worktree::setup_env(&path);
    let session_id = session.id;
    let branch = wt.branch.clone();
    std::thread::Builder::new()
        .name("worktree-setup".into())
        .spawn(move || {
            let (ok, code, log) = match worktree::run_setup(&path, &script, &env) {
                Ok(log) => (true, None, log),
                Err(e) => (false, e.code, e.log),
            };
            // Um evento só, com o id no payload: o setup pode terminar antes
            // de o front assinar um evento por sessão, e aí o resultado sumia.
            let _ = app.emit(
                "worktree://setup",
                SetupResultPayload {
                    session_id,
                    branch,
                    ok,
                    code,
                    log,
                },
            );
        })
        .ok();
}

fn teardown_agent_session(app: &AppHandle, state: &AppState, id: SessionId) {
    state.hook_servers.shutdown(id);
    state.subagents.remove_session(app, id);
    for request in state.approvals.expire_session(app, id) {
        agent::session::record_history(
            &state.store,
            request.session_id,
            request.command,
            request.cwd,
            request.risk,
            "expired",
            request.requested_at_ms,
        );
    }
    // Pedido do plugin (claude cru) ainda aberto: fecha sem veredito e tira
    // a marca do pane — o plugin não sabe se foi aprovado.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(Some((row, key))) = agent::claude_plugin::take_plugin_ask(id) {
        if agent::session::settle_plugin_inferred(&state.store, id, &key) {
            notifications::record(app, |n| n.native_prompt_settled(row));
        }
    }
    // Prompt nativo do Claude ainda aberto quando a sessão acaba: a chamada
    // não rodou. Fecha como negado (deduzido) em vez de deixar `pending` para
    // sempre, fora de toda contagem.
    let _ = state
        .store
        .deny_pending_inferred_for_session(&id.to_string(), approvals::now_ms());
    notifications::record(app, |n| n.native_prompts_denied(id));
}

/// Reabre no boot as sessões que morreram com o app anterior, conforme a pref de
/// startup. Devolve o mapa `sessão morta -> sessão nova` para o layout reapontar
/// os panes: sem isso o pane guarda um id que não existe mais e a tab abre vazia.
///
fn hosts_alias(store: &Arc<session::store::Store>, host_id: &str) -> Option<String> {
    store
        .load_hosts()
        .ok()?
        .iter()
        .find(|h| h.id == host_id)
        .map(|h| h.alias.clone())
}

/// Só shell é reaberto. Um agente não é um processo idempotente: religá-lo sozinho
/// no boot faria um agente começar a agir sem ninguém ter pedido — a sessão volta
/// morta, e o dono decide.
///
/// O que o dono decide, hoje, tem nome: o pane restaurado mostra um convite de
/// retomar a conversa nativa do agente (ver [`resume_agent_session`]), e ela só
/// sobe no clique. Isto aqui continua não religando nada.
///
/// O cwd de cada sessão passa por [`session::cwd::reopen_policy`] antes de
/// qualquer syscall daqui: caminho em volume que pode não estar montado não é
/// reaberto, e pasta protegida pelo TCC é reaberta sem o `is_dir()` desta
/// função. **É a política do chamador barato**: adiar à toa aqui custa uma aba
/// que não volta, e é por isso que `/mnt/c` do WSL passa. Quem paga a thread de
/// todo mundo pergunta a `may_hang_shared_thread` — ver `touchable_worktrees`.
/// O segundo caso **não** evita o diálogo de permissão do macOS — o
/// `resolve_cwd` do spawn stata o mesmo caminho poucas linhas depois, e o shell
/// ainda faz `chdir` para lá. O módulo explica o que cada variante compra.
fn resume_startup(
    app: &AppHandle,
    store: &Arc<session::store::Store>,
    sessions: &SharedSessionManager,
    pty_pool: &SharedPtyPool,
    alive: &std::collections::HashSet<SessionId>,
) -> std::collections::HashMap<SessionId, SessionId> {
    let mode = session::StartupMode::parse(
        store
            .get_setting(session::STARTUP_PREF_KEY)
            .ok()
            .flatten()
            .as_deref(),
    );
    let mut remap = std::collections::HashMap::new();
    let dead = sessions.dead_sessions();
    // Resolvido uma vez: a classificação é pura, e ler o env por sessão não
    // acrescentaria nada.
    let home = session::cwd::home();

    let mut reattach = sessions.boot_ssh(mode, chrono::Utc::now());
    // D4: o PTY ainda vive no daemon — a sessão não morreu, e volta pelo
    // `reattach_alive` com o mesmo id, seja qual for a preferência.
    let dead = dead
        .into_iter()
        .filter(|s| sessions.get(s.id).is_some() && !alive.contains(&s.id))
        .collect::<Vec<_>>();

    if mode == session::StartupMode::Fresh {
        for s in dead {
            if !s.kind.forgettable_on_fresh() {
                continue;
            }
            sessions.forget(s.id);
        }
        return remap;
    }
    if mode == session::StartupMode::KeepLayout {
        return remap;
    }

    for old in dead {
        if let SessionKind::Ssh { host_id } = &old.kind {
            let Some(lifecycle) = reattach.remove(&old.id) else {
                continue;
            };
            let Some(alias) = hosts_alias(store, host_id) else {
                continue;
            };
            if let Err(e) = spawn_cano(
                app,
                sessions,
                pty_pool,
                old.id,
                host_id.clone(),
                &alias,
                100,
                30,
                Some(lifecycle),
                crate::ssh::IntegrationPlan::undetected(),
            ) {
                eprintln!("reattach da sessão {}: {e}", old.id);
            }
            continue;
        }
        if !matches!(old.kind, SessionKind::Shell) {
            continue;
        }
        let Some(cwd) = old.cwd.clone() else {
            continue;
        };
        // Este `stat` era o congelamento da abertura enquanto o boot rodava na
        // main thread; hoje o que ele ainda pode fazer é pendurar a thread de
        // boot num volume de rede morto, sem diálogo e sem timeout. Leia
        // `session::cwd` antes de "consertar" isto de volta para um `is_dir()`
        // incondicional.
        match session::cwd::reopen_policy(&cwd, home.as_deref()) {
            session::cwd::ReopenPolicy::Checked if !cwd.is_dir() => continue,
            session::cwd::ReopenPolicy::Skip => {
                eprintln!(
                    "[tyba] sessão {} volta parada: {} está em volume que pode não estar montado",
                    old.id,
                    cwd.display()
                );
                continue;
            }
            _ => {}
        }
        let handle = app.clone();
        let reopened_in = cwd.clone();
        let opts = CreateSessionOpts {
            kind: SessionKind::Shell,
            title: Some(old.title.clone()),
            cwd: Some(cwd),
            cols: 100,
            rows: 30,
            worktree_task: None,
            attach_existing: false,
            shell: None,
            inherit_cwd_from: None,
            initial_prompt: None,
            agent_model: None,
            agent_command: None,
            prepared_worktree: None,
            account_profile: None,
            // A sessão restaurada mantém o modo de perfil: Manual, a escolha;
            // Automático, o da pasta em que ela reabre.
            profile_mode: Some(session::inherited_mode(Some(&old))),
        };
        match sessions.create_shell_session(app.clone(), pty_pool, opts, move |id| {
            session_exited(&handle, id)
        }) {
            Ok(fresh) => {
                // A conversa do claude que rodava neste shell atravessa o
                // restart junto com o cwd — `forget` apaga a linha antiga.
                if let Some(conversation) = &old.agent_conversation_id {
                    sessions.set_agent_conversation_id(
                        app,
                        fresh.id,
                        conversation,
                        old.agent_conversation_cwd.as_deref(),
                    );
                    // E o pane oferece retomá-la, se o `claude --resume` a
                    // acharia — na pasta em que ela rodava ou na que o shell
                    // reabriu (item 3 do claude-monitor). Só oferece: nada
                    // roda sem clique.
                    let on_disk = home.as_deref().is_some_and(|home| {
                        agent::claude_resume_dir(
                            home,
                            &account_profile::claude_dir(old.profile.as_ref(), home)
                                .join("projects"),
                            old.agent_conversation_cwd.as_deref(),
                            Some(&reopened_in),
                            conversation,
                        )
                        .is_some()
                    });
                    if cfg!(unix) && on_disk {
                        sessions.offer_shell_resume(app, fresh.id);
                    }
                }
                remap.insert(old.id, fresh.id);
                sessions.forget(old.id);
            }
            Err(e) => {
                eprintln!("reopen da sessão {}: {e}", old.id);
            }
        }
    }
    remap
}

/// O que o boot faz com cada PTY vivo no daemon.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Default, PartialEq)]
struct BootPtys {
    /// Abas da grade a religar (D4): o banco as conhece e nenhum outro app
    /// está ligado a elas.
    grid: Vec<daemon::protocol::PtyInfo>,
    /// Toda aba da grade viva lá, religável ou de outra instância: nenhuma é
    /// tratada como morta (reaberta do zero, checkpoint drenado).
    grid_alive: std::collections::HashSet<SessionId>,
    /// Destas, as ligadas a outro app (outra instância da mesma versão).
    grid_attached: std::collections::HashSet<SessionId>,
    /// As do Orbit (D5: fora do banco, nascidas com varredura), vivas ou que
    /// saíram com o app fechado → se outro app está ligado a ela. Quem decide
    /// é o [`orbit::run::Runs::restore`].
    orbit: std::collections::HashMap<String, bool>,
    /// Abas da grade que saíram (com o app fechado, ou com ele aberto e o ⌘Q
    /// antes de fechar a aba) e que ninguém religa: o boot as tira da tabela
    /// do daemon (D6) — senão a entrada fica para sempre e o daemon nunca
    /// sai sozinho. A ligada a outro app é da outra instância.
    grid_gone: Vec<SessionId>,
    /// PTYs da grade (sem varredura) que o banco não conhece e que nenhum
    /// app segura: de um app que caiu antes de gravar a sessão, ou de uma
    /// aba fechada cujo kill não chegou ao daemon (D6). Ninguém os religa e,
    /// vivos, segurariam o daemon para sempre.
    grid_orphans: Vec<SessionId>,
}

/// A sessão do banco é da grade do daemon local? A de host (R2) nunca é,
/// mesmo quando o host é esta máquina e o id aparece na lista do daemon
/// daqui (no macOS o remoto usa o mesmo socket): quem a religa é o
/// `boot_remote`, e nada do boot local (religar, esquecer, matar) a toca.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn local_grid_knows(kind: Option<&SessionKind>) -> bool {
    kind.is_some_and(|k| !matches!(k, SessionKind::Remote { .. }))
}

/// Separa a lista do daemon (v6). A ligada a outro app é de outra instância
/// viva (TYBA Dev de uso e build de teste da mesma versão do app, no mesmo
/// daemon e banco): o boot não a religa (roubaria a tela e o `hook.sock`)
/// nem a mata.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sort_boot_ptys(
    listed: Vec<daemon::protocol::PtyInfo>,
    known: impl Fn(SessionId) -> bool,
) -> BootPtys {
    let mut out = BootPtys::default();
    for info in listed {
        // A do Orbit que saiu com o app fechado religa para o nó fechar
        // pela saída (o `.exit`, o fim do turno); a da grade é aba morta.
        if known(info.id) && info.exited.is_some() {
            if !info.attached {
                out.grid_gone.push(info.id);
            }
            continue;
        }
        if known(info.id) {
            out.grid_alive.insert(info.id);
            if info.attached {
                out.grid_attached.insert(info.id);
            } else {
                out.grid.push(info);
            }
        } else if info.sweep != daemon::protocol::Sweep::Never {
            out.orbit.insert(info.id.to_string(), info.attached);
        } else if !info.attached && info.meta.is_some() {
            out.grid_orphans.push(info.id);
        }
        // Sem `meta`: não nasceu de um pane desta máquina (todo spawn da
        // grade leva o `TYBA_PANE_TOKEN`). É a sessão que um TYBA de outra
        // máquina abriu neste daemon pelo SSH (R2, decisão 4 do R1; o spawn
        // remoto nunca leva `meta`): não está no banco daqui e não é órfã —
        // quem a encerra é a aba de lá ou o "Remover do servidor" (bloco 6).
    }
    out
}

/// As abas da grade que o boot não dá por mortas (não reabre, não esquece,
/// não drena o checkpoint).
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Default, PartialEq)]
struct BootKeep {
    /// Vivas num daemon de versão anterior que o dono pode encerrar: ficam
    /// marcadas "rodando numa versão anterior" (D6).
    previous_tabs: std::collections::HashSet<SessionId>,
    /// Não reabrem nem saem do banco: as vivas neste daemon
    /// ([`BootPtys::grid_alive`]), as da versão anterior e as `held` de outro
    /// daemon (ligadas a outro app, ou de uma versão mais nova). Reabrir a
    /// `held` esquecia a sessão, e o app dono a mataria depois como órfã.
    kept_tabs: std::collections::HashSet<SessionId>,
    /// O checkpoint destas fica: é de quem segue com a sessão (este app, ao
    /// religar, ou o outro app que a segura).
    spared_checkpoints: std::collections::HashSet<SessionId>,
    /// Abertas em outro TYBA: ligadas a outro app neste daemon, ou `held`
    /// noutro. A aba mostra "segue aberta em outro TYBA" e não reabre, não
    /// retoma nem fecha aqui ([`session::SessionManager::is_elsewhere`]).
    elsewhere_tabs: std::collections::HashSet<SessionId>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn boot_keep(
    grid_alive: &std::collections::HashSet<SessionId>,
    grid_attached: &std::collections::HashSet<SessionId>,
    previous: &[daemon::previous::Previous],
    known: impl Fn(SessionId) -> bool,
) -> BootKeep {
    let previous_tabs: std::collections::HashSet<SessionId> = previous
        .iter()
        .flat_map(|p| p.alive.iter().copied())
        .filter(|id| known(*id))
        .collect();
    let held: std::collections::HashSet<SessionId> = previous
        .iter()
        .flat_map(|p| p.held.iter().copied())
        .filter(|id| known(*id))
        .collect();
    let kept_tabs = grid_alive
        .iter()
        .chain(&previous_tabs)
        .chain(&held)
        .copied()
        .collect();
    BootKeep {
        previous_tabs,
        kept_tabs,
        spared_checkpoints: grid_alive.union(&held).copied().collect(),
        elsewhere_tabs: grid_attached.union(&held).copied().collect(),
    }
}

/// D6: tira da tabela do daemon as abas da grade que saíram e que o boot
/// não religa (ver [`BootPtys::grid_gone`]). O processo já saiu: o `Kill`
/// só esquece a entrada (o daemon não sinaliza pid já colhido).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn forget_gone_tabs(pty_pool: &pty::PtyPool, gone: &[SessionId]) {
    for id in gone {
        if let Err(e) = pty_pool.kill_unclaimed(*id) {
            eprintln!("tyba: aba {id} que saiu não saiu do daemon ({e})");
        }
    }
}

/// D6: mata pelo daemon os PTYs da grade sem dono ([`BootPtys::grid_orphans`]).
/// Depois esquece da marca de não gravadas o que o daemon não tem mais (só
/// com a lista dele na mão: sem ela, a marca fica como está).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn kill_orphan_ptys(
    pty_pool: &pty::PtyPool,
    store: &session::store::Store,
    orphans: &[SessionId],
    listed: Option<std::collections::HashSet<SessionId>>,
    sessions_read: bool,
) {
    let unsaved = store.unsaved();
    let trusted = OrphanTrust::of_boot(store, sessions_read);
    let doomed = if orphans.is_empty() {
        Vec::new()
    } else {
        orphans_to_kill(orphans, trusted, unsaved.as_ref(), || {
            daemon::previous::another_instance()
        })
    };
    for id in doomed {
        if let Err(e) = pty_pool.kill_unclaimed(id) {
            eprintln!("tyba: PTY {id} sem dono não morreu no daemon ({e})");
        }
    }
    if let Some(listed) = listed {
        store.keep_unsaved(&listed);
    }
}

/// Se o banco deste boot vale para dizer "ninguém conhece este PTY".
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy)]
struct OrphanTrust {
    /// `sessions.restore()` leu o banco.
    sessions_read: bool,
    /// O banco é o do disco, não o de memória da queda do `open_store`.
    on_disk: bool,
    /// Sem `TYBA_DATA_DIR`: o banco é o padrão do perfil. Uma instância com
    /// pasta de dados própria divide o daemon (o socket é por perfil) mas
    /// não conhece as abas do banco padrão.
    default_data_dir: bool,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl OrphanTrust {
    fn of_boot(store: &session::store::Store, sessions_read: bool) -> Self {
        Self {
            sessions_read,
            on_disk: store.is_on_disk(),
            default_data_dir: std::env::var_os("TYBA_DATA_DIR").is_none(),
        }
    }

    /// As três valem. É também a régua do boot para gravar no registro de
    /// sessões do daemon ([`attach_sessions_registry`]).
    fn holds(self) -> bool {
        self.sessions_read && self.on_disk && self.default_data_dir
    }
}

/// Quais órfãos morrem. Nenhum se o banco não vale ([`OrphanTrust`]), se a
/// marca de não gravadas não dá para ler, ou se outra instância do TYBA
/// roda (a sessão que ela acabou de abrir pode não estar no banco que este
/// boot leu). A sessão que alguma execução não conseguiu gravar não morre.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn orphans_to_kill(
    orphans: &[SessionId],
    trust: OrphanTrust,
    unsaved: Option<&std::collections::HashSet<SessionId>>,
    another_instance: impl FnOnce() -> bool,
) -> Vec<SessionId> {
    let Some(unsaved) = unsaved else {
        return Vec::new();
    };
    if !trust.holds() || another_instance() {
        return Vec::new();
    }
    orphans
        .iter()
        .copied()
        .filter(|id| !unsaved.contains(id))
        .collect()
}

/// D4: religa cada sessão cujo PTY seguiu vivo no daemon, no mesmo id. Falhou
/// o `attach`: a aba fica como as mortas de antes, sem processo (nem respawn),
/// e o checkpoint dela vai pelo dreno de sempre — bloco "sem fim".
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn reattach_alive(
    app: &AppHandle,
    store: &session::store::Store,
    sessions: &SharedSessionManager,
    pty_pool: &SharedPtyPool,
    alive: &[daemon::protocol::PtyInfo],
) {
    // D5: o retrato dos processos sai antes do laço (os do daemon já estão
    // vivos), e o socket de hooks de cada sessão religa logo depois DELA —
    // não no fim de todas —, para o hook que chegar no meio achar ouvinte.
    // Antes do `reattach_session` não dá: o `register_spawned` dele põe o
    // status em `Running` por cima do que um hook já tivesse dito.
    let hooks = (!alive.is_empty())
        .then(|| app.try_state::<AppState>())
        .flatten()
        .map(|state| {
            let ctx = agent::session::AgentSessionCtx {
                app: app.clone(),
                sessions: Arc::clone(&state.sessions),
                pty_pool: Arc::clone(&state.pty_pool),
                approvals: Arc::clone(&state.approvals),
                store: Arc::clone(&state.store),
                servers: Arc::clone(&state.hook_servers),
                subagents: Arc::clone(&state.subagents),
            };
            (ctx, agent::process_probe::snapshot())
        });
    for info in alive {
        let handle = app.clone();
        match sessions.reattach_session(app.clone(), pty_pool, info, move |id| {
            session_exited(&handle, id)
        }) {
            Ok(session) => {
                if let Some((ctx, rows)) = &hooks {
                    if let Err(e) = agent::session::rebind_hooks(ctx, &session, info.pid, rows) {
                        eprintln!(
                            "[tyba] sessão {}: hooks do agente não religaram ({e})",
                            info.id
                        );
                    }
                }
            }
            Err(e) => {
                eprintln!("[tyba] sessão {} não religou ao daemon: {e}", info.id);
                let failed = info.id.to_string();
                let _ = store.drain_checkpoints_where(|id| id == failed);
            }
        }
    }
}

/// `async` de propósito: comando síncrono roda na **main thread**, e este aqui
/// espera o boot terminar. O splash do front desiste em 4 s, então a janela fica
/// clicável enquanto a thread de boot ainda pode estar carregando — um ⌘T nessa
/// fresta congelaria a main thread, e com ela o webview, por até [`BOOT_WAIT`].
/// Nada abaixo precisa da main thread: menu e janela ficam no `setup()`.
#[tauri::command]
async fn create_session(
    app: AppHandle,
    state: State<'_, AppState>,
    opts: CreateSessionOpts,
) -> Result<Session, String> {
    crate::diag!(
        "session",
        "create_session kind={:?} attach_existing={} cwd={:?} size={}x{}",
        opts.kind,
        opts.attach_existing,
        opts.cwd,
        opts.cols,
        opts.rows
    );
    let result = create_session_inner(app, state, opts).await;
    match &result {
        Ok(s) => crate::diag!("session", "create_session ok id={}", s.id),
        Err(e) => crate::diag!("session", "create_session falhou: {e}"),
    }
    result
}

async fn create_session_inner(
    app: AppHandle,
    state: State<'_, AppState>,
    opts: CreateSessionOpts,
) -> Result<Session, String> {
    // Leitura devolve "carregando"; escrita espera. Criar sessão antes do boot
    // terminar seria criá-la para o `load_remapped` da thread de boot passar por
    // cima logo em seguida — o pane nasceria apontando para o nada.
    //
    // O resultado é descartado pelo mesmo motivo que o teto existe: passado ele,
    // agimos com estado incompleto em vez de pendurar o clique. Aqui isso é
    // aceitável porque a sessão nova não se decide a partir do que já estava
    // salvo — ao contrário do `apply_launch_config`, que precisa do layout lido
    // para não duplicar workspace.
    let _ = wait_for_boot(Arc::clone(&state.boot)).await;

    // A pasta que o usuário escolheu, para as recentes da tela inicial. Fora
    // o split (herda o cwd vivo, que é `cd` e não escolha) e o agente anexado
    // a um worktree que o próprio TYBA criou (review, conflitos).
    let recent = opts
        .inherit_cwd_from
        .is_none()
        .then(|| (opts.kind.clone(), opts.cwd.clone()));

    // O modo de perfil vem do webview: perfil fixo tem de existir.
    if let Some(mode) = &opts.profile_mode {
        state
            .sessions
            .check_profile_mode(mode)
            .map_err(|e| e.json())?;
    }

    let handle = app.clone();
    let session = match &opts.kind {
        SessionKind::Agent { .. } => {
            let ctx = agent::session::AgentSessionCtx {
                app: app.clone(),
                sessions: Arc::clone(&state.sessions),
                pty_pool: Arc::clone(&state.pty_pool),
                approvals: Arc::clone(&state.approvals),
                store: Arc::clone(&state.store),
                servers: Arc::clone(&state.hook_servers),
                subagents: Arc::clone(&state.subagents),
            };
            let spawn = if opts.attach_existing {
                agent::session::attach_agent_session
            } else {
                agent::session::create_agent_session
            };
            spawn(&ctx, opts, move |id| session_exited(&handle, id))?
        }
        SessionKind::Shell => {
            let mut opts = opts;
            let source_cwd = opts
                .inherit_cwd_from
                .and_then(|src| session_foreground_cwd(&state, src));
            opts.cwd = inherited_shell_cwd(opts.cwd.take(), source_cwd);
            state
                .sessions
                .create_shell_session(app.clone(), &state.pty_pool, opts, move |id| {
                    session_exited(&handle, id)
                })
                .map_err(|e| e.to_string())?
        }
        // Container nasce pelo painel de Docker (open_container_tab), e a
        // sessão no daemon de um host pelo `remote_session_create`.
        SessionKind::Container { .. } | SessionKind::Remote { .. } => {
            return Err(crate::error::AppError::new("session.kind_unsupported").json())
        }
        SessionKind::Ssh { host_id } => {
            let host = state
                .store
                .load_hosts()
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|h| &h.id == host_id)
                .ok_or_else(|| {
                    crate::error::AppError::new("ssh.host_not_found")
                        .with("id", host_id.clone())
                        .json()
                })?;
            open_ssh_session(&app, &state, &host, opts.cols, opts.rows)?
        }
    };
    run_setup_if_consented(&app, &state, &session);
    if let Some((kind, cwd)) = recent {
        state.sessions.remember_recent_folder(&kind, cwd.as_deref());
    }
    Ok(session)
}

/// As pastas locais abertas por último, para a tela inicial. `async` porque
/// confere cada pasta no disco, e isso não pode segurar a main thread.
#[tauri::command]
async fn list_recent_folders(
    state: State<'_, AppState>,
) -> Result<Vec<session::store::RecentFolder>, String> {
    state.store.list_recent_folders().map_err(|e| e.to_string())
}

// --- Perfis de conta ([`account_profile`]) -----------------------------------

fn profile_home() -> Result<std::path::PathBuf, crate::error::AppError> {
    session::cwd::home().ok_or_else(|| crate::error::AppError::new("account_profile.no_home"))
}

fn load_profile(
    state: &State<'_, AppState>,
    id: &str,
) -> Result<account_profile::AccountProfile, crate::error::AppError> {
    state
        .store
        .load_account_profiles()
        .map_err(store_err)?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| crate::error::AppError::new("account_profile.not_found").with("id", id))
}

fn notify_account_profiles_changed(app: &AppHandle) {
    // Os shells que seguem o `cd` refazem a pergunta no próximo prompt.
    if let Some(file) = app.state::<AppState>().sessions.gen_file() {
        if let Err(e) = account_profile::follow::bump_gen(file) {
            eprintln!("[tyba] geração dos perfis não subiu ({e})");
        }
    }
    // O perfil novo ou editado já preparado: o gancho só lê o cache.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(follow) = app.try_state::<Arc<account_profile::follow::ProfileFollow>>() {
        let follow = Arc::clone(&follow);
        std::thread::spawn(move || follow.warm());
    }
    let _ = app.emit(account_profile::EVENT_CHANGED, ());
}

/// O lado do core do gancho que segue o `cd`
/// ([`account_profile::follow::FollowHost`]): o pane do token, se o peer
/// descende do líder dele, e os perfis do banco.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct CoreFollowHost {
    sessions: SharedSessionManager,
    pool: SharedPtyPool,
    store: Arc<Store>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl account_profile::follow::FollowHost for CoreFollowHost {
    fn session_for_token(
        &self,
        token: &str,
        peer_pid: u32,
    ) -> Option<account_profile::follow::FollowSession> {
        self.sessions.follow_session(
            token,
            peer_pid,
            |id| self.pool.leader_pid(id),
            repo::process_parent,
        )
    }

    fn profiles(&self) -> Vec<account_profile::AccountProfile> {
        self.store.load_account_profiles().unwrap_or_default()
    }
}

#[tauri::command]
async fn list_account_profiles(
    state: State<'_, AppState>,
) -> Result<Vec<account_profile::AccountProfileView>, crate::error::AppError> {
    Ok(state
        .store
        .load_account_profiles()
        .map_err(store_err)?
        .iter()
        .map(account_profile::AccountProfileView::of)
        .collect())
}

/// Sem `id` cria; com `id` atualiza. Grava e regrava a pasta do perfil
/// (`gitconfig`, `ssh_config`). Sessão aberta não muda.
#[tauri::command]
async fn save_account_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    input: account_profile::AccountProfileInput,
) -> Result<account_profile::AccountProfileView, crate::error::AppError> {
    let home = profile_home()?;
    let existing = state.store.load_account_profiles().map_err(store_err)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let created = input.id.is_none();
    let profile = account_profile::build(input, &existing, &home)?;
    state
        .store
        .upsert_account_profile(&profile, approvals::now_ms() as i64)
        .map_err(store_err)?;
    notify_account_profiles_changed(&app);
    account_profile::gitconfig::write_files(&profile, &home).map_err(|e| {
        crate::error::AppError::new("account_profile.files_failed").with("detail", e.to_string())
    })?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if created {
        seed_profile_claude_plugin(&app, profile.clone(), home);
    }
    Ok(account_profile::AccountProfileView::of(&profile))
}

/// Antes de apagar, sai das contas do Claude e do `gh` no env do perfil: o do
/// Claude é o que tira o item do Keychain daquela `CLAUDE_CONFIG_DIR` (o nome
/// dele é um hash).
#[tauri::command]
async fn delete_account_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), crate::error::AppError> {
    if !account_profile::valid_id(&id) {
        return Err(crate::error::AppError::new("account_profile.not_found").with("id", id));
    }
    let home = profile_home()?;
    let profile = load_profile(&state, &id)?;
    let dir = profile.dir(&home);
    let env = account_profile::command_env(&profile);
    let cwd = if dir.is_dir() {
        dir.clone()
    } else {
        home.clone()
    };
    // E do `gh`: o token dele vive no `hosts.yml` da pasta, mas o logout
    // também revoga do lado do GitHub o que ele puder.
    let _ = tauri::async_runtime::spawn_blocking(move || {
        use account_profile::accounts::{logout, Account};
        for account in [Account::Claude, Account::Gh] {
            if let Err(e) = logout(account, &env, &cwd) {
                eprintln!(
                    "tyba: perfil removido sem o logout de {}: {e}",
                    account.as_str()
                );
            }
        }
    })
    .await;
    state.store.remove_account_profile(&id).map_err(store_err)?;
    notify_account_profiles_changed(&app);
    if dir.starts_with(account_profile::profiles_root(&home)) && dir.is_dir() {
        std::fs::remove_dir_all(&dir).map_err(|e| {
            crate::error::AppError::new("account_profile.files_failed")
                .with("detail", e.to_string())
        })?;
    }
    Ok(())
}

/// O estado das contas. A saída dos CLIs nunca vai para log.
#[tauri::command]
async fn account_profile_status(
    state: State<'_, AppState>,
    id: String,
) -> Result<account_profile::accounts::AccountStatus, crate::error::AppError> {
    let home = profile_home()?;
    let profile = load_profile(&state, &id)?;
    let cwd = account_profile::gitconfig::ensure_files(&profile, &home).unwrap_or(home);
    tauri::async_runtime::spawn_blocking(move || {
        let env = account_profile::command_env(&profile);
        account_profile::accounts::status(&profile, &env, &cwd)
    })
    .await
    .map_err(|e| {
        crate::error::AppError::new("account_profile.status_failed").with("detail", e.to_string())
    })
}

/// Abre a aba de login: uma sessão Shell nova na pasta do perfil, no env
/// dele, com o login do próprio CLI digitado e enviado.
#[tauri::command]
async fn account_profile_login(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    account: account_profile::accounts::Account,
) -> Result<Session, crate::error::AppError> {
    let _ = wait_for_boot(Arc::clone(&state.boot)).await;
    let home = profile_home()?;
    let profile = load_profile(&state, &id)?;
    account_profile::gitconfig::ensure_files(&profile, &home).map_err(|e| {
        crate::error::AppError::new("account_profile.files_failed").with("detail", e.to_string())
    })?;
    let opts = CreateSessionOpts {
        kind: SessionKind::Shell,
        title: Some(format!("{} · {}", profile.name, account.as_str())),
        cwd: Some(profile.login_dir(&home)),
        cols: 100,
        rows: 30,
        worktree_task: None,
        attach_existing: false,
        shell: None,
        inherit_cwd_from: None,
        initial_prompt: None,
        agent_model: None,
        agent_command: None,
        prepared_worktree: None,
        account_profile: Some(session::ProfilePick {
            id: Some(profile.id.clone()),
            login_for: Some(account.as_str().into()),
        }),
        profile_mode: None,
    };
    let handle = app.clone();
    let session = state
        .sessions
        .create_shell_session(app.clone(), &state.pty_pool, opts, move |id| {
            session_exited(&handle, id)
        })
        .map_err(|e| {
            crate::error::AppError::new("account_profile.login_failed")
                .with("detail", e.to_string())
        })?;
    // O mesmo "rodar ao abrir" da launch config: o front espera o editor de
    // linha do shell e envia.
    let _ = app.emit(
        launch_config::EVENT_PREFILL,
        PrefillPayload {
            session_id: session.id,
            prompt: account.login_line(profile.git_access),
            submit: true,
        },
    );
    Ok(session)
}

#[tauri::command]
async fn account_profile_logout(
    state: State<'_, AppState>,
    id: String,
    account: account_profile::accounts::Account,
) -> Result<(), crate::error::AppError> {
    let home = profile_home()?;
    let profile = load_profile(&state, &id)?;
    let cwd = account_profile::gitconfig::ensure_files(&profile, &home).unwrap_or(home);
    tauri::async_runtime::spawn_blocking(move || {
        let env = account_profile::command_env(&profile);
        account_profile::accounts::logout(account, &env, &cwd)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r)
    .map_err(|detail| {
        crate::error::AppError::new("account_profile.logout_failed").with("detail", detail)
    })
}

/// A chave pública do perfil; gera com `git_access = ssh` se não houver.
#[tauri::command]
async fn account_profile_public_key(
    state: State<'_, AppState>,
    id: String,
) -> Result<Option<String>, crate::error::AppError> {
    let home = profile_home()?;
    let profile = load_profile(&state, &id)?;
    tauri::async_runtime::spawn_blocking(move || {
        account_profile::gitconfig::public_key(&profile, &home)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r)
    .map_err(|detail| {
        crate::error::AppError::new("account_profile.key_failed").with("detail", detail)
    })
}

/// O perfil de cada pasta (para o ⌘T). Aceita `~`.
#[tauri::command]
async fn resolve_account_profiles(
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<Vec<Option<account_profile::ProfileRef>>, crate::error::AppError> {
    let home = profile_home()?;
    let profiles = state.store.load_account_profiles().map_err(store_err)?;
    Ok(paths
        .iter()
        .map(|raw| {
            let path = session::expand_home(std::path::Path::new(raw));
            let folder = account_profile::resolve::folder_for(&path, None);
            account_profile::resolve::resolve(&profiles, &folder, &home).map(|p| p.to_ref())
        })
        .collect())
}

fn store_err(e: session::store::StoreError) -> crate::error::AppError {
    crate::error::AppError::new("store.failed").with("detail", e.to_string())
}

fn validate_alias(alias: &str) -> Result<(), crate::error::AppError> {
    // `-` inicial faria o alias ser interpretado como opção do `ssh`
    // (`-oProxyCommand=...` = exec local): recusado na entrada, o que protege de
    // graça os sites que passam o alias pro ssh (tmux, túneis, SFTP).
    if alias.trim().is_empty() || alias.chars().any(|c| c.is_whitespace()) || alias.starts_with('-')
    {
        return Err(
            crate::error::AppError::new("ssh.alias_invalid").with("alias", alias.to_string())
        );
    }
    Ok(())
}

fn validate_tunnels(host: &crate::ssh::Host) -> Result<(), crate::error::AppError> {
    for t in &host.tunnels {
        t.validate()?;
    }
    Ok(())
}

fn rematerialize_hosts(state: &State<'_, AppState>) -> Result<(), crate::error::AppError> {
    let hosts = state.store.load_hosts().map_err(store_err)?;
    install_hosts(crate::ssh::home_dir().as_deref(), &hosts)
}

/// Sem payload: a UI relê `list_hosts`/`list_host_groups`, e o core segue dono
/// da lista.
const EVENT_HOSTS_CHANGED: &str = "ssh://hosts-changed";

/// Chamado logo depois da gravação no banco, antes de instalar os derivados:
/// se a instalação falhar, a lista já mudou e a UI precisa reler mesmo assim.
fn notify_hosts_changed(app: &AppHandle) {
    let _ = app.emit(EVENT_HOSTS_CHANGED, ());
}

/// Derivados do banco: `tyba.conf`, `.pub` das chaves de agente e o registro
/// de Hosts de senha e de chave em arquivo que as conexões de fundo consultam.
fn install_hosts(
    home: Option<&std::path::Path>,
    hosts: &[crate::ssh::Host],
) -> Result<(), crate::error::AppError> {
    crate::ssh::command::set_password_aliases(
        hosts
            .iter()
            .filter(|h| h.auth_method == crate::ssh::AuthMethod::Password)
            .map(|h| h.alias.clone()),
    );
    crate::ssh::command::set_key_files(hosts.iter().filter_map(|h| {
        let path = h
            .identity_file
            .as_deref()
            .filter(|p| !p.trim().is_empty())?;
        // `Auto` também: a `identity_file` do próprio Host entra no bloco
        // (a do `~/.ssh/config` do dono fica fora).
        matches!(
            h.auth_method,
            crate::ssh::AuthMethod::File | crate::ssh::AuthMethod::Auto
        )
        .then(|| (h.alias.clone(), std::path::PathBuf::from(path)))
    }));
    crate::ssh::command::set_proxy_jumps(hosts.iter().filter_map(|h| {
        let jump = h.proxy_jump.as_deref().filter(|j| !j.trim().is_empty())?;
        Some((h.alias.clone(), jump.to_string()))
    }));
    if let Some(home) = home {
        crate::ssh::config::materialize(home, hosts)?;
    }
    Ok(())
}

/// Regra 10: a lista inteira, com o Host novo no lugar, passa pelo render e
/// pelo `ssh -G` antes de o banco ser tocado. Nenhuma transação aberta aqui.
fn validate_host_list(
    home: Option<&std::path::Path>,
    existing: &[crate::ssh::Host],
    host: &crate::ssh::Host,
) -> Result<(), crate::error::AppError> {
    let mut next: Vec<crate::ssh::Host> = existing
        .iter()
        .filter(|h| h.id != host.id)
        .cloned()
        .collect();
    next.push(host.clone());
    next.sort_by(|a, b| a.position.cmp(&b.position).then(a.alias.cmp(&b.alias)));
    match home {
        Some(home) => crate::ssh::config::validate_hosts(home, &next),
        None => crate::ssh::config::render_tyba_conf(&next).map(|_| ()),
    }
}

/// Campos de autenticação na forma que o core guarda: vazio vira `None` e a
/// chave de agente sai conferida.
fn normalize_auth(mut host: crate::ssh::Host) -> Result<crate::ssh::Host, crate::error::AppError> {
    if host
        .identity_file
        .as_deref()
        .is_some_and(|v| v.trim().is_empty())
    {
        host.identity_file = None;
    }
    if let Some(key) = &host.agent_key {
        host.agent_key = Some(crate::ssh::agent_keys::validate_agent_key(key)?);
    }
    crate::ssh::config::validate_auth(&host)?;
    Ok(host)
}

#[tauri::command]
async fn list_hosts(
    state: State<'_, AppState>,
) -> Result<Vec<crate::ssh::Host>, crate::error::AppError> {
    state.store.load_hosts().map_err(store_err)
}

/// O Host cadastrado em que um shell está enquanto roda este `ssh` digitado:
/// o que o split herda. A regra é a de [`crate::ssh::typed::live_host_id`].
#[tauri::command]
async fn ssh_typed_host(
    state: State<'_, AppState>,
    command: String,
) -> Result<Option<String>, crate::error::AppError> {
    let hosts = state.store.load_hosts().map_err(store_err)?;
    Ok(crate::ssh::typed::live_host_id(&command, &hosts))
}

/// As sessões do daemon do TYBA no Host (remoto, bloco R1.6), só leitura:
/// nada se instala nem se mata. Ver [`crate::remote::hello_list`].
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
async fn remote_daemon_hello_list(
    state: State<'_, AppState>,
    host_id: String,
) -> Result<crate::remote::HelloList, crate::error::AppError> {
    let alias = state
        .store
        .load_hosts()
        .map_err(store_err)?
        .into_iter()
        .find(|h| h.id == host_id)
        .map(|h| h.alias)
        .ok_or_else(|| {
            crate::error::AppError::new("ssh.host_not_found").with("id", host_id.clone())
        })?;
    tauri::async_runtime::spawn_blocking(move || {
        // O sha256 esperado por alvo vem compilado no app (bloco R1.5); build
        // sem ele dá `Unsupported` e nada roda no host (fail-closed).
        crate::remote::hello_list(&host_id, &alias, &crate::remote::bundle::expected)
            .map_err(|e| e.to_app_error())
    })
    .await
    .map_err(|e| {
        crate::error::AppError::new("remote.daemon_failed").with("detail", e.to_string())
    })?
}

/// O cliente Windows não tem ControlMaster (fora do 2.0): o comando existe
/// para a superfície de IPC ser a mesma, e sempre recusa.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[tauri::command]
async fn remote_daemon_hello_list(host_id: String) -> Result<(), crate::error::AppError> {
    let _ = host_id;
    Err(crate::error::AppError::new("remote.unsupported_platform")
        .with("detail", "o remoto só existe no TYBA de macOS e Linux"))
}

/// R2 bloco 3: uma sessão nova no daemon do TYBA do Host (decisão 1). Tudo
/// que fala com o servidor (link, `spawn`) roda fora da main thread. A aba
/// segura o link até fechar; sem a conta de lá ou sem os hooks deste build
/// conferidos, a sessão não nasce (nunca vira shell local).
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
async fn remote_session_create(
    app: AppHandle,
    host_id: String,
    cols: u16,
    rows: u16,
) -> Result<Session, crate::error::AppError> {
    remote_daemon_blocking(move || create_host_session(&app, &host_id, cols, rows)).await
}

/// O corpo do [`remote_session_create`], para quem já está fora da main
/// thread (a CLI remota, `cli_relay_open`): a sessão nasce no daemon do
/// host `host_id`, como `Remote { host_id }` — nunca um shell daqui.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn create_host_session(
    app: &AppHandle,
    host_id: &str,
    cols: u16,
    rows: u16,
) -> Result<Session, crate::error::AppError> {
    let state = app.state::<AppState>();
    if crate::remote::link::is_tailnet_id(host_id) {
        // T6b: um aparelho pareado. O spawn é montado do outro lado
        // (o portão): daqui vão só o id, o tamanho e o nome.
        let (link, name) = tailnet::commands::link(app, host_id)?;
        link.room_for_session().map_err(|e| e.to_app_error())?;
        let spawn = crate::daemon::client::RemoteSpawn {
            argv: Vec::new(),
            env: Vec::new(),
            cwd: None,
            relay: false,
            label: None,
        };
        let exit_app = app.clone();
        return state
            .sessions
            .create_remote_session(
                app.clone(),
                &state.pty_pool,
                uuid::Uuid::new_v4(),
                host_id.to_string(),
                &name,
                link,
                spawn,
                cols,
                rows,
                move |id| session_exited(&exit_app, id),
            )
            .map_err(|e| {
                crate::error::AppError::new("remote.daemon_failed").with("detail", e.to_string())
            });
    }
    let alias = remote_host_alias(&state, host_id)?;
    let links = app
        .try_state::<crate::remote::link::Links>()
        .ok_or_else(|| crate::error::AppError::new("remote.unsupported_platform"))?;
    let link = crate::remote::flow::connect_link(app, &state.store, &links, host_id, &alias)
        .map_err(|e| e.to_app_error())?;
    link.room_for_session().map_err(|e| e.to_app_error())?;
    let refused = |why: &str| {
        crate::error::AppError::new("remote.spawn_refused").with("detail", why.to_string())
    };
    let account = link
        .account()
        .ok_or_else(|| refused("o servidor não informou a conta"))?;
    let hooks_home = link
        .hooks_home()
        .ok_or_else(|| refused("o servidor não informou o $HOME do login"))?;
    let id = uuid::Uuid::new_v4();
    let daemon = crate::remote::spawn::RemoteDaemon {
        bin: link.bin(),
        socket: link.ensured().0,
    };
    let spawn = crate::remote::spawn::remote_spawn(
        account, hooks_home, daemon, id,
        // Sem o modo prompt até o front tratar a aba `remote` como
        // integrada (bloco 9): com ele, o rc troca o prompt pela linha do
        // TYBA, que nessa aba não aparece — e não sobra onde digitar.
        false,
    )
    .map_err(|e| refused(&format!("{e:?}")))?;
    let exit_app = app.clone();
    state
        .sessions
        .create_remote_session(
            app.clone(),
            &state.pty_pool,
            id,
            host_id.to_string(),
            &alias,
            link,
            spawn,
            cols,
            rows,
            move |id| session_exited(&exit_app, id),
        )
        .map_err(|e| {
            crate::error::AppError::new("remote.daemon_failed").with("detail", e.to_string())
        })
}

/// A sessão aberta e se outro app está ligado a ela agora (a faixa da
/// decisão 3 do R2).
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(serde::Serialize)]
struct RemoteOpened {
    session: Session,
    elsewhere: bool,
}

/// R2 bloco 4: abre aqui a sessão `id` que já vive no daemon do host (de
/// outro TYBA, ou deste antes). A tela volta pelo anel. Só abre a que a
/// lista de lá tem viva e fora do Orbit de lá (decisão 4), e nunca um id que
/// já é de uma sessão deste app.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
async fn remote_session_open(
    app: AppHandle,
    host_id: String,
    id: SessionId,
) -> Result<RemoteOpened, crate::error::AppError> {
    remote_daemon_blocking(move || {
        let state = app.state::<AppState>();
        let (link, alias) = host_link(&app, &state, &host_id)?;
        link.room_for_session().map_err(|e| e.to_app_error())?;
        let list = link.client().list().map_err(|e| {
            crate::error::AppError::new("remote.daemon_failed")
                .with("detail", session::redact::redact(&e).into_owned())
        })?;
        // Reservado até o registro: o id vem de fora e pode chegar duas vezes.
        let opening = crate::remote::open::Opening::reserve(id);
        // Só a desanexada (do mesmo host, encerrada, sem pane) religa no
        // mesmo id, com o histórico dela (`remote::open::taken`).
        let known = state.sessions.get(id);
        let here = crate::remote::open::taken(
            &host_id,
            opening.is_none(),
            state.pty_pool.is_alive(id),
            known.as_ref().map(|s| crate::remote::open::Known {
                kind: &s.kind,
                finished: matches!(
                    s.status,
                    session::SessionStatus::Exited { .. } | session::SessionStatus::Failed { .. }
                ),
                has_pane: state.layout.tab_of_session(id).is_some(),
            }),
        );
        let info = crate::remote::open::pick(list, id, here)
            .map_err(|refused| crate::error::AppError::new(refused.code()))?;
        let exit_app = app.clone();
        let session = state
            .sessions
            .open_remote_session(
                app.clone(),
                &state.pty_pool,
                &info,
                host_id,
                &alias,
                link,
                move |id| session_exited(&exit_app, id),
            )
            .map_err(|e| {
                crate::error::AppError::new("remote.daemon_failed").with("detail", e.to_string())
            })?;
        drop(opening);
        REMOTE_MARKS.lock().opened(session.id, info.attached);
        Ok(RemoteOpened {
            session,
            elsewhere: info.attached,
        })
    })
    .await
}

/// As sessões de host que, ao abrir aqui, já tinham outro TYBA anexado
/// (decisão 3 do R2): a faixa do pane e a confirmação de fechar (decisão 5).
/// O daemon v7 só diz se há alguém anexado, sem contar quantos: depois de
/// abrir, este app conta como um deles, e um outro que chegue ou saia depois
/// não muda a marca.
///
/// E as desanexadas (gate C1 do R2): uma sonda da volta que já estava no ar
/// e religa depois do "Desanexar" só solta — o `Kill` é da aba fechada. A
/// marca vale até a sessão abrir de novo aqui.
#[derive(Default)]
struct RemoteMarks {
    elsewhere: std::collections::HashSet<SessionId>,
    detached: std::collections::HashSet<SessionId>,
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
impl RemoteMarks {
    /// Aberta aqui: com outro cliente lá (`attached`) ou sozinha.
    fn opened(&mut self, id: SessionId, attached: bool) {
        self.detached.remove(&id);
        if attached {
            self.elsewhere.insert(id);
        } else {
            self.elsewhere.remove(&id);
        }
    }

    /// O dono desanexou: antes de soltar o PTY, para a sonda tardia achar.
    fn detaching(&mut self, id: SessionId) {
        self.elsewhere.remove(&id);
        self.detached.insert(id);
    }

    /// A aba fechou (fechar encerra lá): a faixa não tem mais de quem falar.
    fn closed(&mut self, id: SessionId) {
        self.elsewhere.remove(&id);
    }

    fn is_detached(&self, id: SessionId) -> bool {
        self.detached.contains(&id)
    }

    /// A volta religou a aba (a sonda da queda ou o "Reconectar" do dono,
    /// também na aba do boot): com outro cliente lá, ganha a faixa como no
    /// abrir. A marca de desanexada fica: só o abrir de novo a limpa, e a
    /// sonda tardia depois do "Desanexar" tem de seguir só soltando.
    fn came_back(&mut self, id: SessionId, attached: bool) {
        if attached {
            self.elsewhere.insert(id);
        }
    }
}

static REMOTE_MARKS: std::sync::LazyLock<parking_lot::Mutex<RemoteMarks>> =
    std::sync::LazyLock::new(Default::default);

/// As abas de host marcadas "também aberta em outro TYBA" que seguem aqui.
#[tauri::command]
fn remote_elsewhere_sessions(app: AppHandle) -> Vec<SessionId> {
    let state = app.state::<AppState>();
    let mut marks = REMOTE_MARKS.lock();
    marks
        .elsewhere
        .retain(|id| state.sessions.get(*id).is_some());
    marks.elsewhere.iter().copied().collect()
}

/// "Desanexar" a aba de host `id` (decisão 5 do R2): a aba fecha e a sessão
/// segue viva lá, na lista do daemon, para abrir de novo daqui ou de outro
/// TYBA. Nada é morto: o PTY sai do pool com `Detach` (o daemon conta como
/// visto o que mandou), e a queda em curso, se houver, é esquecida sem o
/// `Kill` que fechar mandaria.
///
/// O histórico daqui fica (decisão do dono, 2026-12-05): a linha, os blocos
/// e o scrollback, como os de uma sessão encerrada aqui. Fora da main
/// thread: o `Detach` espera a thread emissora processar o que já chegou.
#[tauri::command]
async fn remote_session_detach(
    app: AppHandle,
    id: SessionId,
) -> Result<(), crate::error::AppError> {
    tauri::async_runtime::spawn_blocking(move || detach_host_session(&app, id))
        .await
        .map_err(|e| {
            crate::error::AppError::new("remote.daemon_failed").with("detail", e.to_string())
        })?
}

fn detach_host_session(app: &AppHandle, id: SessionId) -> Result<(), crate::error::AppError> {
    let state = app.state::<AppState>();
    let is_remote = state
        .sessions
        .get(id)
        .is_some_and(|s| matches!(s.kind, SessionKind::Remote { .. }));
    if !is_remote {
        return Err(crate::error::AppError::new("remote.not_a_host_session"));
    }
    // A marca vem antes de tudo: uma queda que chegue entre a remoção da
    // entrada e o `detach_on_host` não recria a entrada (`session_exited`),
    // e a sonda já no ar solta em vez de matar (`conduct_back`).
    REMOTE_MARKS.lock().detaching(id);
    // Morta e sem aba ANTES do `Detach` na rede (até ~1 s): um ⌘Q nessa
    // janela já acha a linha encerrada, e o boot não a religa.
    state.sessions.mark_detached(app, id);
    let _ = state.layout.session_disposed(id);
    emit_layout(app, &state);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        // Sem a entrada, o `on_orphaned` não manda `Kill`.
        if let Some(dropped) = app.try_state::<DroppedOnHost>() {
            dropped.0.lock().remove(&id);
        }
        state.pty_pool.detach_on_host(id);
    }
    // Sem `dispose`: nada a matar (o PTY já saiu do pool) e a linha fica.
    teardown_agent_session(app, &state, id);
    state.sessions.detach_here(id);
    state.typed_seen.forget(id);
    close_files_panel(&state, id);
    Ok(())
}

/// O cliente Windows não tem ControlMaster (fora do 2.0).
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[tauri::command]
async fn remote_session_open(host_id: String, id: SessionId) -> Result<(), crate::error::AppError> {
    let _ = (host_id, id);
    Err(crate::error::AppError::new("remote.unsupported_platform")
        .with("detail", "o remoto só existe no TYBA de macOS e Linux"))
}

/// O cliente Windows não tem ControlMaster (fora do 2.0).
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[tauri::command]
async fn remote_session_create(
    host_id: String,
    cols: u16,
    rows: u16,
) -> Result<(), crate::error::AppError> {
    let _ = (host_id, cols, rows);
    Err(crate::error::AppError::new("remote.unsupported_platform")
        .with("detail", "o remoto só existe no TYBA de macOS e Linux"))
}

/// O link de pé (ou novo) com o host `host_id` e o nome dele: o Host SSH
/// cadastrado (alias) ou o aparelho pareado do tailnet (T6b, `tailnet:…`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn host_link(
    app: &AppHandle,
    state: &AppState,
    host_id: &str,
) -> Result<(Arc<crate::remote::link::Link>, String), crate::error::AppError> {
    if crate::remote::link::is_tailnet_id(host_id) {
        return tailnet::commands::link(app, host_id);
    }
    let alias = remote_host_alias(state, host_id)?;
    let links = app
        .try_state::<crate::remote::link::Links>()
        .ok_or_else(|| crate::error::AppError::new("remote.unsupported_platform"))?;
    let link = crate::remote::flow::connect_link(app, &state.store, &links, host_id, &alias)
        .map_err(|e| e.to_app_error())?;
    Ok((link, alias))
}

/// O alias do Host cadastrado, ou `ssh.host_not_found`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn remote_host_alias(state: &AppState, host_id: &str) -> Result<String, crate::error::AppError> {
    state
        .store
        .load_hosts()
        .map_err(store_err)?
        .into_iter()
        .find(|h| h.id == host_id)
        .map(|h| h.alias)
        .ok_or_else(|| crate::error::AppError::new("ssh.host_not_found").with("id", host_id))
}

/// As sessões de host que caíram (R2 bloco 5) e o daemon em que cada uma
/// vive: o pool já largou o PTY, e quem as encerra ou religa confere que o
/// daemon de agora é o mesmo.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Default)]
struct DroppedOnHost(parking_lot::Mutex<std::collections::HashMap<SessionId, HostDrop>>);

/// Uma queda em curso (R2 5c): o daemon da queda e a máquina da volta.
/// `cycle` é único no app: uma espera ou sonda de uma queda anterior da
/// mesma sessão (que voltou e caiu de novo) não age sobre esta.
///
/// `daemon` é `None` na aba que voltou desligada do boot (R2 bloco 6): o
/// `DaemonId` nunca vai ao banco (é o pid de lá), então a volta e o kill
/// conferem só o id da sessão (UUID v4) na lista do daemon de agora.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct HostDrop {
    daemon: Option<daemon::client::DaemonId>,
    back: crate::remote::back::Back,
    cycle: u64,
    /// A volta é a do boot, sem o "Reconectar" do dono: a sessão ligada a
    /// outro TYBA não é religada (gate do bloco 6, [`boot_leaves_it`]).
    boot: bool,
}

/// No boot, a sessão de host que outro TYBA tem aberta (a outra instância
/// no mesmo banco) fica com ele, como a da grade local (`elsewhere_tabs`).
/// O "Reconectar" do dono anexa mesmo assim.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn boot_leaves_it(boot: bool, attached: bool) -> bool {
    boot && attached
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
static NEXT_BACK_CYCLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Registra a queda (ou o desligado do boot) da aba `id` e executa a
/// primeira decisão da máquina da volta.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn track_host_drop(
    app: &AppHandle,
    id: SessionId,
    daemon: Option<daemon::client::DaemonId>,
    back: crate::remote::back::Back,
    decision: crate::remote::back::Decision,
) {
    let boot = daemon.is_none();
    let cycle = NEXT_BACK_CYCLE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let shown = back.state();
    if let Some(dropped) = app.try_state::<DroppedOnHost>() {
        dropped.0.lock().insert(
            id,
            HostDrop {
                daemon,
                back,
                cycle,
                boot,
            },
        );
    }
    app.state::<AppState>()
        .sessions
        .set_connection(app, id, shown);
    conduct_back(app.clone(), id, cycle, decision);
}

/// Roda um evento na máquina da volta da queda `cycle` (`None`: a de agora)
/// e copia o estado para a aba, sob a trava do `DroppedOnHost`: uma queda
/// nova da mesma sessão entra depois, nunca no meio. `None`: a queda não é
/// mais esta (voltou, caiu de novo, ou a aba fechou).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn apply_back(
    app: &AppHandle,
    id: SessionId,
    cycle: Option<u64>,
    event: impl FnOnce(&mut crate::remote::back::Back) -> crate::remote::back::Decision,
) -> Option<(u64, crate::remote::back::Decision)> {
    use crate::remote::back::Decision;
    let dropped = app.try_state::<DroppedOnHost>()?;
    let mut drops = dropped.0.lock();
    let entry = drops
        .get_mut(&id)
        .filter(|e| cycle.is_none_or(|c| c == e.cycle))?;
    let decision = event(&mut entry.back);
    let (now, cycle) = (entry.back.state(), entry.cycle);
    // Voltou, ou não existe mais lá: a queda acaba aqui. Fechar a aba de
    // uma sessão que sumiu não manda `Kill` (o `on_orphaned` não a acha).
    let gone = decision == Decision::Gone;
    if now == session::ConnectionState::Live || gone {
        drops.remove(&id);
    }
    // A que sumiu termina como saída (`conduct_back`): sem véu de conexão.
    let shown = if gone {
        session::ConnectionState::Live
    } else {
        now
    };
    app.state::<AppState>()
        .sessions
        .set_connection(app, id, shown);
    Some((cycle, decision))
}

/// Boot (R2 bloco 6, decisões 6 e 8): cada aba de host que o banco trouxe
/// viva volta desligada e espera a volta como a de uma queda. Religa
/// sozinha quando o arranque retoma e o host autentica sem perguntar
/// (chave/agente); host de senha sem master, ou arranque que não retoma,
/// espera o "Reconectar". Nada aqui olha o daemon local: órfão, `previous`
/// e "Encerrar todas" nunca veem estas abas (decisão 7).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn boot_remote(
    app: &AppHandle,
    store: &session::store::Store,
    sessions: &SharedSessionManager,
    pty_pool: &SharedPtyPool,
) {
    let detached = sessions.detached_on_host();
    if detached.is_empty() {
        return;
    }
    let mode = session::StartupMode::parse(
        store
            .get_setting(session::STARTUP_PREF_KEY)
            .ok()
            .flatten()
            .as_deref(),
    );
    let hosts = store.load_hosts().unwrap_or_default();
    let alias_of = |host_id: &str| {
        hosts
            .iter()
            .find(|h| h.id == host_id)
            .map(|h| h.alias.clone())
    };
    let plan = remote_boot_plan(mode, &detached, alias_of, |alias| {
        crate::ssh::command::require_session_if_password(alias).is_err()
    });
    let now = std::time::Instant::now();
    for (id, alone) in plan {
        let (back, decision) = crate::remote::back::Back::booted(alone, now);
        pty_pool.await_host(id);
        track_host_drop(app, id, None, back, decision);
    }
}

/// Que aba de host religa sozinha no boot: só com o "Retomar" do arranque
/// e com host que autentica sem perguntar. Host de senha sem master espera
/// o "Reconectar" (decisão 8); host que sumiu do cadastro sonda para a aba
/// terminar como saída ("sumiu"). `asks` (o `ssh -O check` do host de
/// senha) roda só no "Retomar" e uma vez por host, não por aba. Aparelho
/// do tailnet (`tailnet:…`, T7) não está no cadastro nem pergunta senha:
/// volta sozinho no "Retomar", sem `ssh -O check`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn remote_boot_plan(
    mode: session::StartupMode,
    detached: &[(SessionId, String)],
    alias_of: impl Fn(&str) -> Option<String>,
    mut asks: impl FnMut(&str) -> bool,
) -> Vec<(SessionId, bool)> {
    let resume = mode == session::StartupMode::Resume;
    let mut asked: std::collections::HashMap<&str, bool> = std::collections::HashMap::new();
    detached
        .iter()
        .map(|(id, host_id)| {
            let alone = resume
                && !*asked.entry(host_id.as_str()).or_insert_with(|| {
                    !crate::remote::link::is_tailnet_id(host_id)
                        && alias_of(host_id).is_some_and(|a| asks(&a))
                });
            (*id, alone)
        })
        .collect()
}

/// Executa a decisão da máquina da volta (R2 5c). Esperas e sondas em
/// threads: é rede, e o `session_exited` que começa a queda pode estar na
/// thread emissora.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn conduct_back(
    app: AppHandle,
    id: SessionId,
    cycle: u64,
    decision: crate::remote::back::Decision,
) {
    use crate::remote::back::Decision;
    match decision {
        Decision::Nothing | Decision::GaveUp => {}
        Decision::Wait { token, delay } => {
            let _ = std::thread::Builder::new()
                .name("tyba-remote-back".into())
                .spawn(move || {
                    std::thread::sleep(delay);
                    let now = std::time::Instant::now();
                    if let Some((cycle, next)) =
                        apply_back(&app, id, Some(cycle), |b| b.timer_fired(token, now))
                    {
                        conduct_back(app, id, cycle, next);
                    }
                });
        }
        Decision::Probe { token } => {
            let _ = std::thread::Builder::new()
                .name("tyba-remote-back".into())
                .spawn(move || {
                    let verdict = probe_back(&app, id, cycle);
                    let now = std::time::Instant::now();
                    match apply_back(&app, id, Some(cycle), |b| b.probed(token, verdict, now)) {
                        Some((cycle, next)) => conduct_back(app, id, cycle, next),
                        // Religou, mas a queda já não era esta: a aba fechou
                        // no meio da sonda. Fechar encerra lá (decisão 5);
                        // desanexar só solta (gate C1).
                        // A desanexada fica no banco (morta, sem aba): a marca
                        // decide antes de "a aba existe?".
                        None if verdict == crate::remote::back::Verdict::Back => {
                            let state = app.state::<AppState>();
                            let detached = REMOTE_MARKS.lock().is_detached(id);
                            if detached || state.sessions.get(id).is_none() {
                                state.pty_pool.settle_late_back(id, detached);
                            }
                        }
                        None => {}
                    }
                });
        }
        // A aba termina como uma saída e fica, com o histórico: o servidor
        // não decide apagar nada daqui (gate do 5c). Quem fecha é o dono.
        Decision::Gone => session_exited(&app, id),
    }
}

/// A volta sem link: host apagado é `Gone` (o `delete_host` já esqueceu o
/// link e o daemon dele); erro de leitura do banco é passageiro (gate do 5c).
/// No tailnet (T6b), o aparelho revogado aqui é o "apagado"; nó fora do ar
/// e `needs_repair` (o nó de um dos lados mudou; parear de novo traz de
/// volta) são passageiros: a aba não fecha.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn link_error_verdict(e: &crate::error::AppError) -> crate::remote::back::Verdict {
    use crate::remote::back::Verdict;
    let tailnet_gone = e.code == "tailnet.failed"
        && e.params
            .get("reason")
            .is_some_and(|r| r == "not_paired" || r == "bad_device");
    if e.code == "ssh.host_not_found" || tailnet_gone {
        Verdict::Gone
    } else {
        Verdict::Unreachable
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod link_error_verdict_tests {
    use super::*;
    use crate::remote::back::Verdict;

    #[test]
    fn needs_repair_is_unreachable_and_revoked_is_gone() {
        let tailnet = |r: &str| tailnet::commands::app_error(r.into());
        assert_eq!(
            link_error_verdict(&tailnet("needs_repair")),
            Verdict::Unreachable
        );
        assert_eq!(
            link_error_verdict(&tailnet("not_running")),
            Verdict::Unreachable
        );
        assert_eq!(link_error_verdict(&tailnet("not_paired")), Verdict::Gone);
        assert_eq!(link_error_verdict(&tailnet("bad_device")), Verdict::Gone);
        assert_eq!(
            link_error_verdict(&crate::error::AppError::new("ssh.host_not_found")),
            Verdict::Gone
        );
        assert_eq!(
            link_error_verdict(&crate::error::AppError::new("tailnet.disabled")),
            Verdict::Unreachable
        );
    }
}

/// A sonda da volta: o link de agora, o mesmo daemon da queda e o id na
/// lista dele → o `attach` no mesmo id, com replay (o daemon já contou como
/// visto o que estava em voo na queda). Outro daemon, ou o id fora da
/// lista → a sessão não existe mais. O pid de lá nunca entra: a comparação
/// é só o [`daemon::client::DaemonId`] da queda.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn probe_back(app: &AppHandle, id: SessionId, cycle: u64) -> crate::remote::back::Verdict {
    use crate::remote::back::Verdict;
    let state = app.state::<AppState>();
    let Some((daemon, boot)) = app.try_state::<DroppedOnHost>().and_then(|d| {
        d.0.lock()
            .get(&id)
            .filter(|e| e.cycle == cycle)
            .map(|e| (e.daemon, e.boot))
    }) else {
        return Verdict::Unreachable;
    };
    let Some(session) = state.sessions.get(id) else {
        return Verdict::Unreachable;
    };
    let SessionKind::Remote { host_id } = &session.kind else {
        return Verdict::Gone;
    };
    let link = match host_link(app, &state, host_id) {
        Ok((link, _)) => link,
        Err(e) => return link_error_verdict(&e),
    };
    if daemon.is_some_and(|daemon| link.client().daemon_id() != daemon) {
        return Verdict::Gone;
    }
    // O teto da ponte (decisão 12) vale para a volta como para o "Abrir".
    if link.room_for_session().is_err() {
        return Verdict::Unreachable;
    }
    let Ok(list) = link.client().list() else {
        return Verdict::Unreachable;
    };
    let Some(mut info) = list.into_iter().find(|p| p.id == id) else {
        return Verdict::Gone;
    };
    if boot_leaves_it(boot, info.attached) {
        return Verdict::Elsewhere;
    }
    info.cols = info.cols.clamp(1, crate::remote::open::MAX_DIM);
    info.rows = info.rows.clamp(1, crate::remote::open::MAX_DIM);
    let client = Arc::clone(link.client());
    let exit_app = app.clone();
    match state.pty_pool.attach_on_host(
        app.clone(),
        &info,
        &client,
        Box::new(link),
        &session.kind,
        Box::new(move || session_exited(&exit_app, id)),
    ) {
        Ok(()) => {
            REMOTE_MARKS.lock().came_back(id, info.attached);
            Verdict::Back
        }
        Err(_) => Verdict::Unreachable,
    }
}

/// O dono fechou a aba de uma sessão de host caída: a sessão segue viva lá,
/// e fechar a aba a encerra lá (decisão 5 do R2). Sai pelo link de pé ou
/// pela conversa curta do "Remover" (sem exigir a pasta do agente), numa
/// thread (é rede), e só se o daemon de agora é o mesmo da queda — outro
/// daemon não tem a sessão (o id nem vai a ele). Sem chegar ao daemon (host
/// fora do ar, senha sem master), a sessão fica lá até "Remover do servidor".
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn kill_dropped_on_host(app: &AppHandle, session: &Session) {
    let SessionKind::Remote { host_id } = &session.kind else {
        return;
    };
    if REMOTE_MARKS.lock().is_detached(session.id) {
        return;
    }
    let Some(daemon) = app
        .try_state::<DroppedOnHost>()
        .and_then(|dropped| dropped.0.lock().remove(&session.id))
        .map(|drop| drop.daemon)
    else {
        return;
    };
    let (app, host_id, id) = (app.clone(), host_id.clone(), session.id);
    let _ = std::thread::Builder::new()
        .name("tyba-remote-close".into())
        .spawn(move || {
            let state = app.state::<AppState>();
            // Aparelho do tailnet (T6b): só pelo link (não há "Remover").
            if crate::remote::link::is_tailnet_id(&host_id) {
                if let Ok((link, _)) = tailnet::commands::link(&app, &host_id) {
                    if kills_through_link(Some(link.client().daemon_id()), daemon) {
                        let _ = link.client().kill(id);
                    }
                }
                return;
            }
            let (Ok(alias), Some(links)) = (
                remote_host_alias(&state, &host_id),
                app.try_state::<crate::remote::link::Links>(),
            ) else {
                return;
            };
            // Matar não é abrir agente: sem link de pé, a conversa curta do
            // "Remover", que não exige a pasta do agente como o `connect`.
            if let Some(link) = links.live(&host_id) {
                if kills_through_link(Some(link.client().daemon_id()), daemon) {
                    let _ = link.client().kill(id);
                    return;
                }
            }
            let _ = crate::remote::hello_list::kill_one(
                &host_id,
                &alias,
                &crate::remote::bundle::expected,
                id,
                daemon,
            );
        });
}

/// O kill do [`kill_dropped_on_host`] vai pelo link de pé (`live`: o daemon
/// dele) só quando o daemon é o da queda (ou a queda não o soube); sem link,
/// ou com outro daemon atrás dele, vai pela conversa curta do `kill_one`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn kills_through_link(
    live: Option<daemon::client::DaemonId>,
    dropped: Option<daemon::client::DaemonId>,
) -> bool {
    live.is_some_and(|live| dropped.is_none_or(|dropped| live == dropped))
}

/// Roda uma ação do [`crate::remote::flow`] fora da thread do IPC.
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn remote_daemon_blocking<T: Send + 'static>(
    run: impl FnOnce() -> Result<T, crate::error::AppError> + Send + 'static,
) -> Result<T, crate::error::AppError> {
    tauri::async_runtime::spawn_blocking(run)
        .await
        .map_err(|e| {
            crate::error::AppError::new("remote.daemon_failed").with("detail", e.to_string())
        })?
}

/// O nome que a aba mostra mudou (pasta, renomear): o daemon que segura a
/// sessão passa a listá-la com ele (v7, decisão 13 do R2). Redigido antes de
/// sair do core (princípio 10). Fora da main thread: o daemon local responde
/// por socket, e o de um host só enfileira.
#[tauri::command]
async fn session_set_label(
    app: AppHandle,
    id: SessionId,
    label: String,
) -> Result<(), crate::error::AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let label = session::redact::redact(&label).into_owned();
        // A falha já foi ao log: o nome no daemon é só para outro TYBA.
        let _ = app.state::<AppState>().pty_pool.relabel(id, Some(label));
    })
    .await
    .map_err(|e| crate::error::AppError::new("session.label_failed").with("detail", e.to_string()))
}

/// Configurações › Hosts SSH: o daemon de cada Host como a última
/// conferência viu, sem conectar a nada (escolha 4 do quadro RemotoR1).
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
fn remote_daemon_states(
    state: State<'_, AppState>,
) -> Result<crate::remote::state::States, crate::error::AppError> {
    let hosts: std::collections::HashSet<String> = state
        .store
        .load_hosts()
        .map_err(store_err)?
        .into_iter()
        .map(|h| h.id)
        .collect();
    let mut all = crate::remote::state::load(&state.store);
    all.retain(|id, _| hosts.contains(id));
    Ok(all)
}

/// "Conferir de novo".
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
async fn remote_daemon_check(
    app: AppHandle,
    state: State<'_, AppState>,
    host_id: String,
) -> Result<crate::remote::state::HostDaemon, crate::error::AppError> {
    let alias = remote_host_alias(&state, &host_id)?;
    let store = Arc::clone(&state.store);
    remote_daemon_blocking(move || crate::remote::flow::check(&app, &store, &host_id, &alias)).await
}

/// "Instalar" / "Sempre neste host": o clique é o consentimento.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
async fn remote_daemon_install(
    app: AppHandle,
    state: State<'_, AppState>,
    host_id: String,
    choice: crate::remote::flow::Choice,
) -> Result<crate::remote::state::HostDaemon, crate::error::AppError> {
    let alias = remote_host_alias(&state, &host_id)?;
    let store = Arc::clone(&state.store);
    remote_daemon_blocking(move || {
        crate::remote::flow::install(&app, &store, &host_id, &alias, choice)
    })
    .await
}

/// "Encerrar daemon anterior" (SSH fase 2, decisão 7), depois da
/// confirmação: as sessões do daemon v7 do host, pelo protocolo dele.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
async fn remote_daemon_end_previous(
    app: AppHandle,
    state: State<'_, AppState>,
    host_id: String,
) -> Result<crate::remote::state::HostDaemon, crate::error::AppError> {
    let alias = remote_host_alias(&state, &host_id)?;
    let store = Arc::clone(&state.store);
    remote_daemon_blocking(move || {
        crate::remote::flow::end_previous(&app, &store, &host_id, &alias)
    })
    .await
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[tauri::command]
fn remote_daemon_end_previous(host_id: String) -> Result<(), crate::error::AppError> {
    let _ = host_id;
    Err(remote_daemon_unsupported())
}

/// "Remover do servidor": encerra as sessões do daemon, apaga a pasta e
/// zera o consentimento.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
async fn remote_daemon_remove(
    app: AppHandle,
    state: State<'_, AppState>,
    host_id: String,
    session_ids: Vec<uuid::Uuid>,
) -> Result<crate::remote::state::HostDaemon, crate::error::AppError> {
    let alias = remote_host_alias(&state, &host_id)?;
    let store = Arc::clone(&state.store);
    remote_daemon_blocking(move || {
        crate::remote::flow::remove(&app, &store, &host_id, &alias, &session_ids)
    })
    .await
}

/// "Nunca neste host" / "Permitir".
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
fn remote_daemon_consent(
    app: AppHandle,
    state: State<'_, AppState>,
    host_id: String,
    consent: crate::remote::flow::SetConsent,
) -> Result<crate::remote::state::HostDaemon, crate::error::AppError> {
    remote_host_alias(&state, &host_id)?;
    crate::remote::flow::set_consent(&app, &state.store, &host_id, consent)
}

/// "Não avisar de novo em <host>".
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
fn remote_daemon_quiet(
    app: AppHandle,
    state: State<'_, AppState>,
    host_id: String,
) -> Result<crate::remote::state::HostDaemon, crate::error::AppError> {
    remote_host_alias(&state, &host_id)?;
    crate::remote::flow::quiet_installed(&app, &state.store, &host_id)
}

/// Windows: a parte do daemon não existe (escolha 10). A lista vem vazia e
/// as ações recusam, para a superfície de IPC ser a mesma.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[tauri::command]
fn remote_daemon_states() -> std::collections::BTreeMap<String, ()> {
    std::collections::BTreeMap::new()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn remote_daemon_unsupported() -> crate::error::AppError {
    crate::error::AppError::new("remote.unsupported_platform")
        .with("detail", "o remoto só existe no TYBA de macOS e Linux")
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[tauri::command]
fn remote_daemon_check(host_id: String) -> Result<(), crate::error::AppError> {
    let _ = host_id;
    Err(remote_daemon_unsupported())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[tauri::command]
fn remote_daemon_install(host_id: String, choice: String) -> Result<(), crate::error::AppError> {
    let _ = (host_id, choice);
    Err(remote_daemon_unsupported())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[tauri::command]
fn remote_daemon_remove(
    host_id: String,
    session_ids: Vec<String>,
) -> Result<(), crate::error::AppError> {
    let _ = (host_id, session_ids);
    Err(remote_daemon_unsupported())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[tauri::command]
fn remote_daemon_consent(host_id: String, consent: String) -> Result<(), crate::error::AppError> {
    let _ = (host_id, consent);
    Err(remote_daemon_unsupported())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[tauri::command]
fn remote_daemon_quiet(host_id: String) -> Result<(), crate::error::AppError> {
    let _ = host_id;
    Err(remote_daemon_unsupported())
}

/// Configurações › SSH › Integração: detectar, "Quando detectar" e os hosts
/// negados. Ver [`crate::ssh::typed_prefs`].
#[tauri::command]
fn ssh_typed_prefs(state: State<'_, AppState>) -> crate::ssh::typed_prefs::TypedPrefs {
    crate::ssh::typed_prefs::load(&state.store)
}

#[tauri::command]
fn ssh_typed_set(
    state: State<'_, AppState>,
    detect: Option<bool>,
    mode: Option<crate::ssh::typed_prefs::TypedMode>,
) -> Result<crate::ssh::typed_prefs::TypedPrefs, String> {
    crate::ssh::typed_prefs::update(&state.store, |p| {
        if let Some(detect) = detect {
            p.detect = detect;
        }
        if let Some(mode) = mode {
            p.mode = mode;
        }
        Ok(())
    })
}

/// Adiciona aos hosts negados. `target` é `user@host:porta`, validado aqui.
#[tauri::command]
fn ssh_typed_deny(
    state: State<'_, AppState>,
    target: String,
) -> Result<crate::ssh::typed_prefs::TypedPrefs, String> {
    let target = crate::ssh::typed_prefs::TypedTarget::parse(&target)?;
    let now = chrono::Utc::now().timestamp_millis();
    crate::ssh::typed_prefs::update(&state.store, |p| p.deny(target, now))
}

#[tauri::command]
fn ssh_typed_allow(
    state: State<'_, AppState>,
    target: String,
) -> Result<crate::ssh::typed_prefs::TypedPrefs, String> {
    let target = crate::ssh::typed_prefs::TypedTarget::parse(&target)?;
    crate::ssh::typed_prefs::update(&state.store, |p| {
        p.allow(&target);
        Ok(())
    })
}

#[tauri::command]
fn list_host_groups(
    state: State<'_, AppState>,
) -> Result<Vec<crate::ssh::HostGroup>, crate::error::AppError> {
    state.store.load_host_groups().map_err(store_err)
}

fn gate_new_risky_tunnels(
    prev: &[crate::ssh::tunnel::Tunnel],
    next: &[crate::ssh::tunnel::Tunnel],
    confirmed: Option<bool>,
) -> Result<(), crate::error::AppError> {
    if confirmed == Some(true) {
        return Ok(());
    }
    match crate::ssh::tunnel::added_risky_tunnel(prev, next) {
        Some(t) => Err(crate::error::AppError::new("ssh.tunnel_needs_confirmation")
            .with("kind", t.kind.flag())
            .with("port", t.listen_port.to_string())),
        None => Ok(()),
    }
}

#[tauri::command]
fn create_host(
    app: AppHandle,
    state: State<'_, AppState>,
    input: crate::ssh::HostInput,
    confirmed: Option<bool>,
) -> Result<crate::ssh::Host, crate::error::AppError> {
    let home = crate::ssh::home_dir();
    save_new_host(&state.store, home.as_deref(), input, confirmed, &|| {
        notify_hosts_changed(&app)
    })
}

#[tauri::command]
fn update_host(
    app: AppHandle,
    state: State<'_, AppState>,
    host: crate::ssh::Host,
    confirmed: Option<bool>,
) -> Result<crate::ssh::Host, crate::error::AppError> {
    let home = crate::ssh::home_dir();
    // O canal em cache fala pelo Host de ANTES da edição: alias, autenticação e
    // a chave de integração podem ter mudado, e o shell detectado com eles.
    state.host_queries.forget_host(&host.id);
    edit_host(
        &state.store,
        home.as_deref(),
        host,
        confirmed,
        &|| notify_hosts_changed(&app),
        &|id| forget_remote_daemon(&app, &state.store, id),
    )
}

/// O consentimento do daemon remoto do host some (`remote::flow::forget`).
fn forget_remote_daemon(
    app: &AppHandle,
    store: &Store,
    host_id: &str,
) -> Result<(), crate::error::AppError> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return crate::remote::flow::forget(app, store, host_id);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (app, store, host_id);
        Ok(())
    }
}

/// Editar um Host. O consentimento do daemon remoto era dado àquele
/// servidor, não ao id: com o destino mudado (hostname, usuário, porta,
/// proxy_jump), ele é esquecido ANTES de gravar, e uma escrita que falha
/// no meio (banco ou `~/.ssh/config.d`) não deixa "Sempre" valendo para o
/// destino novo; e de novo DEPOIS, para o que ligou no meio.
fn edit_host(
    store: &Store,
    home: Option<&std::path::Path>,
    host: crate::ssh::Host,
    confirmed: Option<bool>,
    written: &dyn Fn(),
    forget_daemon: &dyn Fn(&str) -> Result<(), crate::error::AppError>,
) -> Result<crate::ssh::Host, crate::error::AppError> {
    let before = store
        .load_hosts()
        .map_err(store_err)?
        .into_iter()
        .find(|h| h.id == host.id);
    let changed = before.is_some_and(|b| destination_changed(&b, &host));
    let id = host.id.clone();
    if changed {
        forget_daemon(&id)?;
        forget_guard_quiet(store, &id)?;
    }
    let saved = save_host(store, home, host, confirmed, written)?;
    // De novo depois de gravar (re-gate do #518): um `connect` que correu
    // entre o primeiro `forget` e a gravação pode ter ligado o link (e o
    // "Sempre") pelo destino antigo.
    if changed {
        forget_daemon(&id)?;
    }
    Ok(saved)
}

/// "Não avisar em <host>" da faixa do guarda-corpo parcial (decisão 10 do
/// R2): uma chave por Host, gravada pelo front. Vale para aquele servidor,
/// como o consentimento: destino mudado ou host apagado a esquecem.
fn guard_quiet_key(host_id: &str) -> String {
    format!("pref.remote_guard_quiet.{host_id}")
}

/// A faixa verde do guarda-corpo já vista naquele host (SSH fase 2, S1):
/// aparece uma vez por host e não volta. Conjunto próprio, à parte do "Não
/// avisar" âmbar; destino mudado ou host apagado a esquecem também.
fn guard_hooked_seen_key(host_id: &str) -> String {
    format!("pref.remote_guard_hooked_seen.{host_id}")
}

fn forget_guard_quiet(store: &Store, host_id: &str) -> Result<(), crate::error::AppError> {
    store
        .set_setting(&guard_quiet_key(host_id), "")
        .map_err(store_err)?;
    store
        .set_setting(&guard_hooked_seen_key(host_id), "")
        .map_err(store_err)
}

/// O mesmo servidor? hostname, usuário, porta e salto.
fn destination_changed(old: &crate::ssh::Host, new: &crate::ssh::Host) -> bool {
    old.hostname != new.hostname
        || old.username != new.username
        || old.port != new.port
        || old.proxy_jump != new.proxy_jump
}

/// Apagar um Host: o consentimento do daemon some primeiro, para uma falha
/// dele não deixar o host fora do banco mas ainda no `tyba.conf`.
fn remove_host_and_daemon(
    store: &Store,
    id: &str,
    forget_daemon: &dyn Fn(&str) -> Result<(), crate::error::AppError>,
) -> Result<(), crate::error::AppError> {
    forget_daemon(id)?;
    forget_guard_quiet(store, id)?;
    store.remove_host(id).map_err(store_err)
}

fn save_new_host(
    store: &Store,
    home: Option<&std::path::Path>,
    input: crate::ssh::HostInput,
    confirmed: Option<bool>,
    written: &dyn Fn(),
) -> Result<crate::ssh::Host, crate::error::AppError> {
    validate_alias(&input.alias)?;
    let existing = store.load_hosts().map_err(store_err)?;
    if existing.iter().any(|h| h.alias == input.alias) {
        return Err(crate::error::AppError::new("ssh.alias_duplicate").with("alias", input.alias));
    }
    let host = input.into_host(
        uuid::Uuid::new_v4().to_string(),
        existing.len() as i64,
        chrono::Utc::now(),
    );
    validate_tunnels(&host)?;
    gate_new_risky_tunnels(&[], &host.tunnels, confirmed)?;
    persist_host(store, home, &existing, host, written)
}

fn save_host(
    store: &Store,
    home: Option<&std::path::Path>,
    host: crate::ssh::Host,
    confirmed: Option<bool>,
    written: &dyn Fn(),
) -> Result<crate::ssh::Host, crate::error::AppError> {
    validate_alias(&host.alias)?;
    let existing = store.load_hosts().map_err(store_err)?;
    if existing
        .iter()
        .any(|h| h.alias == host.alias && h.id != host.id)
    {
        return Err(crate::error::AppError::new("ssh.alias_duplicate").with("alias", host.alias));
    }
    let prev = existing
        .iter()
        .find(|h| h.id == host.id)
        .map(|h| h.tunnels.as_slice())
        .unwrap_or(&[]);
    validate_tunnels(&host)?;
    gate_new_risky_tunnels(prev, &host.tunnels, confirmed)?;
    persist_host(store, home, &existing, host, written)
}

/// Regra 10: validar → gravar → instalar. Se instalar falhar depois do
/// `upsert`, a próxima mutação e o boot regeneram os derivados.
fn persist_host(
    store: &Store,
    home: Option<&std::path::Path>,
    existing: &[crate::ssh::Host],
    host: crate::ssh::Host,
    written: &dyn Fn(),
) -> Result<crate::ssh::Host, crate::error::AppError> {
    let host = normalize_auth(host)?;
    validate_host_list(home, existing, &host)?;
    store.upsert_host(&host).map_err(store_err)?;
    written();
    let hosts = store.load_hosts().map_err(store_err)?;
    install_hosts(home, &hosts)?;
    Ok(host)
}

#[tauri::command]
fn list_session_tunnels(
    state: State<'_, AppState>,
    session_id: SessionId,
) -> Result<Vec<crate::ssh::tunnel::SessionTunnel>, crate::error::AppError> {
    let mut tunnels = state
        .store
        .load_session_tunnels(session_id)
        .map_err(store_err)?;
    state.tunnel_states.apply(&mut tunnels);
    Ok(tunnels)
}

/// Abre um túnel na sessão SSH: o caminho de "Novo túnel" e de "Trazer para
/// cá" da tela de Serviços.
fn open_tunnel_now(
    state: &AppState,
    session_id: SessionId,
    tunnel: crate::ssh::tunnel::Tunnel,
    confirmed: bool,
) -> Result<crate::ssh::tunnel::SessionTunnel, crate::error::AppError> {
    tunnel.validate()?;
    if tunnel.kind.needs_confirmation() && !confirmed {
        return Err(crate::error::AppError::new("ssh.tunnel_needs_confirmation")
            .with("kind", tunnel.kind.flag())
            .with("port", tunnel.listen_port.to_string()));
    }
    let alias = ssh_target(state, session_id)
        .map(|(_, alias, _)| alias)
        .ok_or_else(|| crate::error::AppError::new("ssh.session_not_found"))?;

    let master = crate::ssh::tunnel::control_master_available();
    if master {
        crate::ssh::tunnel::open_on_master(&alias, &tunnel)?;
    } else if !crate::ssh::tunnel::local_port_free(&tunnel) {
        return Err(crate::error::AppError::new("ssh.tunnel_open_failed")
            .with("port", tunnel.listen_port.to_string())
            .with("detail", "a porta local já está em uso"));
    }

    let entry = crate::ssh::tunnel::SessionTunnel {
        id: uuid::Uuid::new_v4().to_string(),
        session_id,
        tunnel,
        state: if master {
            crate::ssh::tunnel::TunnelState::Live
        } else {
            crate::ssh::tunnel::TunnelState::Opening
        },
        created_at: chrono::Utc::now(),
    };
    state.store.add_session_tunnel(&entry).map_err(store_err)?;
    state.tunnel_states.set(&entry.id, entry.state.clone());

    // Sem master o túnel só entra num Cano novo. `terminate` e não `kill`: o
    // handle fica, e o Cano religado herda o pane.
    if !master {
        let _ = state.pty_pool.terminate(session_id);
    }
    Ok(entry)
}

#[tauri::command]
async fn open_session_tunnel(
    app: AppHandle,
    session_id: SessionId,
    tunnel: crate::ssh::tunnel::Tunnel,
    confirmed: bool,
) -> Result<crate::ssh::tunnel::SessionTunnel, crate::error::AppError> {
    off_main(app, move |_app, state| {
        open_tunnel_now(&state, session_id, tunnel, confirmed)
    })
    .await
    .map_err(|e| crate::error::AppError::new("ssh.tunnel_control_failed").with("detail", e))?
}

#[tauri::command]
async fn close_session_tunnel(
    app: AppHandle,
    session_id: SessionId,
    tunnel_id: String,
) -> Result<(), crate::error::AppError> {
    off_main(app, move |_app, state| {
        let tunnels = state
            .store
            .load_session_tunnels(session_id)
            .map_err(store_err)?;
        let Some(entry) = tunnels.into_iter().find(|t| t.id == tunnel_id) else {
            return Ok(());
        };
        if let Some((_, alias, _)) = ssh_target(&state, session_id) {
            let _ = crate::ssh::tunnel::close_on_master(&alias, &entry.tunnel);
        }
        state.tunnel_states.forget(&tunnel_id);
        state
            .store
            .remove_session_tunnel(&tunnel_id)
            .map_err(store_err)
    })
    .await
    .map_err(|e| crate::error::AppError::new("ssh.tunnel_control_failed").with("detail", e))?
}

/// Regra 28. Fora da thread do command: `ssh -G` e `ssh-add` são processos.
#[tauri::command]
async fn list_agent_keys(
    alias: Option<String>,
) -> Result<crate::ssh::agent_keys::AgentKeyListing, crate::error::AppError> {
    tauri::async_runtime::spawn_blocking(move || crate::ssh::agent_keys::list(alias.as_deref()))
        .await
        .map_err(|e| {
            crate::error::AppError::new("ssh.agent_unreachable").with("detail", e.to_string())
        })?
}

/// Regra 22: testa os valores do formulário, sem gravar nada. Até 30 s, por
/// isso fora da thread do command.
#[tauri::command]
async fn test_host_connection(
    input: crate::ssh::HostInput,
) -> Result<crate::ssh::test_conn::ConnectionTest, crate::error::AppError> {
    crate::ssh::test_conn::validate(&input)?;
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        crate::ssh::test_conn::run(&input, crate::ssh::test_conn::TEST_DEADLINE)
    })
    .await;
    Ok(
        outcome.unwrap_or_else(|e| crate::ssh::test_conn::ConnectionTest::Failed {
            reason: crate::ssh::classify::FailureReason::Unknown,
            detail: e.to_string(),
        }),
    )
}

#[tauri::command]
fn delete_host(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), crate::error::AppError> {
    remove_host_and_daemon(&state.store, &id, &|id| {
        forget_remote_daemon(&app, &state.store, id)
    })?;
    state.host_queries.forget_host(&id);
    notify_hosts_changed(&app);
    rematerialize_hosts(&state)?;
    Ok(())
}

#[tauri::command]
fn create_host_group(
    app: AppHandle,
    state: State<'_, AppState>,
    input: crate::ssh::HostGroupInput,
) -> Result<crate::ssh::HostGroup, crate::error::AppError> {
    let existing = state.store.load_host_groups().map_err(store_err)?;
    let group = crate::ssh::HostGroup {
        id: uuid::Uuid::new_v4().to_string(),
        name: input.name,
        color: input.color,
        notes: input.notes,
        position: existing.len() as i64,
        created_at: chrono::Utc::now(),
    };
    state.store.upsert_host_group(&group).map_err(store_err)?;
    notify_hosts_changed(&app);
    Ok(group)
}

#[tauri::command]
fn update_host_group(
    app: AppHandle,
    state: State<'_, AppState>,
    group: crate::ssh::HostGroup,
) -> Result<crate::ssh::HostGroup, crate::error::AppError> {
    state.store.upsert_host_group(&group).map_err(store_err)?;
    notify_hosts_changed(&app);
    Ok(group)
}

#[tauri::command]
fn delete_host_group(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), crate::error::AppError> {
    state.store.remove_host_group(&id).map_err(store_err)?;
    notify_hosts_changed(&app);
    Ok(())
}

#[derive(serde::Serialize)]
struct WorktreeStatus {
    path: std::path::PathBuf,
    branch: Option<String>,
    dirty: bool,
    ahead_of_head: u32,
    managed: bool,
    session_id: Option<SessionId>,
}

#[derive(serde::Serialize)]
struct WorktreeListing {
    root: std::path::PathBuf,
    worktrees: Vec<WorktreeStatus>,
}

#[tauri::command]
async fn worktree_list(
    state: State<'_, AppState>,
    repo_root: String,
) -> Result<WorktreeListing, String> {
    let param = repo::canonicalize_or(std::path::Path::new(&repo_root));
    let root = worktree::main_repo_of(&param)
        .map(|t| repo::canonicalize_or(&t))
        .map_err(|_| "fora de repositório git".to_string())?;
    let head = worktree::head_sha(&root)?;
    let by_path: std::collections::HashMap<std::path::PathBuf, SessionId> = state
        .sessions
        .list()
        .into_iter()
        .filter_map(|s| s.worktree.map(|wt| (repo::canonicalize_or(&wt.path), s.id)))
        .collect();

    let worktrees = worktree::list(&root)?
        .into_iter()
        .filter_map(|e| {
            let canonical = repo::canonicalize_or(&e.path);
            if canonical == root {
                return None;
            }
            Some(WorktreeStatus {
                dirty: worktree::is_dirty(&e.path).unwrap_or(false),
                ahead_of_head: worktree::ahead_count(&e.path, &head).unwrap_or(0),
                managed: worktree::is_managed(&e.path),
                session_id: by_path.get(&canonical).copied(),
                path: e.path,
                branch: e.branch,
            })
        })
        .collect();
    Ok(WorktreeListing { root, worktrees })
}

#[derive(serde::Serialize)]
struct SetupScriptInfo {
    path: std::path::PathBuf,
    content: String,
    hash: String,
    consent: Option<bool>,
}

#[tauri::command]
async fn worktree_setup_script(app: AppHandle, repo_root: String) -> Option<SetupScriptInfo> {
    off_main(app, move |_app, state| {
        let param = repo::canonicalize_or(std::path::Path::new(&repo_root));
        let root = repo::toplevel(&param).map(|t| repo::canonicalize_or(&t))?;
        let script = worktree::setup_script(&root)?;
        let consent = state
            .store
            .setup_consent(&root.to_string_lossy(), &script.hash)
            .ok()
            .flatten();
        Some(SetupScriptInfo {
            path: script.path,
            content: script.content,
            hash: script.hash,
            consent,
        })
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
async fn worktree_set_setup_consent(
    app: AppHandle,
    repo_root: String,
    hash: String,
    allow: bool,
) -> Result<(), String> {
    off_main(app, move |_app, state| {
        let param = repo::canonicalize_or(std::path::Path::new(&repo_root));
        let root = repo::toplevel(&param)
            .map(|t| repo::canonicalize_or(&t))
            .ok_or("fora de repositório git")?;
        state
            .store
            .set_setup_consent(&root.to_string_lossy(), &hash, allow)
            .map_err(|e| e.to_string())
    })
    .await?
}

#[tauri::command]
async fn worktree_remove(
    state: State<'_, AppState>,
    path: String,
    delete_branch: bool,
    force: bool,
) -> Result<(), String> {
    // O `busy` abaixo é a única coisa entre um `git worktree remove --force` e o
    // worktree de uma sessão viva, e ele se decide por `sessions.list()`. Antes
    // do boot essa lista está vazia: toda sessão parece encerrada, a guarda
    // deixa passar e o worktree em uso vai embora. Esperar o portão é o que faz
    // dela uma guarda.
    if !wait_for_boot(Arc::clone(&state.boot)).await {
        return Err(BOOT_NOT_READY.into());
    }

    let path = std::path::PathBuf::from(&path);
    let canonical = repo::canonicalize_or(&path);
    let busy = state.sessions.list().into_iter().any(|s| {
        matches!(s.status, SessionStatus::Running)
            && s.worktree
                .map(|wt| repo::canonicalize_or(&wt.path) == canonical)
                .unwrap_or(false)
    });
    if busy {
        return Err(crate::error::AppError::new("worktree.session_active").json());
    }
    worktree::remove(&path, delete_branch, force)
}

#[tauri::command]
async fn worktree_gc(state: State<'_, AppState>) -> Result<worktree::GcReport, String> {
    // A regra já está escrita no `run_boot`, onde o GC roda depois do restore:
    // ele decide o que é órfão a partir de `sessions.list()`, e com a lista
    // vazia **todo** worktree gerenciado parece abandonado. Aqui quem dispara é
    // o usuário, e o teto pode estourar antes do restore — recusar é a única
    // saída, porque o que este comando faz quando erra é apagar o que tem dono.
    if !wait_for_boot(Arc::clone(&state.boot)).await {
        return Err(BOOT_NOT_READY.into());
    }
    Ok(worktree::gc_orphans(&known_worktree_paths(&state.sessions)))
}

fn session_worktree(state: &AppState, id: SessionId) -> Result<worktree::Worktree, String> {
    state
        .sessions
        .get(id)
        .ok_or_else(|| format!("sessão não encontrada: {id}"))?
        .worktree
        .ok_or_else(|| "sessão não está em worktree".to_string())
}

struct RepoContext {
    path: std::path::PathBuf,
    base_ref: String,
}

fn session_repo_context(state: &AppState, id: SessionId) -> Result<RepoContext, String> {
    let session = state
        .sessions
        .get(id)
        .ok_or_else(|| format!("sessão não encontrada: {id}"))?;
    if let Some(wt) = session.worktree {
        return Ok(RepoContext {
            path: wt.path,
            base_ref: wt.base_ref,
        });
    }
    let pid = state
        .pty_pool
        .leader_pid(id)
        .ok_or("a sessão não tem um processo ativo")?;
    let cwd = repo::process_cwd(pid).ok_or("não foi possível ler o diretório da sessão")?;
    let root = repo::toplevel(&cwd).ok_or("o diretório da sessão não é um repositório git")?;
    Ok(RepoContext {
        path: repo::canonicalize_or(&root),
        base_ref: "HEAD".to_string(),
    })
}

#[derive(serde::Serialize)]
struct SessionGitStatus {
    root: String,
    branch: Option<String>,
    dirty: bool,
}

#[tauri::command]
async fn session_git_status(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<Option<SessionGitStatus>, String> {
    let Ok(ctx) = session_repo_context(&state, id) else {
        return Ok(None);
    };
    let dirty = worktree::is_dirty(&ctx.path).unwrap_or(false);
    let branch = repo::branch(&ctx.path);
    Ok(Some(SessionGitStatus {
        root: ctx.path.to_string_lossy().into_owned(),
        branch,
        dirty,
    }))
}

#[tauri::command]
async fn open_diff_tab(app: AppHandle, window: tauri::Window, id: SessionId) -> Result<(), String> {
    let label = window.label().to_string();
    off_main(app, move |app, state| {
        // A mudança de sessão ativa vale para esta janela (S3b): o label
        // atravessa a thread; o guarda só existe nela, sem `await`.
        let _in_window = layout::in_window(&label);
        session_repo_context(&state, id)?;
        let previous = session_side_view(&state, id);
        state
            .layout
            .open_workspace_side_view(id, &layout::diff_view(id))
            .map_err(|e| e.to_string())?;
        close_orphaned_files_panel(&state, previous, None);
        emit_layout(app, &state);
        Ok(())
    })
    .await?
}

/// Painel Git da sessão no slot lateral único. Só existe para sessão com repo:
/// sem repo não há branch nem alteração para mostrar.
#[tauri::command]
async fn open_git_panel(
    app: AppHandle,
    window: tauri::Window,
    id: SessionId,
) -> Result<(), String> {
    let label = window.label().to_string();
    off_main(app, move |app, state| {
        // A mudança de sessão ativa vale para esta janela (S3b): o label
        // atravessa a thread; o guarda só existe nela, sem `await`.
        let _in_window = layout::in_window(&label);
        session_repo_context(&state, id)?;
        let previous = session_side_view(&state, id);
        state
            .layout
            .open_workspace_side_view(id, &layout::git_view(id))
            .map_err(|e| e.to_string())?;
        close_orphaned_files_panel(&state, previous, None);
        emit_layout(app, &state);
        Ok(())
    })
    .await?
}

/// Tela de Docker da sessão (o `side_view` `docker:<sessão>`).
#[tauri::command]
fn open_docker_panel(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<(), String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    if state.sessions.get(id).is_none() {
        return Err(format!("sessão não encontrada: {id}"));
    }
    let previous = session_side_view(&state, id);
    state
        .layout
        .open_workspace_side_view(id, &layout::docker_view(id))
        .map_err(|e| e.to_string())?;
    close_orphaned_files_panel(&state, previous, None);
    emit_layout(&app, &state);
    Ok(())
}

/// Painel Histórico da sessão no slot lateral único.
#[tauri::command]
fn open_history_panel(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<(), String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    if state.sessions.get(id).is_none() {
        return Err(format!("sessão não encontrada: {id}"));
    }
    let previous = session_side_view(&state, id);
    state
        .layout
        .open_workspace_side_view(id, &layout::history_view(id))
        .map_err(|e| e.to_string())?;
    close_orphaned_files_panel(&state, previous, None);
    emit_layout(&app, &state);
    Ok(())
}

/// Execuções gravadas para o painel Histórico. `repo = true` amplia da sessão
/// para o repo dela (resolvido aqui, no core, a partir do cwd da sessão).
#[tauri::command]
async fn history_runs(
    state: State<'_, AppState>,
    session_id: SessionId,
    repo: bool,
    query: String,
    limit: usize,
) -> Result<Vec<history::HistoryRun>, String> {
    let repo_root = if repo {
        session_repo_context(&state, session_id)
            .ok()
            .map(|ctx| ctx.path.to_string_lossy().into_owned())
    } else {
        None
    };
    // Fora de repo, "do repo" cai para a sessão em vez de virar "tudo".
    let session_filter = (repo_root.is_none()).then(|| session_id.to_string());
    let host = history::session_host(&session_id.to_string());
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .history_runs(
                Some(&query),
                session_filter.as_deref(),
                repo_root.as_deref(),
                host.as_deref(),
                limit.min(500) as i64,
            )
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_tunnels_panel(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<(), crate::error::AppError> {
    let session = state
        .sessions
        .get(id)
        .ok_or_else(|| crate::error::AppError::new("ssh.session_not_found"))?;
    if !matches!(session.kind, SessionKind::Ssh { .. }) {
        return Err(crate::error::AppError::new("ssh.not_an_ssh_session"));
    }
    // Os túneis moram na seção Túneis da tela de Serviços.
    open_services_screen(&state, id, Some(layout::screens::ServicesSection::Tunnels))
        .map_err(|e| crate::error::AppError::new("layout.failed").with("detail", e))?;
    emit_layout(&app, &state);
    Ok(())
}

fn open_services_screen(
    state: &AppState,
    id: SessionId,
    section: Option<layout::screens::ServicesSection>,
) -> Result<(), String> {
    let previous = session_side_view(state, id);
    let ws = state
        .layout
        .open_workspace_side_view(id, &layout::services_view(id))
        .map_err(|e| e.to_string())?;
    if let Some(section) = section {
        state
            .layout
            .with_screens(ws, |s| s.services.section = section)
            .map_err(|e| e.to_string())?;
    }
    close_orphaned_files_panel(state, previous, None);
    Ok(())
}

/// Tela de Serviços e portas da sessão (o `side_view` `services:<sessão>`).
#[tauri::command]
fn open_services_panel(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<(), String> {
    if state.sessions.get(id).is_none() {
        return Err(format!("sessão não encontrada: {id}"));
    }
    open_services_screen(&state, id, None)?;
    emit_layout(&app, &state);
    Ok(())
}

/// A sessão que vive no daemon de outro computador (host SSH do R2 ou
/// aparelho do tailnet, `tailnet:…`) não tem painel de arquivos por aqui: o
/// disco daqui responderia sobre outra máquina (regra 25), e o tailnet não
/// tem SFTP.
fn files_root_refused(kind: &SessionKind) -> Option<&'static str> {
    matches!(kind, SessionKind::Remote { .. })
        .then_some("o painel de arquivos não abre numa sessão de outro computador")
}

fn resolve_files_root(
    state: &AppState,
    id: SessionId,
) -> Result<(std::path::PathBuf, files::Context), String> {
    let session = state
        .sessions
        .get(id)
        .ok_or_else(|| format!("sessão não encontrada: {id}"))?;
    if let Some(why) = files_root_refused(&session.kind) {
        return Err(why.to_string());
    }
    if let Some(wt) = session.worktree {
        let root = repo::canonicalize_or(&wt.path);
        return Ok((
            root,
            files::Context::AgentWorktree {
                base_ref: wt.base_ref,
            },
        ));
    }
    let pid = state
        .pty_pool
        .leader_pid(id)
        .ok_or("a sessão não tem um processo ativo")?;
    let cwd = repo::process_cwd(pid).ok_or("não foi possível ler o diretório da sessão")?;
    match files::find_repo_root(&cwd) {
        Some(root) => Ok((repo::canonicalize_or(&root), files::Context::Repo)),
        None => Ok((repo::canonicalize_or(&cwd), files::Context::OutsideRepo)),
    }
}

/// Alias materializado + nome do tmux invisível de uma sessão SSH — o par que o
/// backend SFTP usa para abrir o canal na conexão multiplexada e para achar o
/// cwd remoto (`pane_current_path`). `None` quando a sessão não é SSH.
fn ssh_alias_tmux(state: &AppState, id: SessionId) -> Option<(String, String)> {
    let session = state.sessions.get(id)?;
    let SessionKind::Ssh { host_id } = &session.kind else {
        return None;
    };
    let hosts = state.store.load_hosts().ok()?;
    let alias = hosts.iter().find(|h| &h.id == host_id)?.alias.clone();
    let install = crate::ssh::tmux::install_id(&state.store).ok()?;
    let name = crate::ssh::tmux::session_name(&install, id);
    Some((alias, name))
}

type RemoteTarget = (files::remote::SharedRemoteFiles, String, String);

/// Despacho por tipo de sessão, SÍNCRONO e sem rede: `None` = sessão local
/// (segue o `FilesManager`); `Some(Ok((gestor, alias, tmux)))` = alvo remoto
/// (o painel é montado depois, fora da thread do executor); `Some(Err)` = SSH
/// cujo host não resolveu. Extrai só dados `Send` para que nada de `State` seja
/// segurado através do `.await` do build.
fn remote_target(state: &AppState, id: SessionId) -> Option<Result<RemoteTarget, String>> {
    let session = state.sessions.get(id)?;
    if !matches!(session.kind, SessionKind::Ssh { .. }) {
        return None;
    }
    match ssh_alias_tmux(state, id) {
        Some((alias, tmux)) => Some(Ok((
            std::sync::Arc::clone(&state.remote_files),
            alias,
            tmux,
        ))),
        None => Some(Err("host da sessão SSH não encontrado".to_string())),
    }
}

/// Monta (ou reusa) o painel remoto FORA da thread do command: `build_panel`
/// abre o canal SFTP e faz o handshake — rede pura, que não pode congelar um
/// worker do Tokio. `spawn_blocking` + `ConnectTimeout` no ssh cobrem host morto.
async fn open_remote_panel(
    remote_files: files::remote::SharedRemoteFiles,
    id: SessionId,
    alias: String,
    tmux: String,
) -> Result<std::sync::Arc<files::remote::RemotePanel>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        remote_files.ensure(id, || files::remote::build_panel(&alias, Some(&tmux)))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Teardown único do painel de arquivos: derruba o painel local, o remoto (SFTP)
/// e a sessão de LSP da fatia 3, num só lugar. Chamado por todos os sites que
/// encerram um painel — a lição do watcher órfão, terceira aparição.
fn close_files_panel(state: &AppState, id: SessionId) {
    state.files.close(id);
    state.remote_files.close(id);
    state.lsp.close_session(id);
}

/// Roda uma operação do painel remoto fora da thread do command (as chamadas
/// SFTP/exec são de rede — nunca podem travar a UI). `spawn_blocking` mantém o
/// core responsivo, mesmo padrão do docker-over-ssh.
async fn on_remote<T, F>(
    panel: std::sync::Arc<files::remote::RemotePanel>,
    f: F,
) -> Result<T, String>
where
    F: FnOnce(&files::remote::RemotePanel) -> T + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || f(&panel))
        .await
        .map_err(|e| e.to_string())
}

fn is_ssh_session(state: &AppState, id: SessionId) -> bool {
    matches!(
        state.sessions.get(id).map(|s| s.kind),
        Some(SessionKind::Ssh { .. })
    )
}

fn workspace_side_view(state: &AppState, workspace: layout::WorkspaceId) -> Option<String> {
    state
        .layout
        .state()
        .workspaces
        .into_iter()
        .find(|w| w.id == workspace)
        .and_then(|w| w.side_view)
}

fn session_side_view(state: &AppState, session: SessionId) -> Option<String> {
    let workspace = state.layout.workspace_of_session(session)?;
    workspace_side_view(state, workspace)
}

fn close_orphaned_files_panel(state: &AppState, previous: Option<String>, keep: Option<&str>) {
    let Some(prev) = previous else {
        return;
    };
    if keep == Some(prev.as_str()) {
        return;
    }
    if let Some(id) = prev
        .strip_prefix(layout::VIEW_FILES_PREFIX)
        .and_then(|s| s.parse::<SessionId>().ok())
    {
        // Aba de editor aberta usa o mesmo painel (watcher, LSP): fica vivo.
        if !state.layout.has_editor_tabs(id) {
            close_files_panel(state, id);
        }
    }
}

fn docker_screen_open(snapshot: &layout::LayoutState) -> bool {
    snapshot.workspaces.iter().any(|w| {
        w.side_view
            .as_deref()
            .is_some_and(|v| v.starts_with(layout::VIEW_DOCKER_PREFIX))
    })
}

/// O shell e os logs remotos da tela de Docker moram nela: sem tela de Docker
/// aberta em workspace nenhum, os `docker exec`/`logs -f` dela morrem
/// (process group inteiro). Chamado de `emit_layout`, por onde passa toda
/// mudança de layout.
fn release_docker_screen_sessions(state: &AppState, snapshot: &layout::LayoutState) {
    if docker_screen_open(snapshot) {
        return;
    }
    for id in state.docker.screen_sessions() {
        state.sessions.dispose(&state.pty_pool, id);
    }
    state.docker.forget_screen_sessions();
}

/// Uma aba de conteúdo fechou: solta o que só ela segurava — o `docker logs
/// -f` do container, o painel de arquivos/LSP da sessão do editor.
fn release_content_view(state: &AppState, view: &str) {
    let still_open = state
        .layout
        .state()
        .workspaces
        .iter()
        .flat_map(|w| w.tabs.iter())
        .any(|t| t.view.as_deref() == Some(view));
    if still_open {
        return;
    }
    // O seguidor de logs é solto pelo `emit_layout` (vale para todo caminho
    // que tira a aba, não só este).
    if let Some(session) = layout::editor_view_session(view) {
        let files_open = state
            .layout
            .state()
            .workspaces
            .iter()
            .any(|w| w.side_view.as_deref() == Some(layout::files_view(session).as_str()));
        if !files_open && !state.layout.has_editor_tabs(session) {
            close_files_panel(state, session);
        }
    }
}

#[tauri::command]
async fn open_files_panel(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<String, String> {
    let root = match remote_target(&state, id) {
        Some(t) => {
            let (rf, alias, tmux) = t?;
            open_remote_panel(rf, id, alias, tmux).await?.info().root
        }
        None => {
            // Abrir a tela segue a pasta de agora do pane: a raiz guardada que
            // ficou para trás (`cd` depois da primeira abertura) é trocada,
            // como no re-ancorar. Com a tela aberta a raiz não pula sozinha
            // (o chip de re-ancorar segue valendo), e com aba de editor desta
            // sessão também não: o caminho da aba passaria a ser outro arquivo.
            let followed = follow_live_files_root(&state, id);
            let (root, _ctx) = state
                .files
                .ensure(&app, id, || resolve_files_root(&state, id))?;
            if followed {
                state.files.emit_tree_reset(&app, id);
                state.files.emit_decorations(&app, id);
            }
            root.to_string_lossy().into_owned()
        }
    };
    // A mudança de sessão ativa vale para esta janela (S3b): depois do
    // último `await` (o guarda não é `Send`).
    let _in_window = layout::in_window(window.label());
    let new_view = layout::files_view(id);
    let previous = session_side_view(&state, id);
    state
        .layout
        .open_workspace_side_view(id, &new_view)
        .map_err(|e| e.to_string())?;
    close_orphaned_files_panel(&state, previous, Some(&new_view));
    emit_layout(&app, &state);
    Ok(root)
}

/// Larga a raiz guardada da tela de Arquivos se a sessão agora resolve outra
/// e não há aba de editor dela; o `ensure` seguinte semeia a nova. `true` se
/// largou. Sem raiz guardada, ou sem como ler a de agora, nada muda.
fn follow_live_files_root(state: &AppState, id: SessionId) -> bool {
    let Some((cached, _)) = state.files.info(id) else {
        return false;
    };
    let live = resolve_files_root(state, id).ok().map(|(root, _)| root);
    if !root_moved(&cached, live.as_deref(), state.layout.has_editor_tabs(id)) {
        return false;
    }
    close_files_panel(state, id);
    true
}

/// A regra do [`follow_live_files_root`], sem estado.
fn root_moved(cached: &std::path::Path, live: Option<&std::path::Path>, has_tabs: bool) -> bool {
    !has_tabs && live.is_some_and(|live| live != cached)
}

#[tauri::command]
async fn files_panel_info(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<files::PanelInfo, String> {
    if let Some(t) = remote_target(&state, id) {
        let (rf, alias, tmux) = t?;
        return Ok(open_remote_panel(rf, id, alias, tmux).await?.info());
    }
    let (root, context) = state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    // A raiz ancorada não segue o `cd` — é decisão, não descuido. Aqui só se
    // mede se ela ainda bate com o que a sessão resolveria agora, para a UI
    // poder oferecer o re-ancorar em vez de esperar que o usuário descubra o
    // botão sozinho. Falha de resolução (sessão sem líder, cwd ilegível) é
    // `None`: não se cutuca o usuário por causa de um estado transitório.
    let drifted_to = resolve_files_root(&state, id)
        .ok()
        .map(|(live, _)| live)
        .filter(|live| live != &root)
        .map(|live| live.to_string_lossy().into_owned());
    Ok(files::PanelInfo {
        root: root.to_string_lossy().into_owned(),
        kind: context.kind_str().to_string(),
        decorated: !matches!(context, files::Context::OutsideRepo),
        remote: false,
        host: None,
        drifted_to,
    })
}

#[tauri::command]
async fn files_list_dir(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
) -> Result<files::DirListing, String> {
    if let Some(t) = remote_target(&state, id) {
        let (rf, alias, tmux) = t?;
        let panel = open_remote_panel(rf, id, alias, tmux).await?;
        return on_remote(panel, move |p| p.list_dir(&path)).await?;
    }
    let (root, context) = state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    files::list_dir(&root, &path, &context)
}

#[tauri::command]
async fn files_read(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
    offset: Option<usize>,
) -> Result<files::FileContent, String> {
    if let Some(t) = remote_target(&state, id) {
        let (rf, alias, tmux) = t?;
        let panel = open_remote_panel(rf, id, alias, tmux).await?;
        let off = offset.unwrap_or(0);
        return on_remote(panel, move |p| p.read_file(&path, off)).await?;
    }
    let (root, _ctx) = state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    files::read_file(&root, &path, offset.unwrap_or(0))
}

#[tauri::command]
fn files_watch_dir(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
) -> Result<(), String> {
    // Sessão SSH não tem watcher: refresh é sob demanda. No-op sem tocar a rede.
    if is_ssh_session(&state, id) {
        return Ok(());
    }
    let (root, _ctx) = state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    let dir = files::resolve_within(&root, &path)?;
    if !dir.is_dir() {
        return Err("não é um diretório".into());
    }
    state.files.watch_dir(id, dir);
    Ok(())
}

#[tauri::command]
fn files_unwatch_dir(state: State<'_, AppState>, id: SessionId, path: String) {
    if is_ssh_session(&state, id) {
        return;
    }
    if let Some((root, _)) = state.files.info(id) {
        if let Ok(dir) = files::resolve_within(&root, &path) {
            state.files.unwatch_dir(id, dir);
        }
    }
}

/// Refresh explícito do painel remoto — o substituto do watcher. Invalida o
/// cache de listagem; a próxima leitura reconsulta o host. No-op no local (lá o
/// watcher já mantém a árvore viva).
#[tauri::command]
fn files_refresh(state: State<'_, AppState>, id: SessionId) {
    if let Some(panel) = state.remote_files.get(id) {
        if panel.is_dead() {
            // Canal SFTP morto: derruba o painel para a próxima op reconstruir
            // sobre a conexão remultiplexada — o botão "Atualizar" recupera de fato.
            state.remote_files.close(id);
        } else {
            panel.refresh();
        }
    }
}

#[tauri::command]
async fn files_reanchor(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<String, String> {
    // Re-ancorar troca a raiz: derruba tudo da raiz antiga (local + remoto + LSP)
    // e reconstrói na nova. Teardown unificado.
    close_files_panel(&state, id);
    if is_ssh_session(&state, id) {
        let (rf, alias, tmux) = match remote_target(&state, id) {
            Some(t) => t?,
            None => return Err("host da sessão SSH não encontrado".into()),
        };
        let panel = open_remote_panel(rf, id, alias, tmux).await?;
        let root = panel.info().root;
        state.files.emit_tree_reset(&app, id);
        let decos = on_remote(std::sync::Arc::clone(&panel), |p| p.decorations()).await?;
        files::emit_decorations_to(&app, id, decos);
        return Ok(root);
    }
    let (root, context) = resolve_files_root(&state, id)?;
    state.files.seed(&app, id, root.clone(), context);
    state.files.emit_tree_reset(&app, id);
    state.files.emit_decorations(&app, id);
    Ok(root.to_string_lossy().into_owned())
}

#[tauri::command]
async fn files_decorations(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<Vec<files::Decoration>, String> {
    if let Some(t) = remote_target(&state, id) {
        let (rf, alias, tmux) = t?;
        let panel = open_remote_panel(rf, id, alias, tmux).await?;
        return on_remote(panel, |p| p.decorations()).await;
    }
    state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    Ok(state.files.decorations(id))
}

#[tauri::command]
fn files_close(state: State<'_, AppState>, id: SessionId) {
    close_files_panel(&state, id);
}

#[tauri::command]
async fn files_write(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
    content: String,
    expected_hash: String,
) -> Result<files::write::WriteResult, String> {
    if let Some(t) = remote_target(&state, id) {
        let (rf, alias, tmux) = t?;
        let panel = open_remote_panel(rf, id, alias, tmux).await?;
        let rel = path.clone();
        let result = on_remote(std::sync::Arc::clone(&panel), move |p| {
            p.write(&rel, &content, &expected_hash)
        })
        .await??;
        if matches!(result, files::write::WriteResult::Written { .. }) {
            let rel = path.clone();
            let markers = on_remote(std::sync::Arc::clone(&panel), move |p| p.gutter(&rel)).await?;
            let decos = on_remote(panel, |p| p.decorations()).await?;
            files::emit_gutter_to(&app, id, path, markers);
            files::emit_decorations_to(&app, id, decos);
        }
        return Ok(result);
    }
    let (root, _ctx) = state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    let result = files::write::write_file(&root, &path, &content, &expected_hash)?;
    if let files::write::WriteResult::Written { hash } = &result {
        state.files.note_written(id, &path, hash);
        state.files.emit_gutter(&app, id, &path);
        state.files.emit_decorations(&app, id);
    }
    Ok(result)
}

#[tauri::command]
async fn files_create(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
    is_dir: bool,
) -> Result<(), String> {
    if let Some(t) = remote_target(&state, id) {
        let (rf, alias, tmux) = t?;
        let panel = open_remote_panel(rf, id, alias, tmux).await?;
        return on_remote(panel, move |p| p.create(&path, is_dir)).await?;
    }
    let (root, _ctx) = state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    files::write::create(&root, &path, is_dir)?;
    state.files.invalidate_index(id);
    Ok(())
}

#[tauri::command]
async fn files_rename(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    from: String,
    to: String,
) -> Result<(), String> {
    if let Some(t) = remote_target(&state, id) {
        let (rf, alias, tmux) = t?;
        let panel = open_remote_panel(rf, id, alias, tmux).await?;
        return on_remote(panel, move |p| p.rename(&from, &to)).await?;
    }
    let (root, _ctx) = state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    files::write::rename(&root, &from, &to)?;
    state.files.invalidate_index(id);
    Ok(())
}

#[tauri::command]
async fn files_delete(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
) -> Result<(), String> {
    if let Some(t) = remote_target(&state, id) {
        let (rf, alias, tmux) = t?;
        let panel = open_remote_panel(rf, id, alias, tmux).await?;
        return on_remote(panel, move |p| p.delete(&path)).await?;
    }
    let (root, _ctx) = state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    files::write::delete(&root, &path)?;
    state.files.invalidate_index(id);
    Ok(())
}

#[tauri::command]
async fn files_search(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    query: String,
    limit: Option<usize>,
) -> Result<files::search::SearchOutcome, String> {
    let cap = limit.unwrap_or(50).min(500);
    if let Some(t) = remote_target(&state, id) {
        let (rf, alias, tmux) = t?;
        let panel = open_remote_panel(rf, id, alias, tmux).await?;
        return on_remote(panel, move |p| p.search(&query, cap)).await;
    }
    state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    Ok(state.files.search(id, &query, cap))
}

#[tauri::command]
async fn files_gutter(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
) -> Result<Vec<files::gutter::GutterMarker>, String> {
    if let Some(t) = remote_target(&state, id) {
        let (rf, alias, tmux) = t?;
        let panel = open_remote_panel(rf, id, alias, tmux).await?;
        return on_remote(panel, move |p| p.gutter(&path)).await;
    }
    state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    Ok(state.files.gutter(id, &path))
}

#[derive(serde::Serialize)]
struct EditContent {
    text: String,
    hash: String,
}

#[tauri::command]
async fn files_edit_begin(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
) -> Result<EditContent, String> {
    if let Some(t) = remote_target(&state, id) {
        let (rf, alias, tmux) = t?;
        let panel = open_remote_panel(rf, id, alias, tmux).await?;
        let (text, hash) = on_remote(panel, move |p| p.edit_begin(&path)).await??;
        return Ok(EditContent { text, hash });
    }
    state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    let (text, hash) = state.files.edit_begin(id, &path)?;
    Ok(EditContent { text, hash })
}

#[tauri::command]
fn files_edit_end(state: State<'_, AppState>, id: SessionId) {
    if let Some(panel) = state.remote_files.get(id) {
        panel.set_open(None);
        return;
    }
    state.files.edit_end(id);
}

#[tauri::command]
async fn lsp_status(app: AppHandle, id: SessionId, path: String) -> Result<lsp::LspStatus, String> {
    off_main(app, move |app, state| {
        // LSP é local-only (fatia 3): sessão SSH nunca sobe server (o LSP remoto é a
        // fatia 4b). Guarda no core — não resolve raiz local nem spawna. UI espelha.
        if is_ssh_session(&state, id) {
            return Ok(lsp::LspStatus::Unsupported);
        }
        let (root, _ctx) = state
            .files
            .ensure(app, id, || resolve_files_root(&state, id))?;
        Ok(state.lsp.status(id, &path, &root))
    })
    .await?
}

#[tauri::command]
async fn lsp_open(
    app: AppHandle,
    id: SessionId,
    path: String,
    text: String,
    spawn: bool,
) -> Result<lsp::LspStatus, String> {
    off_main(app, move |app, state| {
        if is_ssh_session(&state, id) {
            return Ok(lsp::LspStatus::Unsupported);
        }
        let (root, _ctx) = state
            .files
            .ensure(app, id, || resolve_files_root(&state, id))?;
        files::resolve_within(&root, &path)?;
        Ok(state.lsp.open(app, id, &root, &path, &text, spawn))
    })
    .await?
}

#[tauri::command]
async fn lsp_retry(app: AppHandle, id: SessionId, path: String) -> Result<lsp::LspStatus, String> {
    off_main(app, move |app, state| {
        if is_ssh_session(&state, id) {
            return Ok(lsp::LspStatus::Unsupported);
        }
        let (root, _ctx) = state
            .files
            .ensure(app, id, || resolve_files_root(&state, id))?;
        files::resolve_within(&root, &path)?;
        Ok(state.lsp.retry(app, id, &root, &path))
    })
    .await?
}

fn managed_progress_emitter(app: &AppHandle) -> Arc<lsp::managed::ProgressEmit> {
    let app = app.clone();
    Arc::new(move |server_id: &str, progress: &lsp::managed::Progress| {
        let event = match progress {
            lsp::managed::Progress::Error { .. } => format!("lsp://managed/error/{server_id}"),
            _ => format!("lsp://managed/progress/{server_id}"),
        };
        let _ = app.emit(&event, progress);
    })
}

#[tauri::command]
fn lsp_managed_registry(state: State<'_, AppState>) -> Vec<lsp::managed::Card> {
    state.managed_lsp.registry_cards()
}

#[tauri::command]
async fn lsp_managed_consent(
    app: AppHandle,
    id: SessionId,
    server_id: String,
    decision: lsp::managed::consent::Decision,
    path: String,
) -> Result<lsp::LspStatus, String> {
    off_main(app, move |app, state| {
        if is_ssh_session(&state, id) {
            return Ok(lsp::LspStatus::Unsupported);
        }
        state.managed_lsp.record_decision(&server_id, decision)?;
        if decision == lsp::managed::consent::Decision::Accept {
            state
                .managed_lsp
                .start_download(&server_id, managed_progress_emitter(app))?;
        }
        let (root, _ctx) = state
            .files
            .ensure(app, id, || resolve_files_root(&state, id))?;
        Ok(state.lsp.status(id, &path, &root))
    })
    .await?
}

#[tauri::command]
async fn lsp_managed_download(
    app: AppHandle,
    id: SessionId,
    server_id: String,
    path: String,
) -> Result<lsp::LspStatus, String> {
    off_main(app, move |app, state| {
        if is_ssh_session(&state, id) {
            return Ok(lsp::LspStatus::Unsupported);
        }
        if state.managed_lsp.is_consented(&server_id) {
            state
                .managed_lsp
                .start_download(&server_id, managed_progress_emitter(app))?;
        }
        let (root, _ctx) = state
            .files
            .ensure(app, id, || resolve_files_root(&state, id))?;
        Ok(state.lsp.status(id, &path, &root))
    })
    .await?
}

#[tauri::command]
async fn lsp_managed_use_mine(
    app: AppHandle,
    server_id: String,
) -> Result<lsp::InstallHints, String> {
    off_main(app, move |_app, state| {
        state
            .managed_lsp
            .record_decision(&server_id, lsp::managed::consent::Decision::UseMine)?;
        Ok(state.lsp.install_hints(&server_id))
    })
    .await?
}

#[tauri::command]
fn lsp_managed_download_status(
    state: State<'_, AppState>,
    server_id: String,
) -> Option<lsp::managed::Progress> {
    state.managed_lsp.progress(&server_id)
}

#[tauri::command]
fn lsp_change(
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
    changes: Vec<lsp::document::ContentChange>,
) -> Result<(), String> {
    if let Some((root, _)) = state.files.info(id) {
        files::resolve_within(&root, &path)?;
    }
    state.lsp.change(id, &path, changes);
    Ok(())
}

#[tauri::command]
fn lsp_did_save(state: State<'_, AppState>, id: SessionId, path: String) {
    state.lsp.did_save(id, &path);
}

#[tauri::command]
fn lsp_close_doc(state: State<'_, AppState>, id: SessionId, path: String) {
    state.lsp.close_doc(id, &path);
}

/// Command síncrono do Tauri roda na main thread — a mesma que entrega
/// teclado, pintura e eventos ao webview. Qualquer espera ali (subprocesso
/// `git`/`ssh`/`docker`, pedido ao language server, varredura de disco)
/// congela a janela inteira: foi assim que digitar no editor travava, com o
/// completar esperando o server até 2,5 s. Trabalho que pode esperar roda
/// aqui, numa thread de `spawn_blocking`; a guarda
/// `blocking_commands_are_async` (testes deste arquivo) cobra isso.
///
/// O `State` sai do `AppHandle` dentro da tarefa: nada emprestado atravessa o
/// `.await`. Join que falhou (pânico na tarefa) vira erro de texto.
async fn off_main<T: Send + 'static>(
    app: AppHandle,
    f: impl FnOnce(&AppHandle, State<'_, AppState>) -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || f(&app, app.state::<AppState>()))
        .await
        .map_err(|e| format!("tarefa interrompida: {e}"))
}

/// [`off_main`] para quem não precisa do estado e responde vazio na falha.
async fn blocking_or_default<T: Default + Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .unwrap_or_default()
}

#[tauri::command]
async fn lsp_completion(
    app: AppHandle,
    id: SessionId,
    path: String,
    line: u32,
    character: u32,
) -> Vec<lsp::CompletionItem> {
    let lsp = Arc::clone(&app.state::<AppState>().lsp);
    blocking_or_default(move || lsp.completion(id, &path, line, character)).await
}

#[tauri::command]
async fn lsp_hover(
    app: AppHandle,
    id: SessionId,
    path: String,
    line: u32,
    character: u32,
) -> Option<lsp::Hover> {
    let lsp = Arc::clone(&app.state::<AppState>().lsp);
    blocking_or_default(move || lsp.hover(id, &path, line, character)).await
}

#[tauri::command]
async fn lsp_definition(
    app: AppHandle,
    id: SessionId,
    path: String,
    line: u32,
    character: u32,
) -> Vec<lsp::LocationIpc> {
    let lsp = Arc::clone(&app.state::<AppState>().lsp);
    blocking_or_default(move || lsp.definition(id, &path, line, character)).await
}

#[tauri::command]
async fn lsp_signature(
    app: AppHandle,
    id: SessionId,
    path: String,
    line: u32,
    character: u32,
) -> Option<lsp::SignatureHelp> {
    let lsp = Arc::clone(&app.state::<AppState>().lsp);
    blocking_or_default(move || lsp.signature(id, &path, line, character)).await
}

#[tauri::command]
fn close_side_view(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace_id: layout::WorkspaceId,
) -> Result<(), String> {
    let previous = workspace_side_view(&state, workspace_id);
    state
        .layout
        .close_side_view(workspace_id)
        .map_err(|e| e.to_string())?;
    close_orphaned_files_panel(&state, previous, None);
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn set_side_view_expanded(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace_id: layout::WorkspaceId,
    expanded: bool,
) -> Result<(), String> {
    state
        .layout
        .set_side_view_expanded(workspace_id, expanded)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn set_side_view_ratio(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace_id: layout::WorkspaceId,
    ratio: f64,
    commit: bool,
) -> Result<(), String> {
    state
        .layout
        .set_side_view_ratio(workspace_id, ratio, commit)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
async fn worktree_stage(
    state: State<'_, AppState>,
    id: SessionId,
    paths: Vec<String>,
) -> Result<(), String> {
    let ctx = session_repo_context(&state, id)?;
    worktree::ops::stage(&ctx.path, &paths)
}

#[tauri::command]
async fn worktree_unstage(
    state: State<'_, AppState>,
    id: SessionId,
    paths: Vec<String>,
) -> Result<(), String> {
    let ctx = session_repo_context(&state, id)?;
    worktree::ops::unstage(&ctx.path, &paths)
}

#[tauri::command]
async fn worktree_discard(
    state: State<'_, AppState>,
    id: SessionId,
    paths: Vec<String>,
) -> Result<(), String> {
    let ctx = session_repo_context(&state, id)?;
    worktree::ops::discard(&ctx.path, &paths)
}

#[tauri::command]
async fn worktree_commit(
    state: State<'_, AppState>,
    id: SessionId,
    message: String,
) -> Result<(), String> {
    let ctx = session_repo_context(&state, id)?;
    worktree::ops::commit(&ctx.path, &message)
}

/// Mesmas regras do `worktree_commit`; recusa amend de commit já publicado
/// (em qualquer ref remota) e, em sessão de worktree, do próprio base.
#[tauri::command]
async fn worktree_commit_amend(
    state: State<'_, AppState>,
    id: SessionId,
    message: String,
) -> Result<(), AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    // Sessão de worktree: HEAD no base salvo na criação = nada da sessão.
    let base = state
        .sessions
        .get(id)
        .and_then(|s| s.worktree)
        .map(|wt| wt.base_ref);
    let path = ctx.path;
    forge_blocking(move || worktree::ops::commit_amend(&path, &message, base.as_deref())).await
}

/// Rede por clique do usuário (como `session_fetch`), não ação automática.
#[tauri::command]
async fn worktree_pull(state: State<'_, AppState>, id: SessionId) -> Result<u64, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    forge_blocking(move || worktree::ops::pull(&path)).await
}

#[tauri::command]
async fn worktree_hunk_action(
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
    scope: worktree::diff::DiffScope,
    hunk_index: usize,
    header: String,
    action: worktree::ops::HunkAction,
) -> Result<(), AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    forge_blocking(move || {
        worktree::ops::hunk_action(
            &ctx.path,
            &ctx.base_ref,
            &path,
            scope,
            hunk_index,
            &header,
            action,
        )
    })
    .await
}

#[tauri::command]
async fn worktree_push(state: State<'_, AppState>, id: SessionId) -> Result<String, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    worktree::ops::push(&ctx.path)
}

#[tauri::command]
async fn worktree_merge_preview(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<worktree::ops::MergePreview, AppError> {
    let wt = session_worktree(&state, id).map_err(session_setup_error)?;
    worktree::ops::merge_preview(&wt.path)
}

#[tauri::command]
async fn worktree_merge_materialize(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<(), AppError> {
    let wt = session_worktree(&state, id).map_err(session_setup_error)?;
    worktree::ops::materialize_conflict(&wt.path)
}

#[tauri::command]
async fn worktree_merge_into_base(
    state: State<'_, AppState>,
    id: SessionId,
    strategy: worktree::ops::MergeStrategy,
    message: Option<String>,
) -> Result<String, AppError> {
    let wt = session_worktree(&state, id).map_err(session_setup_error)?;
    worktree::ops::merge_into_base(&wt.path, strategy, message.as_deref())
}

fn session_setup_error(detail: String) -> AppError {
    AppError::new("session.unavailable").with("detail", detail)
}

async fn forge_blocking<T, F>(f: F) -> Result<T, AppError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, AppError> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| AppError::new("forge.task_failed").with("detail", e.to_string()))?
}

#[tauri::command]
async fn forge_status(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<Option<forge::ForgeStatus>, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let root = ctx.path.clone();
    let branch = repo::branch(&ctx.path);
    forge_blocking(move || Ok(forge::status(&root, branch.as_deref()))).await
}

#[tauri::command]
async fn forge_pr_for_session(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<Option<forge::PullRequest>, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let Some(branch) = repo::branch(&ctx.path) else {
        return Ok(None);
    };
    let path = ctx.path;
    forge_blocking(move || forge::pr_for_branch(&path, &branch)).await
}

#[tauri::command]
async fn forge_pr_comments(
    state: State<'_, AppState>,
    id: SessionId,
    number: u64,
) -> Result<Vec<forge::ReviewComment>, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    forge_blocking(move || forge::pr_comments(&path, number)).await
}

#[tauri::command]
async fn forge_create_pr(
    state: State<'_, AppState>,
    id: SessionId,
    title: String,
    body: String,
) -> Result<forge::PullRequest, AppError> {
    let wt = session_worktree(&state, id).map_err(session_setup_error)?;
    let path = wt.path.clone();
    forge_blocking(move || forge::create_pr(&path, &title, &body)).await
}

#[tauri::command]
async fn forge_pr_list(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<Vec<forge::PullRequest>, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    forge_blocking(move || forge::pr_list(&path)).await
}

/// Limite deliberado: 10 runs. O painel responde "e agora?", não é um histórico
/// de CI — e cada item a mais é rede e processo competindo com os agentes.
const WORKFLOW_RUN_LIMIT: u32 = 10;

/// `fresh` distingue as duas chamadas: o painel ABERTO precisa do estado real
/// (senão o poll mostraria o mesmo retrato pela vida do cache), e o
/// pré-carregamento aceita o cache — é ele que faz o painel abrir instantâneo
/// sem gastar um processo `gh` por troca de aba.
#[tauri::command]
async fn forge_workflow_runs(
    state: State<'_, AppState>,
    id: SessionId,
    fresh: bool,
) -> Result<Option<Vec<forge::WorkflowRun>>, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    forge_blocking(move || {
        if fresh {
            forge::workflow_runs_fresh(&path, WORKFLOW_RUN_LIMIT)
        } else {
            forge::workflow_runs_cached(&path, WORKFLOW_RUN_LIMIT)
        }
    })
    .await
}

#[tauri::command]
async fn forge_workflow_jobs(
    state: State<'_, AppState>,
    id: SessionId,
    run_id: u64,
) -> Result<Vec<forge::WorkflowJob>, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    forge_blocking(move || forge::workflow_jobs(&path, run_id)).await
}

/// Log de um job (`gh run view --job <id> --log`), com teto e redação.
#[tauri::command]
async fn forge_run_log(
    state: State<'_, AppState>,
    id: SessionId,
    job_id: u64,
) -> Result<forge::RunLog, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    forge_blocking(move || forge::github::run_log(&path, job_id)).await
}

/// VERMELHO: só a UI chama, depois da confirmação (como `forge_pr_merge`).
/// `gh run rerun` digitado por agente cai no classificador de aprovações.
#[tauri::command]
async fn forge_run_rerun(
    state: State<'_, AppState>,
    id: SessionId,
    run_id: u64,
    failed_only: bool,
) -> Result<(), AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    forge_blocking(move || forge::github::run_rerun(&path, run_id, failed_only)).await
}

/// Sessão do TYBA cujo worktree está na branch `head` do PR, no mesmo repo da
/// sessão que perguntou. Nome de branch sozinho não basta: um fork pode criar
/// uma `tyba/<slug>-<sufixo>` igual, então PR cujo head não é do próprio repo
/// (`own_head`) nunca liga — e sem `repo_root` de quem pergunta também não.
fn pr_session_link(
    sessions: &[session::Session],
    repo_root: Option<&std::path::Path>,
    head: &str,
    own_head: bool,
) -> Option<forge::prs::PrSessionLink> {
    let root = repo_root.filter(|_| own_head)?;
    let s = sessions.iter().find(|s| {
        s.worktree.as_ref().is_some_and(|wt| wt.branch == head)
            && s.repo_root.as_deref() == Some(root)
    })?;
    let agent = match &s.kind {
        session::SessionKind::Agent { runner } => Some(match runner {
            session::AgentRunnerKind::ClaudeCode => "claude".to_string(),
            session::AgentRunnerKind::Codex => "codex".to_string(),
            session::AgentRunnerKind::Opencode => "opencode".to_string(),
            session::AgentRunnerKind::Custom(name) => name.clone(),
        }),
        _ => None,
    };
    Some(forge::prs::PrSessionLink {
        session: s.id,
        title: s.title.clone(),
        agent,
    })
}

/// Mudou algo na forja depois de uma revalidação em segundo plano (SWR): a UI
/// relê pelo cache. Payload: [`forge::prs::ForgeChange`].
const EVENT_FORGE_CHANGED: &str = "forge://changed";

fn forge_notify(app: AppHandle) -> forge::prs::Notify {
    std::sync::Arc::new(move |change| {
        let _ = app.emit(EVENT_FORGE_CHANGED, change);
    })
}

/// Lista rica de PRs. `None` = a forja não tem lista rica (GitLab, sem `gh`).
/// O vínculo com sessão é preenchido aqui, fora do cache da forja.
#[tauri::command]
async fn forge_pr_page(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    filter: forge::prs::PrFilter,
    fresh: bool,
    limit: Option<u32>,
) -> Result<Option<forge::prs::PrPage>, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let repo_root = state.sessions.get(id).and_then(|s| s.repo_root);
    let sessions = state.sessions.list();
    let path = ctx.path;
    let notify = forge_notify(app);
    let mut page =
        forge_blocking(move || forge::prs::page(&path, filter, limit, fresh, notify)).await?;
    if let Some(page) = page.as_mut() {
        for item in page.items.iter_mut().chain(page.recent_merged.iter_mut()) {
            item.session =
                pr_session_link(&sessions, repo_root.as_deref(), &item.head, item.own_head);
        }
    }
    Ok(page)
}

#[tauri::command]
async fn forge_pr_detail(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    number: u64,
    fresh: bool,
) -> Result<Option<forge::prs::PrDetail>, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let repo_root = state.sessions.get(id).and_then(|s| s.repo_root);
    let sessions = state.sessions.list();
    let path = ctx.path;
    let notify = forge_notify(app);
    let mut detail =
        forge_blocking(move || forge::prs::detail(&path, number, fresh, notify)).await?;
    if let Some(detail) = detail.as_mut() {
        detail.session = pr_session_link(
            &sessions,
            repo_root.as_deref(),
            &detail.head,
            detail.own_head,
        );
    }
    Ok(detail)
}

/// VERMELHO: só a UI chama, depois da confirmação (como `forge_create_pr`).
/// Agente não alcança command do Tauri; `gh pr review` digitado por agente cai
/// no classificador de aprovações, que sempre pergunta.
#[tauri::command]
async fn forge_pr_review(
    state: State<'_, AppState>,
    id: SessionId,
    number: u64,
    event: forge::prs::PrReviewEvent,
    body: String,
    head_sha: String,
) -> Result<(), AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    forge_blocking(move || forge::prs::review(&path, number, event, &body, &head_sha)).await
}

/// VERMELHO: só a UI chama, depois da confirmação. Ver [`forge::prs::merge`].
#[tauri::command]
async fn forge_pr_merge(
    state: State<'_, AppState>,
    id: SessionId,
    number: u64,
    strategy: forge::prs::PrMergeStrategy,
    head_sha: String,
) -> Result<(), AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    forge_blocking(move || forge::prs::merge(&path, number, strategy, &head_sha)).await
}

/// "Checkout" de um PR no checkout do próprio usuário, em HEAD destacado.
/// Só a UI chama, depois da confirmação. Recusa árvore suja, o worktree de
/// uma sessão e a pasta de outra sessão viva (lá o caminho é
/// [`forge_pr_open_session`]). Ver `forge::local`.
#[tauri::command]
async fn forge_pr_checkout(
    state: State<'_, AppState>,
    id: SessionId,
    number: u64,
    head_sha: String,
) -> Result<(), AppError> {
    let session = state
        .sessions
        .get(id)
        .ok_or_else(|| session_setup_error(format!("sessão não encontrada: {id}")))?;
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    if pr_checkout_in_worktree(&session, &path, &state.sessions.list()) {
        return Err(AppError::new("forge.pr_checkout_in_worktree"));
    }
    forge_blocking(move || forge::local::checkout(&path, number, &head_sha)).await
}

/// O checkout cairia num worktree do TYBA: o da própria sessão ou, para um
/// shell comum que entrou (`cd`) num worktree gerido — ou um shell de PR
/// retomado depois de reiniciar, que perde o `worktree` —, o caminho do repo.
/// Ou cairia debaixo de outra sessão viva: um agente in-place
/// (`attach_agent_session`/`resume_agent_session`) trabalha na pasta do próprio
/// usuário, que não é gerida, e trocar o checkout ali muda os arquivos sob ele.
fn pr_checkout_in_worktree(
    session: &Session,
    repo_path: &std::path::Path,
    sessions: &[Session],
) -> bool {
    if session.worktree.is_some() || worktree::is_managed(repo_path) {
        return true;
    }
    let repo_path = repo::canonicalize_or(repo_path);
    sessions.iter().any(|s| {
        s.id != session.id
            && !matches!(
                s.status,
                SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
            )
            && s.worktree
                .as_ref()
                .is_some_and(|wt| repo::canonicalize_or(&wt.path).starts_with(&repo_path))
    })
}

/// Sessão do TYBA que já abriu o PR `number` no repo `main` NESTE head: shell
/// viva num worktree `tyba/pr/<n>-<8 hex>` (criado por [`forge_pr_open_session`])
/// cujo `base_ref` é `head_sha`. Um PR que recebeu force-push depois ganha
/// worktree novo, em vez de cair no antigo.
fn pr_open_session(
    sessions: &[session::Session],
    main: &std::path::Path,
    number: u64,
    head_sha: &str,
) -> Option<session::Session> {
    sessions
        .iter()
        .find(|s| {
            s.repo_root.as_deref() == Some(main)
                && matches!(s.kind, SessionKind::Shell)
                && !matches!(
                    s.status,
                    SessionStatus::Exited { .. } | SessionStatus::Failed { .. }
                )
                && s.worktree.as_ref().is_some_and(|wt| {
                    worktree::is_pr_branch(&wt.branch, number)
                        && wt.base_ref.eq_ignore_ascii_case(head_sha)
                })
        })
        .cloned()
}

/// "Abrir no TYBA" para um PR sem sessão: busca o head do PR e abre uma sessão
/// de shell num worktree NOVO e isolado, sem tocar no checkout do usuário. Se
/// uma sessão já abriu este PR, devolve ela. Só a UI chama, depois da
/// confirmação. Ver `forge::local`.
#[tauri::command]
async fn forge_pr_open_session(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    number: u64,
    head_sha: String,
    cols: u16,
    rows: u16,
) -> Result<Session, AppError> {
    let _ = wait_for_boot(Arc::clone(&state.boot)).await;
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    if let Ok(main) = worktree::main_repo_of(&path) {
        let main = repo::canonicalize_or(&main);
        if let Some(existing) = pr_open_session(&state.sessions.list(), &main, number, &head_sha) {
            return Ok(existing);
        }
    }
    let prepared =
        forge_blocking(move || forge::local::open_worktree(&path, number, &head_sha)).await?;
    let handle = app.clone();
    // Sem `run_setup_if_consented`: o script de setup veio com o PR, não é o
    // que o usuário consentiu.
    state
        .sessions
        .create_shell_session(
            app.clone(),
            &state.pty_pool,
            CreateSessionOpts {
                kind: SessionKind::Shell,
                title: Some(format!("PR #{number}")),
                cwd: None,
                cols,
                rows,
                worktree_task: None,
                attach_existing: false,
                shell: None,
                inherit_cwd_from: None,
                initial_prompt: None,
                agent_model: None,
                agent_command: None,
                prepared_worktree: Some(prepared),
                account_profile: None,
                profile_mode: None,
            },
            move |sid| session_exited(&handle, sid),
        )
        .map_err(|e| session_setup_error(e.to_string()))
}

/// Abre um arquivo do worktree como TEXTO — nunca "executa" o arquivo.
/// `open <arquivo>`/`xdg-open` rodariam um script/app deixado por um
/// agente no worktree com um clique; aqui só editor configurado ou
/// visualizador de texto. Path do webview: resolve dentro do worktree
/// e recusa qualquer coisa fora.
fn open_path_in_editor(full: std::path::PathBuf, editor: Option<String>) -> Result<(), String> {
    let gui_editor = editor
        .filter(|id| !id.is_empty())
        .and_then(|id| editor::detect().into_iter().find(|e| e.id == id))
        .filter(|e| !e.terminal);
    let mut cmd = match gui_editor {
        Some(e) => {
            let mut c = std::process::Command::new(e.path);
            c.arg(&full);
            c
        }
        None => {
            #[cfg(target_os = "macos")]
            {
                let mut c = std::process::Command::new("open");
                c.arg("-t").arg(&full);
                c
            }
            #[cfg(not(target_os = "macos"))]
            {
                return Err(
                    "configure um editor em Settings → Geral pra abrir arquivos".to_string()
                );
            }
        }
    };
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("não deu pra abrir o arquivo: {e}"))?;
    // Reap fora do caminho do comando: opener sai rápido, mas Child
    // largado vira zumbi no Unix.
    std::thread::Builder::new()
        .name("open-file-reap".into())
        .spawn(move || {
            let _ = child.wait();
        })
        .ok();
    Ok(())
}

#[tauri::command]
async fn open_worktree_file(
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
    editor: Option<String>,
) -> Result<(), String> {
    let wt = session_worktree(&state, id)?;
    let root = wt
        .path
        .canonicalize()
        .map_err(|e| format!("worktree inacessível: {e}"))?;
    let full = root
        .join(&path)
        .canonicalize()
        .map_err(|e| format!("arquivo inacessível: {e}"))?;
    if !full.starts_with(&root) {
        return Err("arquivo fora do worktree".into());
    }
    open_path_in_editor(full, editor)
}

#[tauri::command]
async fn files_open_external(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
    editor: Option<String>,
) -> Result<(), String> {
    // Arquivo remoto não tem caminho local para o editor externo — o botão some
    // no painel remoto; aqui só barramos o caso por segurança.
    if is_ssh_session(&state, id) {
        return Err("arquivo remoto não tem caminho local para o editor externo".into());
    }
    let (root, _ctx) = state
        .files
        .ensure(&app, id, || resolve_files_root(&state, id))?;
    let full = files::resolve_within(&root, &path)?;
    let (_file, real) = files::open_verified(&root, &full)?;
    open_path_in_editor(real, editor)
}

#[tauri::command]
async fn lsp_open_external(path: String, editor: Option<String>) -> Result<(), String> {
    let full = std::path::PathBuf::from(&path);
    if !full.is_absolute() {
        return Err("caminho de goto-def não é absoluto".into());
    }
    let real = full
        .canonicalize()
        .map_err(|e| format!("arquivo inacessível: {e}"))?;
    open_path_in_editor(real, editor)
}

/// Caminho absoluto de um arquivo local que existe, já canônico. É o que o
/// ⌘-clique num caminho do terminal pode abrir fora da raiz da sessão.
fn local_file_outside_root(path: &str) -> Result<std::path::PathBuf, String> {
    let asked = std::path::Path::new(path);
    if !asked.is_absolute() {
        return Err(format!("arquivo não encontrado: {path}"));
    }
    let real = asked
        .canonicalize()
        .map_err(|e| format!("arquivo inacessível: {e}"))?;
    if !real.is_file() {
        return Err(format!("não é um arquivo: {path}"));
    }
    Ok(real)
}

/// ⌘-clique num caminho do terminal que a tela de Arquivos recusou por estar
/// fora da raiz da sessão: abre no editor externo, como texto (ver
/// `open_path_in_editor`). Sessão remota não tem esse arquivo aqui — o caminho
/// é do outro host —, então é recusada.
#[tauri::command]
async fn terminal_open_path_external(
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
    editor: Option<String>,
) -> Result<(), String> {
    if is_ssh_session(&state, id) || remote_target(&state, id).is_some() {
        return Err("arquivo de sessão remota não abre no editor externo".into());
    }
    // Local daqui em diante: `~/x` escrito no terminal é o home desta máquina.
    let path = files::expand_local_home(&path, ssh::home_dir().as_deref());
    open_path_in_editor(local_file_outside_root(&path)?, editor)
}

#[tauri::command]
async fn session_diff(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<worktree::diff::SessionDiff, String> {
    let ctx = session_repo_context(&state, id)?;
    worktree::diff::session_diff(&ctx.path, &ctx.base_ref)
}

#[tauri::command]
async fn session_diff_hunks(
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
    scope: worktree::diff::DiffScope,
    old_path: Option<String>,
) -> Result<worktree::diff::FileHunks, String> {
    let ctx = session_repo_context(&state, id)?;
    worktree::diff::file_hunks(&ctx.path, &ctx.base_ref, scope, &path, old_path.as_deref())
}

#[tauri::command]
async fn session_conflicts(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<Option<worktree::conflicts::ConflictState>, String> {
    let ctx = session_repo_context(&state, id)?;
    worktree::conflicts::session_conflicts(&ctx.path)
}

#[tauri::command]
async fn session_conflict_choose(
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
    side: String,
) -> Result<(), AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    worktree::conflicts::choose_side(&ctx.path, &path, &side)
}

#[tauri::command]
async fn session_conflict_mark_resolved(
    state: State<'_, AppState>,
    id: SessionId,
    path: String,
) -> Result<(), AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    worktree::conflicts::mark_resolved(&ctx.path, &path)
}

#[tauri::command]
async fn session_branches(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<worktree::branches::BranchList, String> {
    let ctx = session_repo_context(&state, id)?;
    worktree::branches::list(&ctx.path)
}

#[tauri::command]
async fn session_fetch(state: State<'_, AppState>, id: SessionId) -> Result<(), String> {
    let ctx = session_repo_context(&state, id)?;
    worktree::branches::fetch(&ctx.path)
}

#[tauri::command]
async fn suggest_commit_message(
    state: State<'_, AppState>,
    id: SessionId,
    agent: String,
    lang: String,
) -> Result<String, AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    agent::suggest::suggest_commit_message(&ctx.path, &agent, &lang)
}

#[tauri::command]
async fn session_checkout(
    state: State<'_, AppState>,
    id: SessionId,
    branch: String,
    is_remote: bool,
) -> Result<(), AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    worktree::branches::checkout(&ctx.path, &branch, is_remote)
}

#[tauri::command]
async fn session_branch_diff(
    state: State<'_, AppState>,
    id: SessionId,
    branch: String,
) -> Result<worktree::diff::SessionDiff, String> {
    worktree::branches::validate_ref_name(&branch)?;
    let ctx = session_repo_context(&state, id)?;
    let base = worktree::branches::default_base(&ctx.path);
    let merge_base = worktree::branches::merge_base(&ctx.path, &base, &branch)?;
    worktree::diff::branch_diff(&ctx.path, &merge_base, &branch)
}

#[tauri::command]
async fn session_branch_hunks(
    state: State<'_, AppState>,
    id: SessionId,
    branch: String,
    path: String,
    old_path: Option<String>,
) -> Result<worktree::diff::FileHunks, String> {
    worktree::branches::validate_ref_name(&branch)?;
    let ctx = session_repo_context(&state, id)?;
    let base = worktree::branches::default_base(&ctx.path);
    let merge_base = worktree::branches::merge_base(&ctx.path, &base, &branch)?;
    worktree::diff::range_file_hunks(
        &ctx.path,
        &format!("{merge_base}..{branch}"),
        &path,
        old_path.as_deref(),
    )
}

/// As árvores do turno `seq` da sessão, só enquanto ele for o último que
/// fechou com diff.
fn turn_trees(state: &AppState, id: SessionId, seq: u64) -> Result<agent::turn::TurnTrees, String> {
    state
        .sessions
        .turns
        .trees_of(id, seq)
        .ok_or_else(|| "o diff deste turno não está mais disponível".to_string())
}

/// "Ver diff do turno": todos os arquivos que mudaram entre o prompt e o fim
/// do último turno. Só lê as duas árvores guardadas; nada da pasta de agora.
#[tauri::command]
async fn session_turn_diff(
    state: State<'_, AppState>,
    id: SessionId,
    seq: u64,
) -> Result<Vec<worktree::diff::FileDiff>, String> {
    turn_trees(&state, id, seq)?
        .files(agent::turn::DIFF_MAX)
        .ok_or_else(|| "não deu para ler o diff deste turno".to_string())
}

/// Os trechos de um arquivo do diff do último turno.
#[tauri::command]
async fn session_turn_hunks(
    state: State<'_, AppState>,
    id: SessionId,
    seq: u64,
    path: String,
    old_path: Option<String>,
) -> Result<worktree::diff::FileHunks, String> {
    turn_trees(&state, id, seq)?
        .file_hunks(&path, old_path.as_deref(), agent::turn::DIFF_MAX)
        .ok_or_else(|| "não deu para ler o diff deste turno".to_string())
}

/// Uma página do histórico do repo da sessão (aba "git · histórico"). Tudo
/// fora da main thread e do runtime (`off_main`): resolver o repo da sessão e
/// o `log` esperam processo, e num repo grande são dezenas de ms.
#[tauri::command]
async fn repo_log(
    app: AppHandle,
    id: SessionId,
    filter: worktree::log::LogFilter,
    cursor: Option<worktree::log::LogCursor>,
    limit: Option<usize>,
) -> Result<worktree::log::LogPage, String> {
    off_main(app, move |_, state| {
        let ctx = session_repo_context(&state, id)?;
        worktree::log::log_page(
            &ctx.path,
            &filter,
            cursor.as_ref(),
            limit.unwrap_or(worktree::log::PAGE_DEFAULT),
        )
    })
    .await?
}

#[tauri::command]
async fn repo_commit_detail(
    app: AppHandle,
    id: SessionId,
    sha: String,
) -> Result<worktree::log::CommitDetail, String> {
    off_main(app, move |_, state| {
        let ctx = session_repo_context(&state, id)?;
        worktree::log::commit_detail(&ctx.path, &sha)
    })
    .await?
}

#[tauri::command]
async fn repo_commit_hunks(
    app: AppHandle,
    id: SessionId,
    sha: String,
    path: String,
    old_path: Option<String>,
) -> Result<worktree::diff::FileHunks, String> {
    off_main(app, move |_, state| {
        let ctx = session_repo_context(&state, id)?;
        worktree::log::commit_hunks(&ctx.path, &sha, &path, old_path.as_deref())
    })
    .await?
}

/// Checkout/cherry-pick/revert de um commit do histórico. Só a UI chama, por
/// clique; árvore suja exige `allow_dirty` (a UI confirmou antes).
#[tauri::command]
async fn repo_commit_action(
    app: AppHandle,
    id: SessionId,
    sha: String,
    action: worktree::log::CommitAction,
    allow_dirty: bool,
) -> Result<(), AppError> {
    off_main(app, move |_, state| {
        let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
        worktree::log::apply_commit_action(&ctx.path, &sha, action, allow_dirty)
    })
    .await
    .map_err(|e| AppError::new("history.failed").with("detail", e))?
}

#[tauri::command]
async fn repo_log_stats(
    app: AppHandle,
    id: SessionId,
    filter: worktree::log::LogFilter,
) -> Result<worktree::log::LogStats, String> {
    off_main(app, move |_, state| {
        let ctx = session_repo_context(&state, id)?;
        worktree::log::log_stats(&ctx.path, &filter)
    })
    .await?
}

/// Cria branch em `at` sem trocar de branch. Só a UI chama, por clique.
#[tauri::command]
async fn repo_branch_create(
    state: State<'_, AppState>,
    id: SessionId,
    name: String,
    at: String,
) -> Result<(), AppError> {
    let ctx = session_repo_context(&state, id).map_err(session_setup_error)?;
    let path = ctx.path;
    forge_blocking(move || worktree::branches::create(&path, &name, &at)).await
}

/// Grava o commit-graph (escreve no repo) — só por clique, depois da
/// confirmação que diz isso.
#[tauri::command]
async fn repo_commit_graph_write(app: AppHandle, id: SessionId) -> Result<(), String> {
    off_main(app, move |_, state| {
        let ctx = session_repo_context(&state, id)?;
        worktree::log::write_commit_graph(&ctx.path)
    })
    .await?
}

/// Lista de PRs do repo da sessão como ABA de conteúdo.
#[tauri::command]
async fn open_pr_list_tab(app: AppHandle, id: SessionId) -> Result<(), String> {
    off_main(app, move |app, state| {
        session_repo_context(&state, id)?;
        let ws = state.layout.workspace_of_session(id);
        state
            .layout
            .open_content_tab(ws, &layout::pr_list_view(id))
            .map_err(|e| e.to_string())?;
        emit_layout(app, &state);
        Ok(())
    })
    .await?
}

/// Um PR do repo da sessão como ABA de conteúdo.
#[tauri::command]
async fn open_pr_tab(app: AppHandle, id: SessionId, number: u64) -> Result<(), String> {
    if number == 0 {
        return Err("número de PR inválido".into());
    }
    off_main(app, move |app, state| {
        session_repo_context(&state, id)?;
        let ws = state.layout.workspace_of_session(id);
        state
            .layout
            .open_content_tab(ws, &layout::pr_view(id, number))
            .map_err(|e| e.to_string())?;
        emit_layout(app, &state);
        Ok(())
    })
    .await?
}

/// Histórico do repo da sessão como ABA de conteúdo.
#[tauri::command]
async fn open_git_log_tab(app: AppHandle, id: SessionId) -> Result<(), String> {
    off_main(app, move |app, state| {
        session_repo_context(&state, id)?;
        let ws = state.layout.workspace_of_session(id);
        state
            .layout
            .open_content_tab(ws, &layout::git_log_view(id))
            .map_err(|e| e.to_string())?;
        emit_layout(app, &state);
        Ok(())
    })
    .await?
}

fn known_worktree_paths(
    sessions: &SharedSessionManager,
) -> std::collections::HashSet<std::path::PathBuf> {
    sessions
        .list()
        .into_iter()
        .filter_map(|s| s.worktree.map(|wt| wt.path))
        .collect()
}

#[tauri::command]
fn write_to_session(state: State<'_, AppState>, id: SessionId, data: String) -> Result<(), String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&data)
        .map_err(|e| e.to_string())?;
    // Aba de host fora do ar (R2, decisão 4 do quadro): a tecla não chega a
    // lugar nenhum nem fica guardada para depois — e não é erro.
    if state.sessions.get(id).is_some_and(|s| {
        matches!(s.kind, SessionKind::Remote { .. })
            && s.connection != session::ConnectionState::Live
    }) {
        return Ok(());
    }
    state
        .owner_input
        .record(&id.to_string(), &bytes, approvals::now_ms());
    state.pty_pool.write(id, &bytes).map_err(|e| e.to_string())
}

/// O que um "Conectar" fez. Espelha `ConnectHostResult` em `ipc.ts`.
#[derive(serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ConnectHostResult {
    /// Sessão nova, já num workspace próprio — ou, com `replaced`, no pane do
    /// shell que ela substituiu.
    Opened {
        session: Session,
        replaced: Option<crate::ssh::typed_swap::Replaced>,
    },
    /// Já havia uma conexão a este Host conectando: nada foi aberto e o foco
    /// foi para o pane dela.
    Existing { session: Session },
    /// O pedido anterior ainda não tem sessão; este não abre nada.
    AlreadyConnecting,
}

/// "Conectar" de um Host salvo: SSH Session + workspace, numa chamada só.
///
/// Idempotente por Host enquanto a conexão está em voo
/// ([`crate::ssh::connect_gate`]): clique repetido não vira N sessões. Sessão a
/// mais no mesmo Host continua possível pelos caminhos explícitos (nova aba,
/// split, e "Conectar" de novo depois que a primeira logou), que não passam
/// pelo portão ou já o encontram livre.
#[tauri::command]
async fn connect_host(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    host_id: String,
    replace: Option<SessionId>,
) -> Result<ConnectHostResult, String> {
    // O portão vem antes de qualquer `await`: é nessa janela que o segundo
    // clique chegava.
    let still_connecting = |id: SessionId| {
        state
            .sessions
            .get(id)
            .is_some_and(|s| s.connection == session::ConnectionState::Connecting)
    };
    let ticket = match state.connect_gate.begin(&host_id, still_connecting) {
        Ok(ticket) => ticket,
        Err(crate::ssh::connect_gate::InFlight::Starting) => {
            return Ok(ConnectHostResult::AlreadyConnecting)
        }
        Err(crate::ssh::connect_gate::InFlight::Session(id)) => {
            let Some(session) = state.sessions.get(id) else {
                return Ok(ConnectHostResult::AlreadyConnecting);
            };
            if let Some(pane) = state.layout.pane_of_session(id) {
                // A mudança de sessão ativa vale para esta janela (S3b).
                let _in_window = layout::in_window(window.label());
                if state.layout.focus_pane(pane).is_ok() {
                    emit_layout(&app, &state);
                }
            }
            return Ok(ConnectHostResult::Existing { session });
        }
    };

    let _ = wait_for_boot(Arc::clone(&state.boot)).await;

    let host = state
        .store
        .load_hosts()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|h| h.id == host_id)
        .ok_or_else(|| {
            crate::error::AppError::new("ssh.host_not_found")
                .with("id", host_id.clone())
                .json()
        })?;
    let group = match &host.group_id {
        Some(gid) => state
            .store
            .load_host_groups()
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|g| &g.id == gid)
            .map(|g| g.name),
        None => None,
    };

    // A mudança de sessão ativa vale para esta janela (S3b): depois do
    // último `await` (o guarda não é `Send`).
    let _in_window = layout::in_window(window.label());

    // "Abrir como sessão TYBA" no aviso do `ssh` digitado: a sessão nova
    // assume o pane do shell e o shell é encerrado (quadros 1A′–1D).
    if let Some(old) = replace {
        let kind = state.sessions.get(old).map(|s| s.kind);
        let auto =
            crate::ssh::typed_swap::check(kind.as_ref(), state.typed_seen.get(old).as_ref(), &host)
                // Em JSON, para o front traduzir o código (`translateError`).
                .map_err(|e| serde_json::to_string(&e).unwrap_or_else(|_| e.to_string()))?;
        let session = open_ssh_session(&app, &state, &host, 100, 30)?;
        if let Err(e) = crate::ssh::typed_swap::swap(&state.layout, old, session.id, |old| {
            dispose_session_now(&app, &state, old)
        }) {
            state.sessions.dispose(&state.pty_pool, session.id);
            return Err(e.to_string());
        }
        ticket.opened(session.id);
        emit_layout(&app, &state);
        run_setup_if_consented(&app, &state, &session);
        let replaced = crate::ssh::typed_swap::Replaced {
            at_ms: chrono::Utc::now().timestamp_millis(),
            auto,
        };
        return Ok(ConnectHostResult::Opened {
            session,
            replaced: Some(replaced),
        });
    }

    let session = open_ssh_session(&app, &state, &host, 100, 30)?;
    if let Err(e) = state.layout.create_workspace_tagged(
        &host.alias,
        None,
        session.id,
        layout::Tag {
            lock_name: true,
            color: host.color.clone(),
            group,
        },
    ) {
        // Sessão sem pane seria uma conexão ao Host que ninguém vê.
        state.sessions.dispose(&state.pty_pool, session.id);
        return Err(e.to_string());
    }
    ticket.opened(session.id);
    emit_layout(&app, &state);
    run_setup_if_consented(&app, &state, &session);
    Ok(ConnectHostResult::Opened {
        session,
        replaced: None,
    })
}

/// Abre um Host Group inteiro como **panes de um workspace só** — é o que dá
/// sentido visual ao broadcast: digitar uma vez e conferir as N saídas lado a
/// lado. Um workspace por host deixaria a rajada acontecendo fora da tela.
#[tauri::command]
async fn connect_host_group(
    app: AppHandle,
    window: tauri::Window,
    host_ids: Vec<String>,
    name: String,
    color: Option<String>,
    group: Option<String>,
) -> Result<Vec<Session>, String> {
    let label = window.label().to_string();
    off_main(app, move |app, state| {
        // A mudança de sessão ativa vale para esta janela (S3b): o label
        // atravessa a thread; o guarda só existe nela, sem `await`.
        let _in_window = layout::in_window(&label);
        let hosts = state.store.load_hosts().map_err(|e| e.to_string())?;
        let picked: Vec<_> = host_ids
            .iter()
            .filter_map(|id| hosts.iter().find(|h| &h.id == id))
            .collect();
        if picked.is_empty() {
            return Err(crate::error::AppError::new("ssh.host_not_found").json());
        }

        let mut opened: Vec<Session> = Vec::new();
        let mut last_pane: Option<layout::PaneId> = None;

        for host in picked {
            let session = open_ssh_session(app, &state, host, 100, 30)?;

            match last_pane {
                None => {
                    state
                        .layout
                        .create_workspace_tagged(
                            &name,
                            None,
                            session.id,
                            layout::Tag {
                                lock_name: true,
                                color: color.clone(),
                                group: group.clone(),
                            },
                        )
                        .map_err(|e| e.to_string())?;
                }
                Some(pane) => {
                    // Vertical: as saídas ficam lado a lado, que é o ponto de olhar
                    // N hosts ao mesmo tempo.
                    state
                        .layout
                        .split_pane(pane, layout::SplitKind::V, session.id)
                        .map_err(|e| e.to_string())?;
                }
            }
            last_pane = state.layout.pane_of_session(session.id);
            opened.push(session);
        }
        emit_layout(app, &state);
        Ok(opened)
    })
    .await?
}

/// Espelha tecla crua nos alvos. Sem classificação: tecla comum não executa
/// nada. O que executa (Enter, quebra de linha colada, Ctrl-O) é recusado aqui,
/// antes de qualquer PTY, e só sai pelo [`broadcast_submit`], onde o core decide.
#[tauri::command]
fn broadcast_write(
    state: State<'_, AppState>,
    ids: Vec<SessionId>,
    data: String,
) -> Result<(), String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&data)
        .map_err(|e| e.to_string())?;
    if !ssh::broadcast::write_allowed(&bytes) {
        return Err(crate::error::AppError::new("broadcast.write_refused").json());
    }
    // Falha de um alvo não pode sumir calada: a tecla ir para 1 de 3 hosts e o
    // app dizer "ok" é como o usuário descobre tarde que a rajada não foi.
    let mut failed = Vec::new();
    for id in ids {
        if let Err(e) = state.pty_pool.write(id, &bytes) {
            failed.push(format!("{id}: {e}"));
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(crate::error::AppError::new("broadcast.write_failed")
            .with("detail", failed.join("; "))
            .json())
    }
}

/// Enter da rajada: o core classifica e **recusa vermelho sem confirmação
/// humana**. A regra vive aqui, não na UI — o webview não dispara `rm -rf` em N
/// máquinas nem que queira (regra #4).
#[tauri::command]
fn broadcast_submit(
    state: State<'_, AppState>,
    ids: Vec<SessionId>,
    command: String,
    confirmed: bool,
    line_known: bool,
) -> Result<ssh::broadcast::BroadcastVerdict, String> {
    let verdict = ssh::broadcast::decide(&command, ids.len(), confirmed, line_known);
    if let ssh::broadcast::BroadcastVerdict::Sent { .. } = verdict {
        for id in ids {
            let _ = state.pty_pool.write(id, b"\r");
        }
    }
    Ok(verdict)
}

/// A pasta real de uma sessão, lida do kernel — nunca do OSC 7, que o
/// próprio processo forja e só serve de exibição: a do agente, que num
/// subshell `(cd ../web && claude)` não é a do shell; sem agente, ou sem
/// leitura dele, a do líder.
fn foreground_cwd(agent_pid: Option<u32>, leader_pid: Option<u32>) -> Option<std::path::PathBuf> {
    agent_pid
        .and_then(repo::process_cwd)
        .or_else(|| leader_pid.and_then(repo::process_cwd))
}

/// [`foreground_cwd`] da sessão `id`, com a régua do pane: o agente só conta
/// na frente do terminal e rodando — suspenso ou em segundo plano, a pasta é a
/// do shell, que pode ter feito `cd` depois. Serve o chip de branch, o split
/// "na mesma pasta" (sem leitura, fica o cwd pedido) e `session_cwd_of`.
fn session_foreground_cwd(state: &AppState, id: SessionId) -> Option<std::path::PathBuf> {
    let agent = front_agent(
        state.agent_prober.detected(id).map(|agent| agent.pid),
        |pid| agent_group_in_front(state, id, pid),
    );
    foreground_cwd(agent, state.pty_pool.leader_pid(id))
}

/// O agente só conta se `in_front` diz que o grupo dele está na frente do
/// terminal e ele não está suspenso.
fn front_agent(agent_pid: Option<u32>, in_front: impl FnOnce(u32) -> Option<bool>) -> Option<u32> {
    agent_pid.filter(|pid| pty::offers_process_cwd(in_front(*pid), repo::process_stopped(*pid)))
}

/// Cwd de um split: a pasta real da sessão de origem; sem origem viva, ou
/// sem leitura, fica o `requested` de sempre.
fn inherited_shell_cwd(
    requested: Option<std::path::PathBuf>,
    source_cwd: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    source_cwd.or(requested)
}

fn session_cwd_of(state: &AppState, id: SessionId) -> Result<std::path::PathBuf, String> {
    if state.pty_pool.leader_pid(id).is_none() {
        return Err(format!("sessão sem processo vivo: {id}"));
    }
    session_foreground_cwd(state, id).ok_or_else(|| "cwd da sessão indisponível".to_string())
}

#[tauri::command]
fn submit_rich_input(
    state: State<'_, AppState>,
    id: SessionId,
    text: String,
    submit: bool,
) -> Result<(), String> {
    state
        .owner_input
        .record_rich(&id.to_string(), submit, approvals::now_ms());
    inject_rich_input(&state, id, &text, submit)
}

/// A estratégia de envio do agente que lê o input da sessão e se a colagem
/// de várias linhas chega inteira (bracketed paste ligado e usado por ela).
fn rich_input_plan(
    state: &AppState,
    id: SessionId,
) -> Result<(bool, agent::SubmitStrategy), String> {
    let bracketed = state
        .pty_pool
        .bracketed_paste(id)
        .ok_or_else(|| format!("sessão não encontrada: {id}"))?;
    // Um claude digitado num pane de shell é sessão `Shell`, mas quem lê o
    // input é o agente: sem a estratégia dele (pausa entre a colagem e o
    // Enter), o Claude Code engole o Enter e o prompt fica parado na caixa.
    let strategy = state
        .sessions
        .get(id)
        .map(|s| match (&s.kind, state.agent_prober.detected(id)) {
            (SessionKind::Shell, Some(found)) => {
                agent::submit_strategy_for(&SessionKind::Agent { runner: found.kind })
            }
            (kind, _) => agent::submit_strategy_for(kind),
        })
        .unwrap_or_default();
    Ok((bracketed && strategy.use_bracketed_paste, strategy))
}

/// A colagem de várias linhas chega inteira nesta sessão (a conversa do
/// Orbit vai numa linha só quando não).
pub(crate) fn rich_input_pastes(state: &AppState, id: SessionId) -> Result<bool, String> {
    rich_input_plan(state, id).map(|(pastes, _)| pastes)
}

/// Cola `text` no terminal da sessão e, com `submit`, envia — pela
/// estratégia do agente que lê o input. É o input rico do dono e a entrega
/// da conversa do Orbit (`orbit::run`).
pub(crate) fn inject_rich_input(
    state: &AppState,
    id: SessionId,
    text: &str,
    submit: bool,
) -> Result<(), String> {
    inject_rich_input_guarded(state, id, text, submit, &|| Ok(()))
}

/// [`inject_rich_input`] com uma conferência (`guard`) feita logo antes de
/// cada escrita, já com a vez de escrever: antes da colagem e de novo antes
/// do Enter. A recusa antes da colagem não escreve nada; entre a colagem e o
/// Enter, o texto fica no terminal sem Enter.
pub(crate) fn inject_rich_input_guarded(
    state: &AppState,
    id: SessionId,
    text: &str,
    submit: bool,
    guard: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    let (pastes, strategy) = rich_input_plan(state, id)?;
    let (normalized, _) = rich_input::normalize(text);
    let payload = rich_input::plan_injection(&normalized, pastes)?;
    if payload.is_empty() {
        return Ok(());
    }

    let _submitting = state.rich_input_submit.lock();
    guard()?;
    state
        .pty_pool
        .write(id, &payload)
        .map_err(|e| e.to_string())?;
    if submit {
        if !strategy.delay.is_zero() {
            std::thread::sleep(strategy.delay);
        }
        guard().map_err(|why| format!("{why} (o texto ficou colado no terminal, sem Enter)"))?;
        state
            .pty_pool
            .write(id, strategy.submit_bytes)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn set_agent_match_pattern(pattern: String) -> bool {
    rich_input::agent_matcher().set_pattern(&pattern)
}

/// Os chips do servidor, quando a tela pede (primeira pintura, troca de aba).
///
/// O empurrão vem por `session://chips/<sessão>`; este é o puxão. `None` é
/// "não agora" — sessão que não é SSH, ou teto de frequência.
#[tauri::command]
async fn session_remote_chips(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<Option<crate::ssh::query::RemoteChips>, String> {
    let Some((host_id, alias, name)) = ssh_target(&state, id) else {
        return Ok(None);
    };
    // Três `exec` pelo ssh, em série: segundos num servidor distante. Fora do
    // runtime async, como o docker remoto — senão a espera prende um worker que
    // os outros comandos usam.
    let query = state.host_queries.get(&host_id, &alias);
    tauri::async_runtime::spawn_blocking(move || query.session_chips(id, &name))
        .await
        .map_err(|e| e.to_string())
}

/// A integração daquela sessão, para a tela desenhar a linha do pane sem ter de
/// ter ouvido o evento na hora certa.
#[tauri::command]
fn session_integration(
    state: State<'_, AppState>,
    id: SessionId,
) -> Option<crate::ssh::Integration> {
    if !matches!(
        state.sessions.get(id).map(|s| s.kind),
        Some(SessionKind::Ssh { .. })
    ) {
        return None;
    }
    Some(
        state
            .store
            .session_integration(id)
            .ok()
            .flatten()
            .map(|plano| plano.integration)
            .unwrap_or_else(|| {
                crate::ssh::Integration::plain(crate::ssh::IntegrationReason::FromBefore, None)
            }),
    )
}

/// Regra 26: o comando que está subindo no SERVIDOR é um agente?
///
/// Quem decide é o core, com o mesmo matcher do resto do app — a tela só
/// desenha a faixa. Nada é instalado, interceptado ou bloqueado no servidor: a
/// faixa diz que ali não há jaula nem inbox de aprovações, e é só o que ela faz.
#[tauri::command]
fn remote_agent_without_jail(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    command: String,
) -> bool {
    let agent = matches!(
        state.sessions.get(id).map(|s| s.kind),
        Some(SessionKind::Ssh { .. })
    ) && rich_input::agent_matcher().matches(&command);
    // A faixa do agente sem jaula precisa ser vista: o zoom não a esconde.
    if agent {
        reveal_for_owner(&app, id);
    }
    agent
}

#[tauri::command]
fn prompt_mentions_sensitive(text: String) -> bool {
    rich_input::mentions_sensitive(&text)
}

#[tauri::command]
fn session_bracketed_paste(state: State<'_, AppState>, id: SessionId) -> bool {
    state.pty_pool.bracketed_paste(id).unwrap_or(false)
}

/// Fora da main thread: `session_cwd_of` pode perguntar ao daemon qual grupo
/// está na frente do terminal (até 1 s com ele travado).
#[tauri::command]
async fn session_rel_path(app: AppHandle, id: SessionId, path: String) -> String {
    let fallback = path.clone();
    off_main(app, move |_app, state| match session_cwd_of(&state, id) {
        Ok(cwd) => rich_input::rel_path(std::path::Path::new(&path), &cwd),
        Err(_) => path,
    })
    .await
    .unwrap_or(fallback)
}

#[tauri::command]
async fn list_worktree_files(
    app: AppHandle,
    id: SessionId,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<String>, String> {
    off_main(app, move |_app, state| {
        let cwd = session_cwd_of(&state, id)?;
        state
            .worktree_files
            .files_for(&cwd, &query, limit.unwrap_or(50).min(500))
    })
    .await?
}

#[tauri::command]
async fn attach_session(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<pty::PtyGrid, String> {
    state
        .pty_pool
        .attach(&app, window.label(), id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn detach_session(window: tauri::Window, state: State<'_, AppState>, id: SessionId) {
    state.pty_pool.detach(window.label(), id);
}

#[tauri::command]
fn repo_snapshots(state: State<'_, AppState>) -> Vec<repo::RepoSnapshot> {
    state.repos.snapshots()
}

#[tauri::command]
async fn session_cwd(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<Option<pty::SessionCwdPayload>, String> {
    if let Some(shown) = state.pty_pool.shown_cwd(id) {
        return Ok(Some(shown));
    }
    let Some(pid) = state.pty_pool.leader_pid(id) else {
        return Ok(None);
    };
    Ok(repo::process_cwd(pid).map(|p| pty::SessionCwdPayload::of(&p)))
}

#[tauri::command]
fn resize_session(
    state: State<'_, AppState>,
    id: SessionId,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    state
        .pty_pool
        .resize(id, cols, rows)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_sessions(state: State<'_, AppState>) -> Result<Loaded<Vec<Session>>, String> {
    Ok(Loaded::read(&state, || state.sessions.list()))
}

#[tauri::command]
fn session_mark_seen(app: AppHandle, state: State<'_, AppState>, id: SessionId) {
    state.sessions.mark_seen(&app, id);
}

#[tauri::command]
fn dispose_session(app: AppHandle, state: State<'_, AppState>, id: SessionId) {
    dispose_session_now(&app, &state, id);
    emit_layout(&app, &state);
}

/// Encerra a sessão (o PTY morre com o process group, princípio 9) e tira dela
/// tudo que o layout e os painéis guardavam.
fn dispose_session_now(app: &AppHandle, state: &AppState, id: SessionId) {
    teardown_agent_session(app, state, id);
    state.sessions.dispose(&state.pty_pool, id);
    state.typed_seen.forget(id);
    close_files_panel(state, id);
    let _ = state.layout.session_disposed(id);
}

#[tauri::command]
async fn layout_state(
    window: tauri::Window,
    state: State<'_, AppState>,
) -> Result<Loaded<layout::LayoutState>, String> {
    Ok(Loaded::read(&state, || {
        state.layout.state_for_window(window.label())
    }))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BootSnapshot {
    ready: bool,
    /// O arranque não entregou o estado inteiro, e esta é a mensagem.
    ///
    /// Segunda via do `app://boot-failed` — ver [`boot::EVENT_FAILED`] para as
    /// duas origens (thread de boot morta, banco de sessões degradado). Com este
    /// campo preenchido, as listas ao lado estão incompletas por falha, não por
    /// ausência de dado.
    ///
    /// **Pode vir com `ready: false`.** O banco degradado é conhecido no
    /// `.setup()`, antes de a thread de boot começar, e `note_failure` registra
    /// sem abrir o portão — o estado ainda vai carregar. `ready` continua sendo
    /// a pergunta "as listas já são finais?", e este campo, "o que veio dá para
    /// confiar?"; são independentes.
    ///
    /// O `kind` é o que diz QUAL das duas origens — ver [`boot::FailureKind`].
    /// Sem ele o front escolhia o mesmo título para as duas, e ele está errado
    /// para o banco degradado: ali o arranque terminou inteiro.
    boot_failure: Option<boot::Failure>,
    prefs: std::collections::HashMap<String, String>,
    sessions: Vec<Session>,
    layout: layout::LayoutState,
}

/// Tudo que o mount do front precisa, numa chamada.
///
/// Eram dezoito `invoke` — dezesseis deles `get_pref`, um `SELECT` cada, todos
/// disputando o mesmo `Mutex<Connection>`. Paralelo no JS, serial do lado de cá.
///
/// `ready: false` significa "a thread de boot ainda não terminou": as listas
/// podem estar vazias por isso, não por não haver nada. O front espera
/// [`boot::EVENT_READY`] e reconsulta.
///
/// `bootFailure` preenchido significa a terceira possibilidade: a thread morreu,
/// e o que vem ao lado está vazio por falha. É a rede do `app://boot-failed`,
/// que pode ter sido emitido antes de o listener do front existir.
///
/// **Lê tudo mesmo com `ready: false`, e é de propósito.** É a chamada do mount,
/// uma por abertura do app, e as prefs são o motivo: elas saem de um `SELECT`
/// direto, não dependem da thread de boot, e o front as aplica **uma vez** — não
/// há caminho que as releia depois do `app://ready`. Devolver prefs vazias no
/// boot lento — que é justamente quando `ready` chega `false` aqui — abriria o
/// app com fonte, toolbar, atalhos e modo de arranque no padrão, em silêncio.
/// Quem repergunta é o [`boot_gate`], e é lá que o retorno cedo mora.
#[tauri::command]
async fn boot_snapshot(
    window: tauri::Window,
    state: State<'_, AppState>,
) -> Result<BootSnapshot, String> {
    // Lido primeiro de propósito — ver [`Loaded::read`].
    let ready = state.boot.is_ready();
    Ok(BootSnapshot {
        ready,
        // Depois do `ready`, e é a ordem que faz o campo valer: o portão só abre
        // depois de a mensagem estar gravada (ver `BootGate::mark_failed`), então
        // ler o `ready` primeiro nunca devolve `true` com falha em branco.
        boot_failure: state.boot.failure(),
        prefs: {
            // As chaves do arquivo vêm do arquivo; o SQLite ainda pode ter a
            // cópia de antes da migração, e ela não vale mais.
            let mut prefs = state.store.prefs().map_err(|e| e.to_string())?;
            prefs.retain(|k, _| !config::is_file_key(k));
            prefs.extend(state.config.prefs());
            prefs
        },
        sessions: state.sessions.list(),
        layout: state.layout.state_for_window(window.label()),
    })
}

/// Estado que só existe depois da thread de boot: sessões reabertas e layout.
///
/// Os dois juntos num objeto de propósito — é um `null` só para o front
/// conferir, e não a chance de ler um e esquecer o outro.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BootLoaded {
    sessions: Vec<Session>,
    layout: layout::LayoutState,
}

/// A resposta do poll do boot: o portão, e só.
///
/// Separado do [`BootSnapshot`] porque os dois chamadores querem coisas
/// diferentes. O mount chama uma vez e precisa das prefs mesmo com
/// `ready: false` — elas saem de um `SELECT` direto e não dependem da thread de
/// boot. O poll repergunta a cada ~150ms enquanto o portão está fechado e
/// **descarta** tudo que não seja o portão, porque o `mergeLoaded` do front
/// recusa payload sem `ready`.
///
/// Servir os dois pelo mesmo comando cobrava do poll, a cada tick, o `SELECT`
/// das prefs mais um clone de `sessions.list()` e outro de `layout.state()` —
/// os três sob os mesmos locks que a thread de boot está usando para `restore`
/// e `drain_checkpoints`. Quem espera o boot terminar virava quem o atrasa.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BootGateSnapshot {
    ready: bool,
    /// Mesmo campo, e mesma rede, do [`BootSnapshot::boot_failure`]: o
    /// `app://boot-failed` sai de dentro da thread de boot, antes de o listener
    /// do front existir, e o core não reemite. Vale aqui a mesma ressalva de
    /// lá — pode chegar com `ready: false`, e é o caso do banco degradado.
    boot_failure: Option<boot::Failure>,
    /// **Ausente** — e não vazio — enquanto `ready == false`.
    ///
    /// Vazio é indistinguível de "carregou e não tem", e foi essa confusão que
    /// gerou o [`Loaded`] em primeiro lugar. O `ready: false` já resolve para
    /// quem lê direito; a ausência resolve também para quem esquecer de olhar,
    /// que quebra em vez de desenhar "nenhuma sessão" por cima de vinte que
    /// estão voltando.
    loaded: Option<BootLoaded>,
}

/// Monta a resposta do poll sem tocar no que o portão fechado ainda não tem.
///
/// `loaded` chega como closure porque o ponto do desvio é justamente **não
/// executá-la** — é o que o teste consegue contar.
fn boot_gate_snapshot(
    gate: &boot::BootGate,
    loaded: impl FnOnce() -> BootLoaded,
) -> BootGateSnapshot {
    // Lido antes do resto, e a ordem é a decisão — ver [`Loaded::read`].
    let ready = gate.is_ready();
    // Lido antes do desvio, e agora isso importa de verdade: o banco degradado
    // é registrado no `.setup()` com `note_failure`, que NÃO abre o portão, então
    // o retorno cedo é o caminho por onde essa notícia chega — o poll roda a
    // cada ~150ms justamente enquanto `ready` é `false`. Antes só `mark_failed`
    // produzia falha, e ela implicava `ready: true`; ler o portão aqui já era o
    // certo por um `Mutex<Option<String>>` de custo, e virou o único caminho.
    let boot_failure = gate.failure();
    if !ready {
        return BootGateSnapshot {
            ready,
            boot_failure,
            loaded: None,
        };
    }
    BootGateSnapshot {
        ready,
        boot_failure,
        loaded: Some(loaded()),
    }
}

/// "O boot já terminou?", mais a rede do `app://boot-failed`. Ver
/// [`BootGateSnapshot`] para por que não é o [`boot_snapshot`].
///
/// `async` pelo mesmo motivo do `boot_snapshot`: comando síncrono do Tauri roda
/// na main thread do macOS — a mesma que desenha o webview —, e um tick a cada
/// 150ms ali entra na fila da pintura mesmo custando quase nada.
#[tauri::command]
async fn boot_gate(
    window: tauri::Window,
    state: State<'_, AppState>,
) -> Result<BootGateSnapshot, String> {
    Ok(boot_gate_snapshot(&state.boot, || BootLoaded {
        sessions: state.sessions.list(),
        layout: state.layout.state_for_window(window.label()),
    }))
}

#[derive(serde::Serialize)]
struct SavedLaunchConfig {
    id: launch_config::LaunchConfigId,
    slug: String,
    secret_warnings: Vec<String>,
}

#[tauri::command]
fn list_launch_configs(
    state: State<'_, AppState>,
) -> Result<Vec<launch_config::LaunchConfig>, String> {
    let rows = state
        .store
        .load_launch_configs()
        .map_err(|e| e.to_string())?;
    Ok(launch_config::from_rows(&rows))
}

#[tauri::command]
fn save_launch_config(
    state: State<'_, AppState>,
    id: Option<launch_config::LaunchConfigId>,
    draft: launch_config::LaunchConfigDraft,
) -> Result<SavedLaunchConfig, String> {
    launch_config::validate(&draft).map_err(|e| e.to_string())?;

    let rows = state
        .store
        .load_launch_configs()
        .map_err(|e| e.to_string())?;
    let existing = launch_config::from_rows(&rows);
    let taken: std::collections::HashSet<String> = existing
        .iter()
        .filter(|c| Some(c.id) != id)
        .map(|c| c.slug.clone())
        .collect();

    let now = chrono::Utc::now();
    let previous = id.and_then(|id| existing.iter().find(|c| c.id == id));
    let config = launch_config::LaunchConfig {
        id: id.unwrap_or_else(uuid::Uuid::new_v4),
        slug: previous
            .map(|p| p.slug.clone())
            .unwrap_or_else(|| launch_config::unique_slug(&draft.name, &taken)),
        name: draft.name.trim().to_string(),
        repo_root: draft.repo_root.clone(),
        source: launch_config::ConfigSource::Local,
        slots: draft.slots.clone(),
        tabs: draft.tabs.clone(),
        created_at: previous.map(|p| p.created_at).unwrap_or(now),
        updated_at: now,
    };

    state
        .store
        .upsert_launch_config(&launch_config::to_rows(&config))
        .map_err(|e| e.to_string())?;

    Ok(SavedLaunchConfig {
        id: config.id,
        slug: config.slug,
        secret_warnings: launch_config::secret_warnings(&config.slots),
    })
}

#[tauri::command]
fn delete_launch_config(
    state: State<'_, AppState>,
    id: launch_config::LaunchConfigId,
) -> Result<(), String> {
    state
        .store
        .delete_launch_config(&id.to_string())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn launch_config_seed(
    state: State<'_, AppState>,
    workspace_id: Option<layout::WorkspaceId>,
) -> Result<launch_config::SnapshotSeed, String> {
    let layout_state = state.layout.state();
    let workspace = match workspace_id.or(layout_state.active_workspace) {
        Some(id) => layout_state.workspaces.iter().find(|w| w.id == id),
        None => None,
    }
    .ok_or("nenhum workspace ativo")?;

    let repo_root = workspace
        .repo_root
        .clone()
        .ok_or("o workspace não está ancorado num repositório")?;
    let repo_root = std::path::PathBuf::from(&repo_root);

    launch_config::snapshot_workspace(workspace, &|session_id| {
        let session = state.sessions.get(session_id)?;
        let cwd_rel = session.cwd.as_ref().and_then(|cwd| {
            cwd.strip_prefix(&repo_root)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
                .filter(|p| !p.is_empty())
        });
        Some((session.kind.clone(), cwd_rel, session.worktree.is_some()))
    })
    .map_err(|e| e.to_string())
}

#[derive(serde::Serialize)]
struct SlotFailure {
    slot: String,
    message: String,
}

#[derive(serde::Serialize)]
struct AppliedLaunchConfig {
    workspace_id: layout::WorkspaceId,
    reused: bool,
    failures: Vec<SlotFailure>,
}

#[derive(Clone, serde::Serialize)]
struct PrefillPayload {
    session_id: SessionId,
    prompt: String,
    /// `true` só para slot de shell com `run_on_open` — ver
    /// [`launch_config::Slot::submits_on_open`]. Agente nunca: o prompt chega
    /// escrito, esperando o Enter do usuário.
    submit: bool,
}

struct SlotSpawn<'a> {
    config: &'a launch_config::LaunchConfig,
    repo_root: &'a std::path::Path,
    clean: bool,
    cols: u16,
    rows: u16,
}

/// `async` porque chama [`create_session`], que espera o boot — e porque cria
/// worktree pelo caminho isolado, o que é `git` em subprocesso. Nenhuma das duas
/// coisas pode acontecer na main thread.
async fn spawn_slot(
    app: &AppHandle,
    state: &State<'_, AppState>,
    ctx: &SlotSpawn<'_>,
    slot: &launch_config::Slot,
) -> Result<Session, String> {
    let SlotSpawn {
        config,
        repo_root,
        clean,
        cols,
        rows,
    } = *ctx;
    let cwd = match &slot.cwd_rel {
        Some(rel) if !rel.is_empty() && rel != "." => repo_root.join(rel),
        _ => repo_root.to_path_buf(),
    };

    if !slot.isolate {
        return create_session(
            app.clone(),
            state.clone(),
            CreateSessionOpts {
                kind: slot.kind.clone(),
                title: Some(slot.name.clone()),
                cwd: Some(cwd),
                cols,
                rows,
                worktree_task: None,
                attach_existing: true,
                shell: None,
                inherit_cwd_from: None,
                initial_prompt: slot.initial_prompt.clone(),
                agent_model: slot.agent_model().map(str::to_string),
                agent_command: None,
                prepared_worktree: None,
                account_profile: None,
                profile_mode: None,
            },
        )
        .await;
    }

    let branch = launch_config::slot_branch(&config.slug, &slot.name);
    let existing = if clean {
        None
    } else {
        worktree::find_by_branch(repo_root, &branch).unwrap_or(None)
    };

    let worktree_path = match existing {
        Some(path) if path.exists() => path,
        Some(_) => {
            let _ = worktree::prune(repo_root);
            worktree::create_named(repo_root, &branch)?.path
        }
        None => {
            let branch = if clean {
                format!("{branch}-{}", uuid::Uuid::new_v4().simple())
            } else {
                branch
            };
            worktree::create_named(repo_root, &branch)?.path
        }
    };

    let sub = match &slot.cwd_rel {
        Some(rel) if !rel.is_empty() && rel != "." => worktree_path.join(rel),
        _ => worktree_path,
    };

    create_session(
        app.clone(),
        state.clone(),
        CreateSessionOpts {
            kind: slot.kind.clone(),
            title: Some(slot.name.clone()),
            cwd: Some(sub),
            cols,
            rows,
            worktree_task: None,
            attach_existing: true,
            shell: None,
            inherit_cwd_from: None,
            initial_prompt: slot.initial_prompt.clone(),
            agent_model: slot.agent_model().map(str::to_string),
            agent_command: None,
            prepared_worktree: None,
            account_profile: None,
            profile_mode: None,
        },
    )
    .await
}

/// O que a busca de workspace de uma launch config permite concluir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchReuse {
    /// Já existe workspace desta configuração: ativa e devolve.
    Reuse(layout::WorkspaceId),
    /// Layout carregado e sem workspace desta configuração: pode criar.
    Create,
    /// O portão de boot não abriu dentro do teto: o `load_remapped` ainda não
    /// rodou, e um layout vazio não é resposta para "existe workspace?".
    Unknown,
}

/// Achar é prova. Não achar, não.
///
/// A armadilha: `state.layout` só é populado pelo `load_remapped` da thread de
/// boot, e até lá `workspace_of_launch_config` responde `None` para **toda**
/// configuração — inclusive as que já têm workspace. Ler esse `None` como
/// "não existe" tem dois preços, e o segundo é o caro:
///
/// 1. o comando cria um SEGUNDO workspace para a mesma launch config, com todas
///    as sessões e worktrees do primeiro repetidas;
/// 2. o `insert_workspace` que vem depois persiste via `LayoutManager::persist`,
///    que reescreve o layout inteiro a partir da memória — e `save_layout` é
///    `DELETE`+`INSERT`. Com a memória ainda vazia, o que estava salvo no banco
///    e ainda não foi lido some junto.
///
/// Por isso `None` com o portão fechado é [`LaunchReuse::Unknown`], nunca
/// `Create`: a recusa é reversível (o usuário reclica), a duplicata e a perda de
/// layout não são.
///
/// `Some` dispensa o portão de propósito: entre o `load_remapped` e o
/// `mark_ready` existe uma fresta em que o layout já está lido e o portão ainda
/// não abriu. Achar ali é achar de verdade, e recusar o reuso criaria
/// exatamente a duplicata que esta função existe para impedir.
fn decide_launch_reuse(boot_ready: bool, found: Option<layout::WorkspaceId>) -> LaunchReuse {
    match found {
        Some(ws) => LaunchReuse::Reuse(ws),
        None if boot_ready => LaunchReuse::Create,
        None => LaunchReuse::Unknown,
    }
}

/// `async` pelo mesmo motivo de [`create_session`]: cada slot passa por ele, e
/// um comando síncrono seguraria a main thread durante toda a espera do boot e
/// toda a criação de worktree.
#[tauri::command]
async fn apply_launch_config(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    id: launch_config::LaunchConfigId,
    clean: Option<bool>,
    cols: u16,
    rows: u16,
) -> Result<AppliedLaunchConfig, String> {
    let clean = clean.unwrap_or(false);

    // A espera vem ANTES da leitura do layout, e a ordem é o conserto. O
    // `create_session` de cada slot também espera o boot, mas lá embaixo, dentro
    // do `spawn_slot`: ler o layout antes disso é lê-lo vazio na fresta entre o
    // splash desistir (4 s) e a thread de boot terminar.
    //
    // No caminho normal não custa nada — com o portão aberto o `wait_ready`
    // retorna sem dormir. Na fresta, é a mesma espera que o clique já pagava
    // dentro do `spawn_slot`, só que agora do lado certo da leitura.
    //
    // O resultado importa, ao contrário do `create_session`: é ele que diz se o
    // layout pode ser lido.
    let ready = wait_for_boot(Arc::clone(&state.boot)).await;

    // Com `clean` o reuso é recusado de propósito: o pedido é um workspace novo.
    // A busca é pulada, mas o portão continua valendo — o `insert_workspace` lá
    // embaixo persiste o layout inteiro, e fazer isso com a memória vazia apaga
    // o que estava salvo. Ver [`decide_launch_reuse`].
    let found = if clean {
        None
    } else {
        state.layout.workspace_of_launch_config(id)
    };

    match decide_launch_reuse(ready, found) {
        LaunchReuse::Reuse(ws) => {
            // Só esta janela vai à sessão reusada (S3b).
            state
                .layout
                .activate_workspace_in(window.label(), ws)
                .map_err(|e| e.to_string())?;
            emit_layout_to_windows(&app, &state.layout);
            return Ok(AppliedLaunchConfig {
                workspace_id: ws,
                reused: true,
                failures: Vec::new(),
            });
        }
        // Estourou o teto com a thread de boot ainda presa (diálogo de TCC,
        // disco lento). Recusar é a resposta menos ruim: o usuário reclica,
        // enquanto seguir em frente duplica workspace e apaga o layout salvo.
        LaunchReuse::Unknown => return Err(BOOT_NOT_READY.into()),
        LaunchReuse::Create => {}
    }

    let stored = state
        .store
        .load_launch_configs()
        .map_err(|e| e.to_string())?;
    let config = launch_config::from_rows(&stored)
        .into_iter()
        .find(|c| c.id == id)
        .ok_or("configuração não encontrada")?;

    let repo_root = std::path::PathBuf::from(&config.repo_root);
    if !repo_root.is_dir() {
        return Err(format!("repositório indisponível: {}", config.repo_root));
    }

    let mut bindings: std::collections::HashMap<launch_config::SlotId, SessionId> =
        std::collections::HashMap::new();
    let mut prefills: Vec<PrefillPayload> = Vec::new();
    let mut failures: Vec<SlotFailure> = Vec::new();

    let ctx = SlotSpawn {
        config: &config,
        repo_root: &repo_root,
        clean,
        cols,
        rows,
    };
    for slot in &config.slots {
        match spawn_slot(&app, &state, &ctx, slot).await {
            Ok(session) => {
                if let Some(prompt) = &slot.initial_prompt {
                    prefills.push(PrefillPayload {
                        session_id: session.id,
                        prompt: prompt.clone(),
                        submit: slot.submits_on_open(),
                    });
                }
                bindings.insert(slot.id, session.id);
            }
            Err(message) => failures.push(SlotFailure {
                slot: slot.name.clone(),
                message,
            }),
        }
    }

    if bindings.is_empty() {
        return Err("nenhum slot pôde subir".into());
    }

    let ws_id = uuid::Uuid::new_v4();
    let now = chrono::Utc::now().to_rfc3339();
    let mut layout_rows = layout::LayoutRows {
        workspaces: vec![layout::WorkspaceRow {
            id: ws_id.to_string(),
            name: config.name.clone(),
            name_locked: Some(1),
            repo_root: Some(config.repo_root.clone()),
            color: None,
            group_name: None,
            kind: Some("user".to_string()),
            launch_config_id: Some(config.id.to_string()),
            position: 0,
            active_tab: None,
            side_view: None,
            side_ratio: None,
            side_expanded: None,
            created_at: now.clone(),
        }],
        ..Default::default()
    };

    for (i, tab) in config.tabs.iter().enumerate() {
        let tab_id = uuid::Uuid::new_v4().to_string();
        let mut panes = Vec::new();
        launch_config::tree_to_rows(&tab_id, &tab.root, &mut panes);
        let bound =
            launch_config::bind_slots_to_sessions(&panes, &|slot| bindings.get(&slot).copied());
        layout_rows.tabs.push(layout::TabRow {
            id: tab_id,
            workspace_id: Some(ws_id.to_string()),
            title: tab.title.clone(),
            view: None,
            position: i as i64,
            active_pane: None,
            created_at: now.clone(),
        });
        layout_rows.panes.extend(bound);
    }

    let valid: std::collections::HashSet<SessionId> = bindings.values().copied().collect();
    let workspace = layout::rows_to_workspaces(&layout_rows, &valid)
        .pop()
        .ok_or("não foi possível montar o layout da configuração")?;
    // A mudança de sessão ativa vale para esta janela (S3b): depois do
    // último `await` (o guarda não é `Send`).
    let _in_window = layout::in_window(window.label());
    let workspace_id = state
        .layout
        .insert_workspace(workspace)
        .map_err(|e| e.to_string())?;

    emit_layout_to_windows(&app, &state.layout);
    for prefill in prefills {
        let _ = app.emit(launch_config::EVENT_PREFILL, prefill);
    }

    Ok(AppliedLaunchConfig {
        workspace_id,
        reused: false,
        failures,
    })
}

#[tauri::command]
fn create_workspace(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    name: String,
    repo_root: Option<String>,
    session_id: SessionId,
    // Identidade junto na criação: renomear/colorir/agrupar em chamadas
    // separadas faz a sidebar piscar entre os estados intermediários.
    #[allow(unused_variables)] tag: Option<WorkspaceTag>,
) -> Result<layout::WorkspaceId, String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    let repo_root = repo_root.map(|r| {
        let expanded = session::expand_home(std::path::Path::new(&r));
        // Sem o prefixo verbatim (`\\?\`) que o canonicalize adiciona no Windows:
        // é este repo_root que a sidebar exibe.
        session::strip_verbatim_prefix(&repo::canonicalize_or(&expanded))
            .to_string_lossy()
            .into_owned()
    });
    let id = state
        .layout
        .create_workspace_tagged(
            &name,
            repo_root,
            session_id,
            tag.map(Into::into).unwrap_or_default(),
        )
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(id)
}

#[derive(Debug, serde::Deserialize)]
struct WorkspaceTag {
    #[serde(default)]
    lock_name: bool,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    group: Option<String>,
}

impl From<WorkspaceTag> for layout::Tag {
    fn from(t: WorkspaceTag) -> Self {
        layout::Tag {
            lock_name: t.lock_name,
            color: t.color,
            group: t.group,
        }
    }
}

#[tauri::command]
fn close_workspace(
    app: AppHandle,
    state: State<'_, AppState>,
    id: layout::WorkspaceId,
) -> Result<(), String> {
    refuse_closing_elsewhere(&state, |s| state.layout.workspace_of_session(s) == Some(id))?;
    let bound = state
        .layout
        .close_workspace(id)
        .map_err(|e| e.to_string())?;
    dispose_all(&app, &state, &bound);
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn activate_workspace(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    id: layout::WorkspaceId,
) -> Result<(), String> {
    // Só a janela onde o dono clicou muda de sessão (S3).
    state
        .layout
        .activate_workspace_in(window.label(), id)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn create_tab(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    session_id: SessionId,
    workspace_id: Option<layout::WorkspaceId>,
) -> Result<layout::TabId, String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    let id = state
        .layout
        .create_tab(session_id, workspace_id)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(id)
}

#[tauri::command]
fn close_tab(app: AppHandle, state: State<'_, AppState>, id: layout::TabId) -> Result<(), String> {
    let view = state
        .layout
        .state()
        .workspaces
        .iter()
        .flat_map(|w| w.tabs.iter())
        .find(|t| t.id == id)
        .and_then(|t| t.view.clone());
    refuse_closing_elsewhere(&state, |s| state.layout.tab_of_session(s) == Some(id))?;
    // Desfazer fechamento (2.2): a aba de terminal local fica guardada.
    let on_screen = tab_sessions(&state, id);
    if view.is_none() && parkable(&state, &on_screen) {
        let window = on_screen
            .first()
            .and_then(|s| state.layout.undo_window_of_session(*s));
        let (bound, hole) = state.layout.park_tab(id).map_err(|e| e.to_string())?;
        let hands = ParkHands(&app);
        let now = std::time::Instant::now();
        parked::park(
            &parked::BOOK,
            &hands,
            parked::What::Tab,
            bound,
            hole,
            window,
            now,
        );
        emit_layout(&app, &state);
        return Ok(());
    }
    let bound = state.layout.close_tab(id).map_err(|e| e.to_string())?;
    if let Some(view) = view {
        release_content_view(&state, &view);
    }
    dispose_shells(&state, &bound);
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn reconnect_ssh(app: AppHandle, state: State<'_, AppState>, id: SessionId) -> Result<(), String> {
    let session = state
        .sessions
        .get(id)
        .ok_or_else(|| crate::error::AppError::new("ssh.session_not_found").json())?;
    // A aba de host (R2 5c): no meio da espera, sonda já; depois do prazo,
    // um ciclo novo.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if matches!(session.kind, SessionKind::Remote { .. }) {
        // O dono pediu: a sessão aberta em outro TYBA anexa também.
        if let Some(dropped) = app.try_state::<DroppedOnHost>() {
            if let Some(entry) = dropped.0.lock().get_mut(&id) {
                entry.boot = false;
            }
        }
        let now = std::time::Instant::now();
        if let Some((cycle, decision)) = apply_back(&app, id, None, |b| b.retry(now)) {
            conduct_back(app.clone(), id, cycle, decision);
        }
        return Ok(());
    }
    if !matches!(session.kind, SessionKind::Ssh { .. }) {
        return Err(crate::error::AppError::new("ssh.not_an_ssh_session").json());
    }
    // O canal SFTP do painel morreu com a conexão anterior; derruba o painel
    // (teardown unificado) para a próxima operação reconstruí-lo sobre a conexão
    // remultiplexada.
    close_files_panel(&state, id);
    let decision = state.sessions.cano_retry(&app, id, chrono::Utc::now());
    run_cano_decision(app.clone(), id, decision);
    Ok(())
}

#[tauri::command]
fn rename_workspace(
    app: AppHandle,
    state: State<'_, AppState>,
    id: layout::WorkspaceId,
    name: String,
) -> Result<(), String> {
    state
        .layout
        .rename_workspace(id, &name)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn set_workspace_color(
    app: AppHandle,
    state: State<'_, AppState>,
    id: layout::WorkspaceId,
    color: Option<String>,
) -> Result<(), String> {
    state
        .layout
        .set_workspace_color(id, color)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn set_workspace_group(
    app: AppHandle,
    state: State<'_, AppState>,
    id: layout::WorkspaceId,
    group: Option<String>,
) -> Result<(), String> {
    state
        .layout
        .set_workspace_group(id, group)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// Async **de propósito**: criar janela em command síncrono trava no Windows
/// (o build espera a main thread, que está presa no próprio command).
///
/// Item 21: a janela entra na conta como "Janela N". Com a janela separada
/// ([`layout::SEPARATE_WINDOWS`]) ela nasce vazia; desligada, como antes, na
/// sessão de quem a abriu.
#[tauri::command]
async fn new_window(app: AppHandle) -> Result<String, String> {
    let label = format!("tyba-{}", uuid::Uuid::new_v4().simple());
    build_layout_window(&app, &label, true)?;
    Ok(label)
}

/// Abre a janela de layout `label` (a ⌘⇧N, a reaberta no boot, a de "Mover
/// para janela → Nova janela"). `focused: false` não tira o foco de quem
/// está (Q4). A posição e o tamanho de uma reaberta voltam pelo
/// `tauri-plugin-window-state`, pelo label.
fn build_layout_window(app: &AppHandle, label: &str, focused: bool) -> Result<(), String> {
    if let Some(state) = app.try_state::<AppState>() {
        state.layout.window_opened(label);
    }
    let builder = tauri::WebviewWindowBuilder::new(app, label, tauri::WebviewUrl::default())
        .title(profile::product_name(app.config()))
        .inner_size(1100.0, 720.0)
        .focused(focused);
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true);
    #[cfg(not(target_os = "macos"))]
    let builder = builder.decorations(false);
    #[cfg(target_os = "macos")]
    builder.build().map_err(|e| e.to_string())?;
    // Fora do macOS o ícone mora em cada janela: a nova nasce com o do bundle.
    #[cfg(not(target_os = "macos"))]
    {
        let window = builder.build().map_err(|e| e.to_string())?;
        let icon = app_icon::current(&app.state::<AppState>().config);
        app_icon::apply_to_window(&window, icon);
    }
    Ok(())
}

/// As janelas como esta janela as vê (item 21): o mesmo do evento
/// `windows://changed`.
#[tauri::command]
fn windows_state(window: tauri::Window, state: State<'_, AppState>) -> layout::WindowsView {
    state.layout.windows_view(window.label())
}

/// A janela dona da sessão `id` (item 21).
#[tauri::command]
fn window_of_workspace(state: State<'_, AppState>, id: layout::WorkspaceId) -> Option<String> {
    state.layout.window_of(id)
}

/// Renomeia a janela `id` (Q3). Nome em branco volta ao "Janela N".
#[tauri::command]
fn rename_window(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    name: String,
) -> Result<(), String> {
    state
        .layout
        .rename_window(&id, &name)
        .map_err(|e| e.to_string())?;
    emit_windows(&app, &state.layout);
    Ok(())
}

/// "Mover para janela" (Q4): a sessão `id` vai para a janela `to` ou, sem
/// ela, para uma janela nova, aberta sem tirar o foco. Devolve a janela de
/// destino (o "Ir" do toast).
#[tauri::command]
async fn move_workspace_to_window(
    app: AppHandle,
    id: layout::WorkspaceId,
    to: Option<String>,
) -> Result<String, String> {
    let to = match to {
        Some(to) => to,
        None => {
            let label = format!("tyba-{}", uuid::Uuid::new_v4().simple());
            build_layout_window(&app, &label, false)?;
            label
        }
    };
    let state = app.state::<AppState>();
    state
        .layout
        .move_session_to_window(id, &to)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(to)
}

/// O que fechar a janela `id` pede (Q5): as sessões dela, se é a última e
/// para onde elas podem ir.
#[tauri::command]
fn close_window_plan(state: State<'_, AppState>, id: String) -> Result<layout::ClosePlan, String> {
    state
        .layout
        .close_window_plan(&id)
        .map_err(|e| e.to_string())
}

/// A resposta do dono ao fechar a janela `id` (Q5): move as sessões para
/// outra janela ou as encerra (o fechar sessão de sempre, `killpg`), e a
/// janela fecha. "Cancelar" não chama nada.
#[tauri::command]
fn close_window(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    resolution: layout::CloseResolution,
) -> Result<(), String> {
    let plan = state
        .layout
        .close_window_plan(&id)
        .map_err(|e| e.to_string())?;
    let to = match &resolution {
        layout::CloseResolution::Move { to } => Some(to.as_str()),
        layout::CloseResolution::Kill => {
            refuse_closing_elsewhere(&state, |s| {
                state
                    .layout
                    .workspace_of_session(s)
                    .is_some_and(|ws| plan.sessions.contains(&ws))
            })?;
            for ws in &plan.sessions {
                let bound = state
                    .layout
                    .close_workspace(*ws)
                    .map_err(|e| e.to_string())?;
                dispose_all(&app, &state, &bound);
            }
            None
        }
    };
    if !plan.last {
        state
            .layout
            .close_window(&id, to)
            .map_err(|e| e.to_string())?;
    }
    emit_layout(&app, &state);
    if let Some(window) = app.get_webview_window(&id) {
        #[cfg(target_os = "macos")]
        if id == layout::FIRST_WINDOW {
            // A `main` do macOS só se esconde (o Dock a traz de volta). Ela
            // saiu da conta: volta a ela quando reaparece
            // ([`reopen_main_window`]).
            let _ = window.hide();
            return Ok(());
        }
        let _ = window.destroy();
    }
    Ok(())
}

/// Fechar a janela `label` pergunta antes (Q5): janela separada ligada,
/// sessões nela e outra janela para onde ir.
#[cfg(target_os = "macos")]
fn window_close_asks(app: &AppHandle, label: &str) -> bool {
    app.try_state::<AppState>().is_some_and(|state| {
        state.layout.separate_windows()
            && state
                .layout
                .close_window_plan(label)
                .is_ok_and(|plan| plan.asks())
    })
}

/// O Dock trouxe o app de volta (macOS): a `main` escondida reaparece. Com a
/// janela separada (item 21), a `main` que saiu da conta (fechada com outra
/// janela aberta) só volta se nenhuma outra está à vista — e volta como
/// janela vazia, adotando as sessões de janela que não existe mais (a
/// última fechada enquanto ela estava escondida), para nada sumir.
#[cfg(target_os = "macos")]
fn reopen_main_window(app: &AppHandle, has_visible_windows: bool) {
    let Some(window) = app.get_webview_window(layout::FIRST_WINDOW) else {
        return;
    };
    if let Some(state) = app.try_state::<AppState>() {
        if state.layout.separate_windows() {
            let counted = state.layout.window_is_open(layout::FIRST_WINDOW);
            if !counted && has_visible_windows {
                return;
            }
            if !counted {
                state.layout.window_opened(layout::FIRST_WINDOW);
            }
            let alive: Vec<String> = app.webview_windows().into_keys().collect();
            for label in state.layout.open_windows() {
                if !alive.contains(&label) {
                    if let Err(e) = state
                        .layout
                        .close_window(&label, Some(layout::FIRST_WINDOW))
                    {
                        eprintln!("[tyba] janela {label} sem tela: {e}");
                    }
                }
            }
            emit_layout(app, &state);
        }
    }
    let _ = window.show();
    let _ = window.set_focus();
}

/// O dono fechou a janela `window` (o X, ⌘W da janela): com a janela
/// separada e sessões nela, pergunta antes (Q5) — a janela fica aberta e
/// recebe o [`layout::EVENT_WINDOW_CLOSE_ASKED`]. Sem perguntar, as
/// sessões dela vão para a primeira janela que sobrou; a última janela
/// fecha e volta com as suas (Q6). O fim do app não passa por aqui.
fn on_close_requested(window: &tauri::Window, api: &tauri::CloseRequestApi) {
    let label = window.label();
    if !is_layout_window(label) {
        return;
    }
    // A `main` do macOS nunca é destruída: o ouvinte dela no setup a
    // esconde quando não há pergunta. A conta (perguntar, ou as sessões
    // irem para outra janela) é a mesma das outras janelas (item 21).
    let Some(state) = window.try_state::<AppState>() else {
        return;
    };
    let Ok(plan) = state.layout.close_window_plan(label) else {
        return;
    };
    if plan.last {
        return;
    }
    if state.layout.separate_windows() && plan.asks() {
        api.prevent_close();
        let _ = window.emit_to(
            tauri::EventTarget::webview_window(label),
            layout::EVENT_WINDOW_CLOSE_ASKED,
            plan,
        );
        return;
    }
    // A mudança no layout sai da main thread, na fila do foco (antes do
    // `Destroyed` da mesma janela).
    follow_window(
        window.app_handle(),
        WindowSignal::Closing(label.to_string()),
    );
}

/// O que colar no painel: o texto da área de transferência ou, sem texto, o
/// caminho de um PNG gravado com a imagem dela ([`clipboard_paste`]).
#[tauri::command]
async fn read_clipboard_paste(app: AppHandle) -> Result<clipboard_paste::ClipboardPaste, String> {
    off_main(app, |app, _| clipboard_paste::read(app)).await?
}

/// O id do ícone do app em vigor (Configurações → Aparência).
#[tauri::command]
fn get_app_icon(state: State<'_, AppState>) -> &'static str {
    state.config.app_icon()
}

/// Troca o ícone do app: só um id da lista embutida, nunca um caminho. Grava
/// no `config.toml`; quem aplica é o ouvinte do `config::EVENT_APP_ICON`
/// ([`app_icon::follow_config`]), o mesmo da edição na mão.
#[tauri::command]
fn set_app_icon(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    let icon = app_icon::AppIcon::from_id(&id).ok_or("ícone desconhecido")?;
    match state.config.set_app_icon(icon.id()) {
        Ok(changes) => {
            emit_config_changes(&app, &state.config, &state.themes, changes);
            Ok(())
        }
        Err(e) => {
            let _ = app.emit(config::EVENT_WARNINGS, vec![e.clone()]);
            Err(e)
        }
    }
}

#[tauri::command]
async fn list_editors() -> Vec<editor::Editor> {
    blocking_or_default(editor::detect).await
}

/// Shells que o usuário pode escolher ao abrir uma sessão. No Windows: PowerShell
/// 7, Windows PowerShell, Prompt de Comando e cada distro WSL instalada. Fora do
/// Windows: uma entrada com o `$SHELL` do usuário.
#[tauri::command]
async fn list_shells() -> Vec<session::ShellOption> {
    blocking_or_default(session::available_shells).await
}

/// O que o `get_pref`/`set_pref` genérico do webview alcança: as `pref.*` e a
/// chave da jaula do git, que tem interruptor em Configurações → Segurança. As
/// outras chaves do arquivo sem o prefixo (tema, ícone, `experimental.*`) têm
/// comando próprio ou só mudam pelo arquivo, e ficam fora.
fn is_webview_pref_key(key: &str) -> bool {
    key.starts_with("pref.") || key == config::schema::KEY_SECURITY_GIT_JAIL
}

fn read_pref(
    config: &config::ConfigManager,
    store: &Store,
    key: &str,
) -> Result<Option<String>, String> {
    if !is_webview_pref_key(key) {
        return Err("chave de preferência inválida".into());
    }
    if config::is_file_key(key) {
        return Ok(config.get(key));
    }
    store.get_setting(key).map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_pref(state: State<'_, AppState>, key: String) -> Result<Option<String>, String> {
    read_pref(&state.config, &state.store, &key)
}

#[tauri::command]
async fn set_pref(
    app: AppHandle,
    state: State<'_, AppState>,
    key: String,
    value: String,
) -> Result<(), String> {
    if !is_webview_pref_key(&key) {
        return Err("chave de preferência inválida".into());
    }
    if config::is_file_key(&key) {
        return match state.config.set(&key, &value) {
            Ok(changes) => {
                emit_config_changes(&app, &state.config, &state.themes, changes);
                Ok(())
            }
            Err(e) => {
                // O front engole o erro do `set_pref` (`.catch(() => {})`):
                // sem o aviso, a mudança sumiria em silêncio.
                let _ = app.emit(config::EVENT_WARNINGS, vec![e.clone()]);
                Err(e)
            }
        };
    }
    state
        .store
        .set_setting(&key, &value)
        .map_err(|e| e.to_string())
}

/// Avisos do `~/.tyba/config.toml` vigentes agora. Segunda via do
/// `config://warnings`, que no arranque sai antes de o front ouvir.
#[tauri::command]
fn config_warnings(state: State<'_, AppState>) -> Vec<String> {
    let mut warnings = state.config.warnings();
    warnings.extend(state.themes.slot_warnings());
    warnings.extend(state.themes.rename_warnings());
    warnings
}

/// A flag `[experimental] warm_shell`, que a chave em Configurações → Terminal
/// também grava; ausente = desligada.
#[cfg(unix)]
fn warm_shell_on(config: &config::ConfigManager) -> bool {
    config.get(config::schema::KEY_WARM_SHELL).as_deref() == Some("true")
}

/// Por que não há shell reserva apesar da flag ([`session::warm::GaveUp`]);
/// `null` se não há o que dizer. O `warm-shell://gave-up` leva o mesmo.
#[tauri::command]
fn warm_shell_gave_up(state: State<'_, AppState>) -> serde_json::Value {
    #[cfg(unix)]
    return serde_json::json!(state.sessions.warm_gave_up());
    #[cfg(not(unix))]
    {
        let _ = state;
        serde_json::Value::Null
    }
}

/// Publica o que um reload ou uma gravação do `config.toml` mudou: o tema pelo
/// evento de sempre, as prefs e os avisos pelos do [`config`].
fn emit_config_changes(
    app: &AppHandle,
    config: &config::SharedConfig,
    themes: &theme::SharedThemes,
    changes: config::Changes,
) {
    if changes.theme {
        themes.emit(app);
    }
    if changes.prefs {
        let _ = app.emit(config::EVENT_PREFS, config.prefs());
    }
    if changes.app_icon {
        let _ = app.emit(config::EVENT_APP_ICON, config.app_icon());
    }
    if let Some(warnings) = changes.warnings {
        let _ = app.emit(config::EVENT_WARNINGS, warnings);
    }
    // A flag do tailnet em runtime (T7): desligar para o nó na hora.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if changes.tailnet {
        tailnet::commands::flag_changed(app, config.clone());
    }
    // O shell reserva: ligar cria, desligar mata.
    #[cfg(unix)]
    if changes.warm_shell {
        if let Some(state) = app.try_state::<AppState>() {
            state
                .sessions
                .set_warm_shell(&state.pty_pool, warm_shell_on(config));
        }
    }
    if changes.theme {
        let slots = themes.slot_warnings();
        if !slots.is_empty() {
            let _ = app.emit(config::EVENT_WARNINGS, slots);
        }
    }
}

/// Fim de `set_theme_mode`/`set_theme_slot`: o tema já foi emitido pelo
/// [`theme::ThemeManager`]; aqui sai o resto do que a gravação mudou, e a falha
/// vira aviso — o front engole o erro do comando.
fn finish_theme_set(
    app: &AppHandle,
    state: &AppState,
    result: Result<config::Changes, theme::ThemeError>,
) -> Result<(), String> {
    match result {
        Ok(mut changes) => {
            changes.theme = false;
            emit_config_changes(app, &state.config, &state.themes, changes);
            Ok(())
        }
        Err(e) => {
            let e = e.to_string();
            let _ = app.emit(config::EVENT_WARNINGS, vec![e.clone()]);
            Err(e)
        }
    }
}

/// Review r1 (v0.6.2), MAJOR: o front chama isto quando o toast de
/// `FilhoDesconhecidoEmClaude` (alarme de deriva) é dispensado — X, clique
/// ou auto-dismiss, mas só DEPOIS de o toast ter sido de fato renderizado.
/// É o único lugar que marca durável um nome como "avisado"
/// (`agent::credentials::ack_drift_names`); `drift_alarm_names` só lê. Sem
/// isso, marcar na DETECÇÃO deixava um alarme de segurança mudo pra sempre
/// se o evento `agent://sandbox-warning` se perdesse (sem listener no
/// instante do emit — a mesma corrida do `app://ready` documentada no
/// listener de `App.tsx`).
#[tauri::command]
async fn ack_drift_warning(state: State<'_, AppState>, names: Vec<String>) -> Result<(), String> {
    agent::credentials::ack_drift_names(&state.store, &names);
    Ok(())
}

#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BuildInfo {
    pub version: String,
    pub commit: String,
    pub commit_date: String,
    pub os: String,
    pub arch: String,
    pub webview: String,
}

fn build_info() -> BuildInfo {
    BuildInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        commit: option_env!("TYBA_COMMIT").unwrap_or_default().to_string(),
        commit_date: option_env!("TYBA_COMMIT_DATE")
            .unwrap_or_default()
            .to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        webview: tauri::webview_version().unwrap_or_default(),
    }
}

#[tauri::command]
fn app_build_info() -> BuildInfo {
    build_info()
}

#[tauri::command]
async fn update_check(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<update::UpdateStatus>, String> {
    let now = chrono::Utc::now().timestamp();
    let mut status = update::check(&state.store, env!("CARGO_PKG_VERSION"), now).await;
    if let Some(status) = status.as_mut() {
        // F2: onde vale, baixa no fundo (uma vez por versão); fora, nada.
        if !status.dismissed {
            update::install::start(&app, &status.info.version);
        }
        status.install = update::install::snapshot();
    }
    Ok(status)
}

#[tauri::command]
fn update_dismiss(
    app: AppHandle,
    state: State<'_, AppState>,
    version: String,
) -> Result<(), String> {
    // Com o pedido de senha aberto, dispensar não vale: quem autenticasse
    // depois reiniciaria na versão que acabou de dispensar.
    if update::install::installing() {
        return Err("a instalação da atualização está em andamento".to_string());
    }
    update::install::dismiss(&app, &version);
    update::dismiss(&state.store, &version)
}

/// Só o clique em "Reiniciar" do toast chega aqui: nada instala sozinho. E só
/// da janela principal (não da de permissões nem de outra).
#[tauri::command]
async fn update_install_and_restart(app: AppHandle, window: tauri::Window) -> Result<(), String> {
    if !update::install::is_main_window(window.label()) {
        return Err("só a janela principal instala a atualização".into());
    }
    tauri::async_runtime::spawn_blocking(move || update::install::install_and_restart(&app))
        .await
        .map_err(|e| e.to_string())?
}

/// Fatia 5: os pedidos de permissão em aberto (o card "pedindo algo"), mais
/// antigo primeiro. A mesma lista sai em `agent://asks` a cada mudança.
#[tauri::command]
fn agent_asks() -> Vec<agent::asking::Ask> {
    agent::asking::book().list()
}

/// Fatia 5: o dono dispensou o card. O pedido segue aberto no prompt do
/// agente; só o card some.
#[tauri::command]
fn dismiss_ask(app: AppHandle, id: SessionId) {
    agent::asking::clear(&app, id);
}

/// Proposta 12: a fila de prompts da sessão (só memória). O mesmo estado sai
/// em `prompt-queue://changed` a cada mudança.
#[tauri::command]
async fn prompt_queue_list(id: SessionId) -> agent::prompt_queue::QueueState {
    agent::prompt_queue::book().state(id)
}

/// Enfileira um prompt. Com o agente parado (status `Idle`, que só vem de
/// hook), ele sai na hora; senão espera o fim do turno.
#[tauri::command]
async fn prompt_queue_enqueue(app: AppHandle, id: SessionId, text: String) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("prompt vazio".into());
    }
    off_main(app, move |app, state| {
        let session = state
            .sessions
            .get(id)
            .ok_or_else(|| format!("sessão não encontrada: {id}"))?;
        if !matches!(session.kind, SessionKind::Agent { .. } | SessionKind::Shell) {
            return Err("fila de prompts só em sessão de agente ou pane local".into());
        }
        let idle = matches!(session.status, SessionStatus::Idle { .. });
        let outcome = agent::prompt_queue::book().enqueue(id, idle, text);
        agent::prompt_queue::apply(app, id, outcome);
        Ok(())
    })
    .await?
}

#[tauri::command]
async fn prompt_queue_remove(app: AppHandle, id: SessionId, prompt_id: uuid::Uuid) {
    let outcome = agent::prompt_queue::book().remove(id, prompt_id);
    agent::prompt_queue::apply(&app, id, outcome);
}

/// `order`: todos os ids da fila, na ordem nova.
#[tauri::command]
async fn prompt_queue_reorder(
    app: AppHandle,
    id: SessionId,
    order: Vec<uuid::Uuid>,
) -> Result<(), String> {
    let outcome = agent::prompt_queue::book().reorder(id, &order)?;
    agent::prompt_queue::apply(&app, id, outcome);
    Ok(())
}

#[tauri::command]
async fn prompt_queue_pause(app: AppHandle, id: SessionId) {
    let outcome = agent::prompt_queue::book().pause(id);
    agent::prompt_queue::apply(&app, id, outcome);
}

/// Tira a pausa (da pessoa ou automática). Só manda o próximo se o agente
/// está parado; senão espera o fim do turno.
#[tauri::command]
async fn prompt_queue_resume(app: AppHandle, id: SessionId) {
    let outcome = agent::prompt_queue::book().resume(id);
    agent::prompt_queue::apply(&app, id, outcome);
}

#[tauri::command]
async fn prompt_queue_clear(app: AppHandle, id: SessionId) {
    let outcome = agent::prompt_queue::book().clear(id);
    agent::prompt_queue::apply(&app, id, outcome);
}

/// Fatia 5: o "Ir" do card de pedido — workspace, aba e pane da sessão. Só
/// por clique; o foco da janela nunca troca de pane sozinho.
#[tauri::command]
fn focus_session(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<(), String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    if state.layout.focus_session(id).map_err(|e| e.to_string())? {
        emit_layout(&app, &state);
    }
    Ok(())
}

#[tauri::command]
fn activate_tab(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    id: layout::TabId,
) -> Result<(), String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    state.layout.activate_tab(id).map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn move_tab(
    app: AppHandle,
    state: State<'_, AppState>,
    id: layout::TabId,
    to: usize,
) -> Result<(), String> {
    state.layout.move_tab(id, to).map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// Arrastar na lista lateral: o workspace `id` vai para antes de `anchor`
/// (depois, com `after`). A ordem nova chega à tela pelo `layout-changed`.
#[tauri::command]
fn move_workspace(
    app: AppHandle,
    state: State<'_, AppState>,
    id: layout::WorkspaceId,
    anchor: layout::WorkspaceId,
    after: bool,
) -> Result<(), String> {
    state
        .layout
        .move_workspace(id, anchor, after)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn open_session_in_tab(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    session_id: SessionId,
) -> Result<(), String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    state
        .layout
        .open_session(session_id)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn split_pane(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    pane_id: layout::PaneId,
    kind: layout::SplitKind,
    session_id: SessionId,
) -> Result<layout::PaneId, String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    let id = state
        .layout
        .split_pane(pane_id, kind, session_id)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(id)
}

#[tauri::command]
fn close_pane(
    app: AppHandle,
    state: State<'_, AppState>,
    pane_id: layout::PaneId,
) -> Result<(), String> {
    close_pane_now(&app, &state, pane_id)
}

/// O × do pane: o do app e o do `tyba close`.
fn close_pane_now(
    app: &AppHandle,
    state: &State<'_, AppState>,
    pane_id: layout::PaneId,
) -> Result<(), String> {
    refuse_closing_elsewhere(state, |s| state.layout.pane_of_session(s) == Some(pane_id))?;
    // Desfazer fechamento (2.2): o pane de terminal local fica guardado.
    let on_screen: Vec<SessionId> = state.layout.session_of_pane(pane_id).into_iter().collect();
    if parkable(state, &on_screen) {
        let window = on_screen
            .first()
            .and_then(|s| state.layout.undo_window_of_session(*s));
        let (unbound, hole) = state.layout.park_pane(pane_id).map_err(|e| e.to_string())?;
        let hands = ParkHands(app);
        let now = std::time::Instant::now();
        parked::park(
            &parked::BOOK,
            &hands,
            parked::What::Pane,
            unbound,
            hole,
            window,
            now,
        );
        emit_layout(app, state);
        return Ok(());
    }
    let unbound = state
        .layout
        .close_pane(pane_id)
        .map_err(|e| e.to_string())?;
    dispose_shells(state, &unbound);
    emit_layout(app, state);
    Ok(())
}

/// Os PTYs nos panes da aba `tab`.
fn tab_sessions(state: &AppState, tab: layout::TabId) -> Vec<SessionId> {
    let mut out = Vec::new();
    if let Some(root) = state
        .layout
        .state()
        .workspaces
        .iter()
        .flat_map(|w| w.tabs.iter())
        .find(|t| t.id == tab)
        .and_then(|t| t.root.as_ref())
    {
        root.leaf_sessions(&mut out);
    }
    out
}

/// O fechamento destes PTYs pode ser desfeito: todos são shell (o agente
/// digitado mora num) com o PTY no daemon local, que segura o processo e cuja
/// limpeza do boot o encerra se o app cair. PTY no app (sem daemon, jaula,
/// login, tmux), host, SSH, contêiner e agente aberto pelo TYBA fecham como
/// sempre: no app, um processo parado sobreviveria à queda dele para sempre.
fn parkable(state: &AppState, sessions: &[SessionId]) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return !sessions.is_empty()
        && sessions.iter().all(|id| {
            state
                .sessions
                .get(*id)
                .is_some_and(|s| matches!(s.kind, SessionKind::Shell))
                && state.pty_pool.in_local_daemon(*id)
        });
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (state, sessions);
        false
    }
}

/// Esta instância do app, na anotação dos guardados ([`parked::Owner`]).
fn own_parked_owner() -> &'static parked::Owner {
    static OWN: std::sync::LazyLock<parked::Owner> = std::sync::LazyLock::new(|| {
        let pid = std::process::id();
        parked::Owner {
            pid,
            start: crate::repo::process_start_time(pid),
        }
    });
    &OWN
}

/// O dono de uma anotação ainda roda? Só o mesmo pid com o mesmo início.
fn parked_owner_alive(owner: &parked::Owner) -> parked::Alive {
    match owner.start {
        None => parked::Alive::Unknown,
        Some(start) if crate::repo::process_start_time(owner.pid) == Some(start) => {
            parked::Alive::Yes
        }
        Some(_) => parked::Alive::No,
    }
}

/// O que a máquina do desfazer ([`parked`]) pede ao app.
struct ParkHands<'a>(&'a AppHandle);

impl parked::Hands for ParkHands<'_> {
    fn hold(&self, session: SessionId, stop: bool) -> Result<(), String> {
        #[cfg(unix)]
        return self
            .0
            .state::<AppState>()
            .pty_pool
            .hold(session, stop)
            .map_err(|e| e.to_string());
        #[cfg(not(unix))]
        {
            let _ = (session, stop);
            Err("sem SIGSTOP fora do Unix".into())
        }
    }

    fn dispose(&self, sessions: &[SessionId]) {
        dispose_shells(&self.0.state::<AppState>(), sessions);
    }

    fn kill_now(&self, sessions: &[SessionId]) {
        #[cfg(unix)]
        for id in sessions {
            self.0.state::<AppState>().pty_pool.kill_session_now(*id);
        }
        #[cfg(not(unix))]
        let _ = sessions;
    }

    fn put_back(&self, hole: tyba_registry::Hole) -> Result<(), String> {
        let state = self.0.state::<AppState>();
        state.layout.put_back(hole).map_err(|e| e.to_string())?;
        emit_layout(self.0, &state);
        Ok(())
    }

    fn remember(&self, parked: &[SessionId]) {
        let state = self.0.state::<AppState>();
        // Uma linha por instância: a do TYBA Dev ao lado do build de teste
        // (mesmo banco) fica como está.
        let entries = state
            .store
            .get_setting(parked::KEY_PARKED)
            .ok()
            .flatten()
            .map(|json| parked::parse_entries(&json))
            .unwrap_or_default();
        let entries = parked::with_own(entries, own_parked_owner(), parked);
        if let Ok(json) = serde_json::to_string(&entries) {
            if let Err(e) = state.store.set_setting(parked::KEY_PARKED, &json) {
                eprintln!("[tyba] desfazer: as sessões guardadas não foram anotadas ({e})");
            }
        }
    }

    fn notify(&self, event: parked::Event) {
        let _ = match event {
            // Item 21: só a janela dona recebe o toast — o "Desfazer" de
            // outra recolocaria o pane na sessão dela.
            parked::Event::Parked(notice) => match notice.window.clone() {
                Some(label) => self.0.emit_to(
                    tauri::EventTarget::webview_window(label),
                    parked::EVENT_PARKED,
                    notice,
                ),
                None => self.0.emit(parked::EVENT_PARKED, notice),
            },
            parked::Event::Gone(id) => self.0.emit(parked::EVENT_UNPARKED, id),
        };
    }
}

/// "Desfazer" do toast de pane/aba fechada.
#[tauri::command]
fn undo_close(app: AppHandle, window: tauri::Window, id: uuid::Uuid) -> Result<(), String> {
    // O foco no recolocado vale para esta janela (S3).
    let _in_window = layout::in_window(window.label());
    parked::undo(&parked::BOOK, &ParkHands(&app), id)
}

/// O prazo do desfazer: o que venceu fecha pelo caminho de sempre.
fn spawn_parked_expiry(app: AppHandle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        // Cada item já se protege (`finish`); isto mantém o relógio vivo.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            parked::expire(&parked::BOOK, &ParkHands(&app), std::time::Instant::now())
        }));
    });
}

/// Uma instância caiu com panes guardados: o processo parado (no daemon
/// local ele sobrevive ao app) fecha agora, como fecharia no fim do prazo.
/// Só o que a instância morta guardou ([`parked::left_behind`]): o da outra
/// instância aberta (TYBA Dev de uso e build de teste dividem daemon e
/// banco) fica.
fn end_parked_left_behind(
    store: &Store,
    sessions: &SharedSessionManager,
    pty_pool: &SharedPtyPool,
) {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let another = daemon::previous::another_instance;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let another = || false;
    end_parked_left_behind_with(store, parked_owner_alive, another, |id| {
        sessions.dispose(pty_pool, id);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let _ = pty_pool.kill_unclaimed(id);
    });
}

fn end_parked_left_behind_with(
    store: &Store,
    alive: impl Fn(&parked::Owner) -> parked::Alive,
    another_instance: impl FnOnce() -> bool,
    mut end: impl FnMut(SessionId),
) {
    let entries = store
        .get_setting(parked::KEY_PARKED)
        .ok()
        .flatten()
        .map(|json| parked::parse_entries(&json))
        .unwrap_or_default();
    if entries.is_empty() {
        return;
    }
    let (doomed, keep) = parked::left_behind(entries, alive, another_instance);
    for id in doomed {
        end(id);
    }
    if let Ok(json) = serde_json::to_string(&keep) {
        let _ = store.set_setting(parked::KEY_PARKED, &json);
    }
}

#[tauri::command]
fn focus_pane(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    pane_id: layout::PaneId,
) -> Result<(), String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    state
        .layout
        .focus_pane(pane_id)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// O erro de arrumar panes como a tela o lê: código estável para o que ela
/// trata (o aviso de "último pane da sessão"), o texto do core no resto.
fn layout_ui_error(e: layout::LayoutError) -> crate::error::AppError {
    match e {
        layout::LayoutError::LastPaneOfWorkspace(_) => {
            crate::error::AppError::new("layout.last_pane_of_workspace")
        }
        layout::LayoutError::NotASplit(_) => crate::error::AppError::new("layout.not_a_split"),
        other => crate::error::AppError::new("layout.failed").with("detail", other.to_string()),
    }
}

/// Maximiza o pane na aba (ou desfaz). Devolve se ficou com zoom.
#[tauri::command]
fn toggle_pane_zoom(
    app: AppHandle,
    state: State<'_, AppState>,
    pane_id: layout::PaneId,
) -> Result<bool, crate::error::AppError> {
    let zoomed = state.layout.toggle_zoom(pane_id).map_err(layout_ui_error)?;
    emit_layout(&app, &state);
    Ok(zoomed)
}

/// Troca dois panes de lugar, sem mexer no foco.
#[tauri::command]
fn swap_panes(
    app: AppHandle,
    state: State<'_, AppState>,
    a: layout::PaneId,
    b: layout::PaneId,
) -> Result<(), crate::error::AppError> {
    state.layout.swap_panes(a, b).map_err(layout_ui_error)?;
    emit_layout(&app, &state);
    Ok(())
}

/// Troca o pane com o vizinho daquele lado (sem lado: o primeiro que houver);
/// `null` sem vizinho.
#[tauri::command]
fn swap_pane_with_neighbor(
    app: AppHandle,
    state: State<'_, AppState>,
    pane_id: layout::PaneId,
    direction: Option<layout::arrange::Direction>,
) -> Result<Option<layout::PaneId>, crate::error::AppError> {
    let other = state
        .layout
        .swap_with_neighbor(pane_id, direction)
        .map_err(layout_ui_error)?;
    if other.is_some() {
        emit_layout(&app, &state);
    }
    Ok(other)
}

/// Leva o pane para um lado de `anchor_id`, com a sessão de sempre.
#[tauri::command]
fn move_pane(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    pane_id: layout::PaneId,
    anchor_id: layout::PaneId,
    side: layout::arrange::Direction,
    share: Option<f64>,
) -> Result<(), crate::error::AppError> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    state
        .layout
        .move_pane(pane_id, anchor_id, side, share)
        .map_err(layout_ui_error)?;
    emit_layout(&app, &state);
    Ok(())
}

/// Leva o pane para outra aba (`tab_id`) ou para uma aba nova (`null`).
#[tauri::command]
fn move_pane_to_tab(
    app: AppHandle,
    state: State<'_, AppState>,
    pane_id: layout::PaneId,
    tab_id: Option<layout::TabId>,
) -> Result<(), crate::error::AppError> {
    state
        .layout
        .move_pane_to_tab(pane_id, tab_id)
        .map_err(layout_ui_error)?;
    emit_layout(&app, &state);
    Ok(())
}

/// Foca o vizinho do pane com foco na direção pedida; `null` sem vizinho.
#[tauri::command]
fn focus_direction(
    app: AppHandle,
    state: State<'_, AppState>,
    direction: layout::arrange::Direction,
) -> Result<Option<layout::PaneId>, String> {
    let to = state
        .layout
        .focus_direction(direction)
        .map_err(|e| e.to_string())?;
    if to.is_some() {
        emit_layout(&app, &state);
    }
    Ok(to)
}

/// Volta ao pane que tinha o foco antes; `null` sem histórico.
#[tauri::command]
fn focus_back(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<layout::PaneId>, String> {
    let to = state.layout.focus_back().map_err(|e| e.to_string())?;
    if to.is_some() {
        emit_layout(&app, &state);
    }
    Ok(to)
}

#[tauri::command]
fn set_split_ratio(
    app: AppHandle,
    state: State<'_, AppState>,
    pane_id: layout::PaneId,
    ratio: f64,
    commit: Option<bool>,
) -> Result<(), String> {
    state
        .layout
        .set_split_ratio(pane_id, ratio, commit.unwrap_or(true))
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
// Docker num host remoto fala por ssh: a chamada leva segundos, não milissegundos.
// Comando síncrono do Tauri roda na main thread e congelaria a janela inteira —
// terminal junto. O trabalho bloqueante sai da main thread.
async fn docker_blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn docker_available(
    state: State<'_, AppState>,
    host: Option<String>,
) -> Result<bool, String> {
    let docker = Arc::clone(&state.docker);
    docker_blocking(move || docker.available(host.as_deref())).await
}

#[tauri::command]
async fn docker_list_containers(
    state: State<'_, AppState>,
    repo_root: Option<String>,
    all: bool,
    host: Option<String>,
) -> Result<Vec<docker::ContainerInfo>, String> {
    let docker = Arc::clone(&state.docker);
    docker_blocking(move || {
        docker
            // Filtro por projeto compara caminho local do compose: num host
            // remoto o caminho é de lá, então filtrar por repo daqui zeraria a
            // lista.
            .list(
                if host.is_some() {
                    None
                } else {
                    repo_root.as_deref()
                },
                all,
                host.as_deref(),
            )
            .map_err(|e| e.to_string())
    })
    .await?
}

/// `bash` se o container tiver (sem rc: o `/etc/bash.bashrc` do Debian
/// sobrescreveria o prompt), senão `sh`. O prompt é o marcador azul do container.
const CONTAINER_SHELL_SCRIPT: &str = "if command -v bash >/dev/null 2>&1; then export PS1='\\[\\e[34m\\]'\"$TYBA_CTR\"' ❯\\[\\e[0m\\] '; exec bash --norc -i; else export PS1=\"$(printf '\\033[34m')$TYBA_CTR ❯$(printf '\\033[0m') \"; exec sh -i; fi";

fn open_container_tab(
    app: &AppHandle,
    state: &State<'_, AppState>,
    container_id: &str,
    tab: docker::ContainerTab,
    host: Option<&str>,
) -> Result<(), String> {
    let name = state
        .docker
        .ensure_known(container_id, host)
        .map_err(|e| e.to_string())?;

    if let Some(existing) = state.docker.tab_session(container_id, tab) {
        if state.sessions.get(existing).is_some() {
            state
                .layout
                .open_session(existing)
                .map_err(|e| e.to_string())?;
            emit_layout(app, state);
            return Ok(());
        }
    }
    // Container remoto mora dentro do host: cai no grupo e na cor daquele host,
    // com o alias no nome. O workspace do Docker é o balaio da máquina local —
    // misturar os dois deixa `sh: postgres` do Mac igual ao da VPS, e o estrago
    // de confundir é grande.
    let remote = host.and_then(|alias| {
        let host = state
            .store
            .load_hosts()
            .ok()?
            .into_iter()
            .find(|h| h.alias == alias)?;
        Some(host)
    });
    // A aba nasce ao lado das do workspace em uso; sem workspace ativo, no
    // workspace do Docker.
    let active = state.layout.state().active_workspace;
    let workspace_id = match (&remote, active) {
        (Some(_), _) => None,
        (None, Some(ws)) => Some(ws),
        (None, None) => Some(state.layout.docker_workspace().map_err(|e| e.to_string())?),
    };

    if let Some(alias) = host {
        crate::ssh::command::require_session_if_password(alias).map_err(|e| e.to_string())?;
    }
    let bin = docker::docker_bin().ok_or("binário docker não encontrado")?;
    let (args, title) = container_command(container_id, tab, &name, host)?;

    let session = match &remote {
        // Container do host tem workspace próprio: `create_tab` sem alvo cai no
        // workspace ATIVO — foi assim que o shell entrou (e renomeou) a sessão
        // ssh do usuário em vez de nascer do lado dela.
        Some(h) => {
            let title = format!("{} · {title}", h.alias);
            let handle = app.clone();
            let session = state
                .sessions
                .create_command_session(
                    app.clone(),
                    &state.pty_pool,
                    bin.as_path(),
                    &args,
                    &[],
                    title.clone(),
                    None,
                    100,
                    30,
                    SessionKind::Container {
                        host_id: Some(h.id.clone()),
                        container_id: container_id.to_string(),
                    },
                    crate::session::SessionOwner::Grid,
                    None,
                    move |id| session_exited(&handle, id),
                )
                .map_err(|e| e.to_string())?;
            let group = h.group_id.as_ref().and_then(|gid| {
                state
                    .store
                    .load_host_groups()
                    .ok()?
                    .into_iter()
                    .find(|g| &g.id == gid)
                    .map(|g| g.name)
            });
            state
                .layout
                .create_workspace_tagged(
                    &title,
                    None,
                    session.id,
                    layout::Tag {
                        lock_name: true,
                        color: h.color.clone(),
                        group,
                    },
                )
                .map_err(|e| e.to_string())?;
            emit_layout(app, state);
            session.id
        }
        None => spawn_tab_session(
            app,
            state,
            bin.as_path(),
            &args,
            title.clone(),
            None,
            &title,
            workspace_id,
            SessionKind::Container {
                host_id: None,
                container_id: container_id.to_string(),
            },
        )?,
    };
    state.docker.remember_tab(container_id, tab, session);
    Ok(())
}

/// Linha de comando do `docker` para a aba/tela de container: `logs -f` ou o
/// `exec -it … sh` do shell, já com `-H` do host remoto. Devolve (args, título).
fn container_command(
    container_id: &str,
    tab: docker::ContainerTab,
    name: &str,
    host: Option<&str>,
) -> Result<(Vec<String>, String), String> {
    let (args, title) = match tab {
        docker::ContainerTab::Logs => (
            vec![
                "logs".to_string(),
                "-f".to_string(),
                "--tail".to_string(),
                "200".to_string(),
                container_id.to_string(),
            ],
            format!("logs: {name}"),
        ),
        docker::ContainerTab::Shell | docker::ContainerTab::ScreenShell => (
            vec![
                "exec".to_string(),
                "-it".to_string(),
                // O nome vai por env, nunca interpolado no script: o prompt
                // azul diz "isto é o container" sem abrir porta para injeção.
                "-e".to_string(),
                format!(
                    "TYBA_CTR={}",
                    name.chars()
                        .filter(|c| c.is_ascii_alphanumeric() || "_.-".contains(*c))
                        .collect::<String>()
                ),
                container_id.to_string(),
                "sh".to_string(),
                "-c".to_string(),
                CONTAINER_SHELL_SCRIPT.to_string(),
            ],
            format!("sh: {name}"),
        ),
    };

    // `-H` é flag global do docker e vem antes do subcomando: evita carregar
    // env pelo spawn e deixa o alvo explícito na própria linha de comando.
    let args = match docker::docker_host_env(host).map_err(|e| e.to_string())? {
        Some(target) => {
            let mut with_host = vec!["-H".to_string(), target];
            with_host.extend(args);
            with_host
        }
        None => args,
    };
    Ok((args, title))
}

#[allow(clippy::too_many_arguments)]
fn spawn_tab_session(
    app: &AppHandle,
    state: &State<'_, AppState>,
    program: &std::path::Path,
    args: &[String],
    title: String,
    cwd: Option<&std::path::Path>,
    fallback_workspace: &str,
    workspace_id: Option<layout::WorkspaceId>,
    kind: SessionKind,
) -> Result<SessionId, String> {
    let handle = app.clone();
    let session = state
        .sessions
        .create_command_session(
            app.clone(),
            &state.pty_pool,
            program,
            args,
            &[],
            title,
            cwd,
            100,
            30,
            kind,
            crate::session::SessionOwner::Grid,
            None,
            move |id| session_exited(&handle, id),
        )
        .map_err(|e| e.to_string())?;

    if let Err(e) = state.layout.create_tab(session.id, workspace_id) {
        if matches!(e, layout::LayoutError::NoActiveWorkspace) {
            state
                .layout
                .create_workspace(fallback_workspace, None, session.id)
                .map_err(|e| e.to_string())?;
        } else {
            return Err(e.to_string());
        }
    }
    emit_layout(app, state);
    Ok(session.id)
}

#[derive(serde::Serialize)]
struct EditorTabOpened {
    session: SessionId,
    rel: String,
    view: String,
}

/// Abre (ou foca) um arquivo na tela de Arquivos da sessão — todo "abrir
/// arquivo" do app cai aqui (telas-cheias). `path` pode ser absoluto (link de
/// log já mapeado para o host) ou relativo à raiz/repo da sessão. Sem
/// `session`, tenta as sessões do workspace ativo, da em foco para as demais.
/// `preview`: aba em pré-visualização (clique simples na árvore).
#[tauri::command]
async fn open_editor_tab(
    app: AppHandle,
    state: State<'_, AppState>,
    session: Option<SessionId>,
    path: String,
    preview: Option<bool>,
) -> Result<EditorTabOpened, String> {
    let candidates = match session {
        Some(s) => vec![s],
        None => state.layout.active_sessions(),
    };
    open_in_files_screen(&app, &state, candidates, &path, preview.unwrap_or(false)).await
}

/// O corpo de `open_editor_tab`: a primeira sessão de `candidates` cuja raiz
/// contém `path` recebe o arquivo na tela de Arquivos.
async fn open_in_files_screen(
    app: &AppHandle,
    state: &State<'_, AppState>,
    candidates: Vec<SessionId>,
    path: &str,
    preview: bool,
) -> Result<EditorTabOpened, String> {
    let mut last_err = "nenhuma sessão para abrir o arquivo".to_string();
    for sid in candidates {
        let (root, remote) = match remote_target(state, sid) {
            Some(t) => {
                let (rf, alias, tmux) = t?;
                let root = open_remote_panel(rf, sid, alias, tmux).await?.info().root;
                (std::path::PathBuf::from(root), true)
            }
            None => match state
                .files
                .ensure(app, sid, || resolve_files_root(state, sid))
            {
                Ok((root, _)) => (root, false),
                Err(e) => {
                    last_err = e;
                    continue;
                }
            },
        };
        let repo_root = if remote {
            None
        } else {
            files::find_repo_root(&root)
        };
        // `~/x` só é o home daqui em sessão local; no remoto o `~` é do outro
        // host e segue como veio.
        let home = if remote { None } else { ssh::home_dir() };
        let asked = files::expand_local_home(path, home.as_deref());
        match files::editor_rel_path(&root, repo_root.as_deref(), &asked, |p| {
            remote || p.is_file()
        }) {
            Ok(rel) => {
                let view = layout::editor_view(sid, &rel);
                let files_view = layout::files_view(sid);
                let previous = session_side_view(state, sid);
                state
                    .layout
                    .open_file_screen(sid, &view, preview)
                    .map_err(|e| e.to_string())?;
                close_orphaned_files_panel(state, previous, Some(&files_view));
                emit_layout(app, state);
                return Ok(EditorTabOpened {
                    session: sid,
                    rel,
                    view,
                });
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Foca uma aba interna da tela de Arquivos.
#[tauri::command]
fn files_screen_activate(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    view: String,
) -> Result<(), String> {
    let changed = state
        .layout
        .with_screens(workspace, |s| s.files.activate(&view))
        .map_err(|e| e.to_string())?;
    if changed {
        emit_layout(&app, &state);
    }
    Ok(())
}

/// Tira a aba da pré-visualização (o buffer ficou sujo, duplo clique).
#[tauri::command]
fn files_screen_pin(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    view: String,
) -> Result<(), String> {
    let changed = state
        .layout
        .with_screens(workspace, |s| s.files.pin(&view))
        .map_err(|e| e.to_string())?;
    if changed {
        emit_layout(&app, &state);
    }
    Ok(())
}

/// Fecha uma aba interna da tela de Arquivos. Sem aba nem tela da sessão, o
/// watcher e o LSP dela são soltos.
#[tauri::command]
fn files_screen_close(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    view: String,
) -> Result<(), String> {
    state
        .layout
        .with_screens(workspace, |s| s.files.close(&view))
        .map_err(|e| e.to_string())?;
    if let Some(session) = layout::editor_view_session(&view) {
        let screen_open = state
            .layout
            .state()
            .workspaces
            .iter()
            .any(|w| w.side_view.as_deref() == Some(layout::files_view(session).as_str()));
        if !screen_open && !state.layout.has_editor_tabs(session) {
            close_files_panel(&state, session);
        }
    }
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn files_screen_section(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    section: layout::screens::FilesSection,
) -> Result<(), String> {
    state
        .layout
        .with_screens(workspace, |s| s.files.section = section)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// "Buscar no projeto": texto nos arquivos rastreados da sessão (`git grep`).
/// Sessão remota ainda não tem.
#[tauri::command]
async fn files_grep(
    app: AppHandle,
    id: SessionId,
    query: String,
    limit: Option<usize>,
) -> Result<files::grep::GrepOutcome, crate::error::AppError> {
    let cap = limit.unwrap_or(200).min(1000);
    off_main(app, move |app, state| {
        if remote_target(&state, id).is_some() {
            return Err(crate::error::AppError::new("files.grep_remote"));
        }
        let (root, _) = state
            .files
            .ensure(app, id, || resolve_files_root(&state, id))
            .map_err(|e| crate::error::AppError::new("files.grep_failed").with("detail", e))?;
        files::grep::grep(&root, &query, cap)
            .map_err(|e| crate::error::AppError::new("files.grep_failed").with("detail", e))
    })
    .await
    .map_err(|e| crate::error::AppError::new("files.grep_failed").with("detail", e))?
}

/// Shells locais vivos (shell e agente) com o pid do líder: é a âncora da
/// origem "sessão do TYBA".
fn services_ctx(state: &AppState) -> services::Ctx {
    let shells = state
        .sessions
        .list()
        .into_iter()
        .filter(|s| matches!(s.kind, SessionKind::Shell | SessionKind::Agent { .. }))
        .filter_map(|s| state.pty_pool.leader_pid(s.id).map(|pid| (s.id, pid)))
        .collect();
    services::Ctx::current(shells)
}

fn emit_session_ports(
    app: &AppHandle,
    state: &AppState,
    scan: &services::Scan,
    ctx: &services::Ctx,
) {
    if state.services.set_chip(services::session_ports(scan, ctx)) {
        let _ = app.emit(services::EVENT_SESSION_PORTS, state.services.chip());
    }
}

/// O poll lento do chip da sidebar. Sem shell aberto, nem varre.
fn poll_session_ports(app: &AppHandle) {
    let state = app.state::<AppState>();
    let ctx = services_ctx(&state);
    if ctx.shells.is_empty() {
        if state.services.set_chip(Default::default()) {
            let _ = app.emit(services::EVENT_SESSION_PORTS, state.services.chip());
        }
        return;
    }
    match services::scan_local(false) {
        Ok(scan) => emit_session_ports(app, &state, &scan, &ctx),
        Err(e) => {
            crate::diag!("services", "varredura do chip falhou: code={}", e.code);
            // Falha que persiste: a porta antiga não fica afirmada.
            if state.services.chip_scan_failed() {
                let _ = app.emit(services::EVENT_SESSION_PORTS, state.services.chip());
            }
        }
    }
}

#[derive(serde::Serialize)]
#[serde(tag = "target", rename_all = "snake_case")]
enum ServicesList {
    Local {
        ports: Vec<services::PortEntry>,
    },
    Remote {
        alias: String,
        ports: Vec<services::remote::RemotePort>,
    },
}

/// O que escuta na máquina da sessão: a local, ou o servidor numa sessão SSH
/// (só leitura). Chamado a cada ~3 s com a tela aberta.
#[tauri::command]
async fn services_list(app: AppHandle, id: Option<SessionId>) -> Result<ServicesList, AppError> {
    off_main(app, move |app, state| {
        // Sem sessão (a tela aberta pelo Workspace/Orbit): a máquina local.
        if let Some((host_id, alias, _)) = id.and_then(|id| ssh_target(&state, id)) {
            let out = state
                .host_queries
                .get(&host_id, &alias)
                .exec_script(&services::remote::script())?;
            if out.code == 127 {
                return Err(AppError::new("services.remote_no_ss"));
            }
            if out.code == 3 {
                return Err(AppError::new("services.remote_ss_failed"));
            }
            return Ok(ServicesList::Remote {
                alias,
                ports: services::remote::parse_ss(&out.stdout),
            });
        }
        let ctx = services_ctx(&state);
        let scan = services::scan_local(true)?;
        emit_session_ports(app, &state, &scan, &ctx);
        Ok(ServicesList::Local {
            ports: services::build_ports(&scan, &ctx),
        })
    })
    .await
    .map_err(|e| AppError::new("services.scan_failed").with("detail", e))?
}

/// Árvore do processo e quem vai junto no encerrar.
#[tauri::command]
async fn services_detail(app: AppHandle, pid: u32) -> Result<services::Detail, AppError> {
    off_main(app, move |_app, state| {
        let ctx = services_ctx(&state);
        let scan = services::scan_processes()?;
        Ok(services::build_detail(&scan, &ctx, pid))
    })
    .await
    .map_err(|e| AppError::new("services.scan_failed").with("detail", e))?
}

/// Seção Processos: a árvore de cada sessão.
#[tauri::command]
async fn services_processes(app: AppHandle) -> Result<Vec<services::SessionProcs>, AppError> {
    off_main(app, move |_app, state| {
        let ctx = services_ctx(&state);
        let scan = services::scan_processes()?;
        Ok(services::build_processes(&scan, &ctx))
    })
    .await
    .map_err(|e| AppError::new("services.scan_failed").with("detail", e))?
}

/// SIGTERM no grupo do processo. `start_ms` é a identidade vista na lista: o
/// core confere de novo antes do sinal. A UI sempre confirmou antes; `group`
/// é o grupo que a confirmação mostrou (`None` = só o processo).
#[tauri::command]
async fn services_kill(
    app: AppHandle,
    pid: u32,
    start_ms: u64,
    group: Option<u32>,
) -> Result<services::KillOutcome, AppError> {
    off_main(app, move |app, state| {
        let ctx = services_ctx(&state);
        let runs = app.try_state::<orbit::run::SharedRuns>();
        state
            .services
            .terminate(&ctx, pid, start_ms, group, |session| {
                if let (Some(runs), Some(session)) = (runs, session) {
                    runs.owner_stopped_session(&session.to_string());
                }
            })
    })
    .await
    .map_err(|e| AppError::new("services.kill_failed").with("detail", e))?
}

/// SIGKILL: segundo comando explícito, só ≥ 5 s depois do TERM.
#[tauri::command]
async fn services_force_kill(
    app: AppHandle,
    pid: u32,
    start_ms: u64,
    group: Option<u32>,
) -> Result<services::KillOutcome, AppError> {
    off_main(app, move |_app, state| {
        let ctx = services_ctx(&state);
        state.services.force(&ctx, pid, start_ms, group)
    })
    .await
    .map_err(|e| AppError::new("services.kill_failed").with("detail", e))?
}

/// As portas de cada sessão (o chip da sidebar), do último retrato.
#[tauri::command]
fn services_session_ports(
    state: State<'_, AppState>,
) -> std::collections::HashMap<SessionId, Vec<u16>> {
    state.services.chip()
}

/// "Trazer para cá": túnel local para uma porta do servidor da sessão SSH,
/// na mesma porta se estiver livre.
#[tauri::command]
async fn services_bring_here(
    app: AppHandle,
    session_id: SessionId,
    port: u16,
) -> Result<crate::ssh::tunnel::SessionTunnel, AppError> {
    off_main(app, move |_app, state| {
        if port == 0 {
            return Err(AppError::new("ssh.tunnel_port_invalid"));
        }
        let probe = |p: u16| crate::ssh::tunnel::Tunnel {
            kind: crate::ssh::tunnel::TunnelKind::Local,
            listen_port: p,
            listen_host: None,
            target_host: Some("localhost".into()),
            target_port: Some(port),
        };
        // O bind de teste não basta: com SO_REUSEADDR, 127.0.0.1:P liga por
        // cima de quem escuta em *:P. Porta que o lsof vê é ocupada.
        let busy: std::collections::HashSet<u16> = services::listen::listeners()
            .unwrap_or_default()
            .into_iter()
            .map(|l| l.port)
            .collect();
        let local = services::remote::pick_local_port(port, |p| {
            services::remote::free_locally(p, &busy, |p| {
                crate::ssh::tunnel::local_port_free(&probe(p))
            })
        })
        .ok_or_else(|| {
            AppError::new("ssh.tunnel_open_failed")
                .with("port", port.to_string())
                .with("detail", "nenhuma porta local livre perto dessa")
        })?;
        open_tunnel_now(&state, session_id, probe(local), false)
    })
    .await
    .map_err(|e| AppError::new("ssh.tunnel_control_failed").with("detail", e))?
}

/// Seção do trilho da tela de Serviços.
#[tauri::command]
fn services_screen_section(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    section: layout::screens::ServicesSection,
) -> Result<(), String> {
    state
        .layout
        .with_screens(workspace, |s| s.services.section = section)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// "Só das minhas sessões".
#[tauri::command]
fn services_screen_only_mine(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    only_mine: bool,
) -> Result<(), String> {
    state
        .layout
        .with_screens(workspace, |s| s.services.only_mine = only_mine)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// Porta escolhida (o detalhe).
#[tauri::command]
fn services_screen_select(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    port: Option<u16>,
    pid: Option<u32>,
) -> Result<(), String> {
    let selected = match (port, pid) {
        (Some(port), Some(pid)) => Some(layout::screens::SelectedPort { port, pid }),
        (None, None) => None,
        _ => return Err("porta e pid vêm juntos".into()),
    };
    state
        .layout
        .with_screens(workspace, |s| s.services.selected = selected)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// Seção do trilho da tela de Docker.
#[tauri::command]
fn docker_screen_section(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    section: layout::screens::DockerSection,
) -> Result<(), String> {
    state
        .layout
        .with_screens(workspace, |s| s.docker.section = section)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// Container escolhido na tela de Docker. Id fora do formato é recusado.
#[tauri::command]
fn docker_screen_select(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    container: Option<String>,
) -> Result<(), String> {
    if let Some(id) = container.as_deref() {
        if !docker::is_valid_container_id(id) {
            return Err("container inválido".into());
        }
    }
    state
        .layout
        .with_screens(workspace, |s| s.docker.container = container)
        .map_err(|e| e.to_string())?;
    // `emit_layout` também solta/segura o `docker logs -f`.
    emit_layout(&app, &state);
    Ok(())
}

/// Logs | Shell | Arquivos | Detalhes do container escolhido.
#[tauri::command]
fn docker_screen_pane(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    pane: layout::screens::ContainerPane,
) -> Result<(), String> {
    state
        .layout
        .with_screens(workspace, |s| s.docker.pane = pane)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// Projeto escolhido na seção Compose. Nome fora do formato é recusado.
#[tauri::command]
fn docker_screen_project(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    project: Option<String>,
) -> Result<(), String> {
    if project
        .as_deref()
        .is_some_and(|p| !docker::is_valid_project_name(p))
    {
        return Err("projeto inválido".into());
    }
    state
        .layout
        .with_screens(workspace, |s| s.docker.project = project)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// "Ocultar parados" da seção Compose.
#[tauri::command]
fn docker_screen_hide_stopped(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    hide: bool,
) -> Result<(), String> {
    state
        .layout
        .with_screens(workspace, |s| s.docker.hide_stopped = hide)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// Logs/Shell de um serviço na seção Compose: o container em Containers, de
/// uma vez (seção, container e painel).
#[tauri::command]
fn docker_screen_show(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace: layout::WorkspaceId,
    container: String,
    pane: layout::screens::ContainerPane,
) -> Result<(), String> {
    if !docker::is_valid_container_id(&container) {
        return Err("container inválido".into());
    }
    state
        .layout
        .with_screens(workspace, |s| s.docker.show_container(container, pane))
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// O shell (PTY de `docker exec`) que mora DENTRO da tela de Docker: sem aba,
/// um por container, reaproveitado enquanto vivo. Morre quando a tela fecha.
#[tauri::command]
async fn docker_screen_shell(
    app: AppHandle,
    container_id: String,
    host: Option<String>,
) -> Result<SessionId, String> {
    off_main(app, move |app, state| {
        screen_container_session(
            app,
            &state,
            &container_id,
            host.as_deref(),
            docker::ContainerTab::ScreenShell,
        )
    })
    .await?
}

/// Sessão de terminal sem aba que mora na tela de Docker (`ScreenShell`).
fn screen_container_session(
    app: &AppHandle,
    state: &State<'_, AppState>,
    container_id: &str,
    host: Option<&str>,
    tab: docker::ContainerTab,
) -> Result<SessionId, String> {
    debug_assert!(tab.is_screen());
    let name = state
        .docker
        .ensure_known(container_id, host)
        .map_err(|e| e.to_string())?;
    let session = state.docker.screen_session(
        container_id,
        tab,
        |existing| match state.sessions.get(existing).map(|s| s.status) {
            Some(SessionStatus::Exited { .. } | SessionStatus::Failed { .. }) => {
                state.sessions.dispose(&state.pty_pool, existing);
                false
            }
            Some(_) => true,
            None => false,
        },
        || -> Result<SessionId, String> {
            if let Some(alias) = host {
                crate::ssh::command::require_session_if_password(alias)
                    .map_err(|e| e.to_string())?;
            }
            let host_id = match host {
                Some(alias) => Some(
                    state
                        .store
                        .load_hosts()
                        .ok()
                        .and_then(|hosts| hosts.into_iter().find(|h| h.alias == alias))
                        .map(|h| h.id)
                        .ok_or("host não encontrado")?,
                ),
                None => None,
            };
            let bin = docker::docker_bin().ok_or("binário docker não encontrado")?;
            let (args, title) = container_command(container_id, tab, &name, host)?;
            let title = match host {
                Some(alias) => format!("{alias} · {title}"),
                None => title,
            };
            let handle = app.clone();
            let session = state
                .sessions
                .create_command_session(
                    app.clone(),
                    &state.pty_pool,
                    bin.as_path(),
                    &args,
                    &[],
                    title,
                    None,
                    100,
                    30,
                    SessionKind::Container {
                        host_id,
                        container_id: container_id.to_string(),
                    },
                    crate::session::SessionOwner::Grid,
                    None,
                    move |id| session_exited(&handle, id),
                )
                .map_err(|e| e.to_string())?;
            Ok(session.id)
        },
    )?;
    // Corrida: a tela pode ter fechado durante o spawn, com o `emit_layout`
    // do fechamento passando antes do registro acima — ninguém soltaria esta
    // sessão depois. A entrada que sobra aponta para sessão morta e é
    // recriada/esquecida pelos caminhos de sempre.
    if !docker_screen_open(&state.layout.state()) {
        state.sessions.dispose(&state.pty_pool, session);
        return Err("a tela de Docker foi fechada".into());
    }
    Ok(session)
}

/// Imagens do alvo (seção Imagens da tela de Docker, só leitura).
#[tauri::command]
async fn docker_list_images(
    state: State<'_, AppState>,
    host: Option<String>,
) -> Result<Vec<docker::ImageInfo>, String> {
    let docker = Arc::clone(&state.docker);
    docker_blocking(move || docker.images(host.as_deref()).map_err(|e| e.to_string())).await?
}

/// Volumes do alvo (seção Volumes da tela de Docker, só leitura).
#[tauri::command]
async fn docker_list_volumes(
    state: State<'_, AppState>,
    host: Option<String>,
) -> Result<Vec<docker::VolumeInfo>, String> {
    let docker = Arc::clone(&state.docker);
    docker_blocking(move || docker.volumes(host.as_deref()).map_err(|e| e.to_string())).await?
}

/// Diff da sessão como ABA (ao lado das de terminal), com o mesmo conteúdo do
/// painel de diff.
#[tauri::command]
async fn open_diff_content_tab(app: AppHandle, id: SessionId) -> Result<(), String> {
    off_main(app, move |app, state| {
        session_repo_context(&state, id)?;
        let ws = state.layout.workspace_of_session(id);
        state
            .layout
            .open_content_tab(ws, &layout::session_diff_view(id))
            .map_err(|e| e.to_string())?;
        emit_layout(app, &state);
        Ok(())
    })
    .await?
}

/// ⌘[ — volta para a aba usada antes da atual.
#[tauri::command]
fn back_tab(app: AppHandle, state: State<'_, AppState>) -> Result<bool, String> {
    let moved = state.layout.back_tab().map_err(|e| e.to_string())?;
    if moved {
        emit_layout(&app, &state);
    }
    Ok(moved)
}

/// Aba de conteúdo de container a partir do painel lateral: `logs` (view
/// estruturada), `shell` (PTY de `docker exec`) ou `files` (painel lateral,
/// só leitura). Nasce no workspace em uso, ao lado das abas de terminal.
#[tauri::command]
async fn container_open_tab(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    kind: String,
    container_id: String,
    host: Option<String>,
) -> Result<(), String> {
    let docker = Arc::clone(&state.docker);
    let id = container_id.clone();
    let probe_host = host.clone();
    docker_blocking(move || docker.ensure_known(&id, probe_host.as_deref()))
        .await?
        .map_err(|e| e.to_string())?;
    // A mudança de sessão ativa vale para esta janela (S3b): depois do
    // último `await` (o guarda não é `Send`). O clique pode chegar antes do
    // foco da janela: ela vira a da vez aqui, e todos os ramos abaixo agem na
    // sessão que ela mostra (gate da S3b).
    let _in_window = layout::in_window(window.label());
    if state
        .layout
        .window_focused(window.label())
        .map_err(|e| e.to_string())?
    {
        emit_layout(&app, &state);
    }
    match (kind.as_str(), host.as_deref()) {
        ("shell", _) => open_container_tab(
            &app,
            &state,
            &container_id,
            docker::ContainerTab::Shell,
            host.as_deref(),
        ),
        // Logs e arquivos estruturados leem o docker local; o do host remoto
        // continua no terminal de `docker logs -f`.
        ("logs", Some(_)) => open_container_tab(
            &app,
            &state,
            &container_id,
            docker::ContainerTab::Logs,
            host.as_deref(),
        ),
        ("logs", None) => {
            let view = format!("{}{container_id}", layout::VIEW_CONTAINER_LOGS_PREFIX);
            let ws = match state.layout.state().active_workspace {
                Some(ws) => ws,
                None => state.layout.docker_workspace().map_err(|e| e.to_string())?,
            };
            state
                .layout
                .open_content_tab(Some(ws), &view)
                .map_err(|e| e.to_string())?;
            emit_layout(&app, &state);
            Ok(())
        }
        ("files", Some(_)) => Err("arquivos de container remoto ainda não são suportados".into()),
        ("files", None) => {
            let view = format!("{}{container_id}", layout::VIEW_CONTAINER_FILES_PREFIX);
            let previous = state
                .layout
                .state()
                .active_workspace
                .and_then(|ws| workspace_side_view(&state, ws));
            state
                .layout
                .open_active_side_view(&view)
                .map_err(|e| e.to_string())?;
            close_orphaned_files_panel(&state, previous, None);
            emit_layout(&app, &state);
            Ok(())
        }
        (other, _) => Err(format!("aba de container desconhecida: {other}")),
    }
}

/// Liga (ou reaproveita) o `docker logs -f` do container e devolve o que já
/// foi lido. As linhas novas chegam em lote por `docker-logs://<id>`. Com
/// `host`, o seguidor fala com o docker do servidor (`DOCKER_HOST=ssh://`).
#[tauri::command]
async fn docker_logs_start(
    app: AppHandle,
    state: State<'_, AppState>,
    container_id: String,
    host: Option<String>,
) -> Result<docker::logs::LogsSnapshot, String> {
    // Aba já fechada (corrida com o fechamento): não liga seguidor que nenhum
    // `emit_layout` voltaria a soltar.
    if !layout::open_log_containers(&state.layout.state()).contains(&container_id) {
        return Err("aba de logs não está aberta".into());
    }
    let docker = Arc::clone(&state.docker);
    let logs = Arc::clone(&state.docker_logs);
    docker_blocking(move || {
        // Sem inspect (container removido) ainda dá para ler o que houver;
        // só os links de arquivo ficam desabilitados. No remoto o mount aponta
        // para o disco do servidor, não deste Mac: nem se pergunta (uma ida a
        // menos), e os links de stack trace ficam de fora.
        let mapping = match host {
            Some(_) => docker::logs::PathMapping::default(),
            None => docker
                .detail(&container_id, None)
                .map(|d| docker::logs::PathMapping {
                    workdir: d.workdir,
                    mounts: d.mounts,
                })
                .unwrap_or_default(),
        };
        let event = format!("docker-logs://{container_id}");
        let emit: docker::logs::Emit = Arc::new(move |batch| {
            let _ = app.emit(&event, batch);
        });
        logs.start(&container_id, mapping, emit, |since| {
            docker::spawn_logs_follow(&container_id, since.as_deref(), host.as_deref())
                .map_err(|e| e.to_string())
        })
    })
    .await?
}

#[tauri::command]
async fn docker_container_detail(
    state: State<'_, AppState>,
    container_id: String,
    host: Option<String>,
) -> Result<docker::ContainerDetail, String> {
    let docker = Arc::clone(&state.docker);
    docker_blocking(move || {
        docker
            .detail(&container_id, host.as_deref())
            .map_err(|e| e.to_string())
    })
    .await?
}

#[tauri::command]
async fn docker_container_stats(
    state: State<'_, AppState>,
    container_id: String,
    host: Option<String>,
) -> Result<docker::ContainerStats, String> {
    let docker = Arc::clone(&state.docker);
    docker_blocking(move || {
        docker
            .stats(&container_id, host.as_deref())
            .map_err(|e| e.to_string())
    })
    .await?
}

#[tauri::command]
async fn docker_container_action(
    state: State<'_, AppState>,
    container_id: String,
    action: docker::ContainerAction,
    host: Option<String>,
) -> Result<(), String> {
    let docker = Arc::clone(&state.docker);
    let logs = Arc::clone(&state.docker_logs);
    docker_blocking(move || {
        docker
            .action(&container_id, action, host.as_deref())
            .map_err(|e| e.to_string())?;
        if action == docker::ContainerAction::Restart {
            reopen_logs_after_restart(&logs, &container_id, host.as_deref());
        }
        Ok(())
    })
    .await?
}

/// O restart derruba o `docker logs -f` do container (o stop fecha o stream):
/// sem reabrir, a aba de logs para de receber. Reabre no mesmo alvo.
fn reopen_logs_after_restart(
    logs: &docker::logs::LogsManager,
    container_id: &str,
    host: Option<&str>,
) {
    let _ = logs.restart(container_id, |since| {
        docker::spawn_logs_follow(container_id, since.as_deref(), host).map_err(|e| e.to_string())
    });
}

#[tauri::command]
async fn docker_fs_list(
    state: State<'_, AppState>,
    container_id: String,
    path: String,
    host: Option<String>,
) -> Result<Vec<docker::FsEntry>, String> {
    let docker = Arc::clone(&state.docker);
    docker_blocking(move || {
        docker
            .fs_list(&container_id, &path, host.as_deref())
            .map_err(|e| e.to_string())
    })
    .await?
}

#[tauri::command]
async fn docker_fs_read(
    state: State<'_, AppState>,
    container_id: String,
    path: String,
    host: Option<String>,
) -> Result<docker::FsFile, String> {
    let docker = Arc::clone(&state.docker);
    docker_blocking(move || {
        docker
            .fs_read(&container_id, &path, host.as_deref())
            .map_err(|e| e.to_string())
    })
    .await?
}

/// Texto para a área de transferência, com segredos mascarados (#10).
#[tauri::command]
fn export_redacted(lines: Vec<String>) -> String {
    docker::logs::export_text(&lines)
}

/// "Baixar": grava o texto mascarado em ~/Downloads e devolve o caminho.
#[tauri::command]
async fn export_download(name: String, lines: Vec<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || write_export(name, lines))
        .await
        .map_err(|e| e.to_string())?
}

fn write_export(name: String, lines: Vec<String>) -> Result<String, String> {
    let home = crate::ssh::home_dir().ok_or("pasta pessoal não encontrada")?;
    let dir = home.join("Downloads");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = docker::logs::download_target(&dir, &name);
    std::fs::write(&target, docker::logs::export_text(&lines)).map_err(|e| e.to_string())?;
    Ok(target.to_string_lossy().into_owned())
}

#[tauri::command]
async fn lsp_code_actions(
    app: AppHandle,
    id: SessionId,
    path: String,
    diagnostics: Vec<lsp::DiagnosticIn>,
) -> Vec<lsp::QuickFix> {
    let lsp = Arc::clone(&app.state::<AppState>().lsp);
    blocking_or_default(move || lsp.code_actions(id, &path, &diagnostics)).await
}

#[tauri::command]
async fn lsp_symbol_path(
    app: AppHandle,
    id: SessionId,
    path: String,
    line: u32,
    character: u32,
) -> Vec<String> {
    let lsp = Arc::clone(&app.state::<AppState>().lsp);
    blocking_or_default(move || lsp.symbol_path(id, &path, line, character)).await
}

/// O `config.toml` do usuário: o caminho, para a tela de Configurações dizer
/// onde tudo fica e abrir o arquivo no editor do TYBA.
#[tauri::command]
fn user_config_path(state: State<'_, AppState>) -> Option<String> {
    state
        .config
        .file_path()
        .map(|p| p.to_string_lossy().into_owned())
}

/// "▶ ouvir" nas Notificações: toca o som escolhido uma vez (só macOS, só os
/// sons de `MAC_SOUNDS`).
///
/// `async` pela guarda de `command_threading_tests`: o `spawn` do `afplay` é
/// subprocesso, e command síncrono roda na main thread.
#[tauri::command]
async fn preview_notify_sound(name: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || play_notify_sound(&name))
        .await
        .map_err(|e| e.to_string())?
}

fn play_notify_sound(name: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let path = agent::notify::preview_sound_path(name).ok_or("som desconhecido")?;
        let mut child = std::process::Command::new("/usr/bin/afplay")
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        // Colhe o processo quando o som acaba, para não sobrar zumbi.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    #[cfg(not(target_os = "macos"))]
    let _ = name;
    Ok(())
}

/// "Avisos do macOS" nas Configurações: se o sistema deixa o TYBA avisar.
/// `None` fora do macOS (a linha some).
#[tauri::command]
async fn notification_permission() -> Option<notifications::permission::NotifyPermission> {
    tauri::async_runtime::spawn_blocking(notifications::permission::current)
        .await
        .ok()
        .flatten()
}

/// Configurações › CLI: o `tyba` em `~/.local/bin`, o PATH do shell de login
/// e a skill. Ver [`cli_install`].
#[tauri::command]
/// `fresh`: depois de uma ação do dono (relê o shell de login já); sem ele,
/// a releitura por foco respeita o intervalo mínimo.
async fn cli_install_status(fresh: Option<bool>) -> Result<cli_install::CliInstallReport, String> {
    let fresh = fresh.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || cli_install::status(fresh))
        .await
        .map_err(|e| e.to_string())
}

/// Grava `~/.local/bin/tyba` (nunca por cima de um `tyba` de outro).
#[tauri::command]
async fn cli_install_command() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(cli_install::install_live)
        .await
        .map_err(|e| e.to_string())?
}

/// Apaga `~/.local/bin/tyba` só se foi o TYBA que pôs.
#[tauri::command]
async fn cli_uninstall_command() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(cli_install::uninstall_live)
        .await
        .map_err(|e| e.to_string())?
}

/// O mesmo que `tyba skill install`.
#[tauri::command]
async fn cli_install_skill() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(cli_install::install_skill_live)
        .await
        .map_err(|e| e.to_string())?
}

/// "Permissões do Mac": o estado de cada uma, o aviso de assinatura local e
/// os panes abertos antes do acesso total ao disco. Vazio fora do macOS.
#[tauri::command]
async fn permissions_status(app: AppHandle) -> Result<permissions::PermissionsReport, String> {
    off_main(app, |app, state| {
        permissions::status(
            &state.sessions.live_local_spawns(),
            permissions_data_dir(app).as_deref(),
        )
    })
    .await
}

/// Abre o painel dos Ajustes da permissão (URL fixa por id) e, nas que se
/// ligam arrastando o app para a lista, a janelinha encostada nele
/// ([`permissions::helper`]).
#[tauri::command]
async fn permissions_open(
    app: AppHandle,
    window: tauri::WebviewWindow,
    id: permissions::PermissionId,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || permissions::open(id))
        .await
        .map_err(|e| e.to_string())??;
    let reader = app.clone();
    permissions::helper::open(&app, id, window.label(), move |id| {
        let state = reader.state::<AppState>();
        let report = permissions::status_of(
            id,
            &state.sessions.live_local_spawns(),
            permissions_data_dir(&reader).as_deref(),
        );
        let read = report
            .items
            .first()
            .map_or(permissions::PermissionState::Unknown, |i| i.state);
        (read, report.stale_panes.len() as u32)
    });
    Ok(())
}

/// Onde fica o último estado do acesso total ao disco entre execuções.
fn permissions_data_dir(app: &AppHandle) -> Option<std::path::PathBuf> {
    std::env::var_os("TYBA_DATA_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| app.path().app_data_dir().ok())
}

/// A janelinha das permissões: o que ela mostra agora.
#[tauri::command]
fn permission_helper_view() -> Option<permissions::helper::HelperView> {
    permissions::helper::view()
}

/// Os comandos da janelinha das permissões só valem vindos dela.
fn only_permission_helper(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() == permissions::helper::LABEL {
        Ok(())
    } else {
        Err("só a janelinha das permissões".into())
    }
}

/// A janelinha das permissões: "Cancelar"/"Ficar"/"Pronto, liguei" fecham;
/// "Voltar agora" fecha e traz o TYBA.
#[tauri::command]
fn permission_helper_act(
    window: tauri::WebviewWindow,
    action: permissions::helper::HelperAction,
) -> Result<(), String> {
    only_permission_helper(&window)?;
    permissions::helper::act(window.app_handle(), action);
    Ok(())
}

/// A janelinha das permissões mediu a altura do cartão (a largura é única).
#[tauri::command]
fn permission_helper_fit(window: tauri::WebviewWindow, height: f64) -> Result<(), String> {
    only_permission_helper(&window)?;
    permissions::helper::fit(window.app_handle(), height);
    Ok(())
}

/// A janelinha das permissões: o ícone começou a ser arrastado. Síncrono de
/// propósito: roda na main thread, com o evento do mouse ainda corrente.
#[tauri::command]
fn permission_helper_drag(window: tauri::WebviewWindow) -> Result<(), String> {
    permissions::helper::drag(&window)
}

/// O pedido nativo do macOS (só microfone e notificações). Espera a resposta
/// do dono e devolve o estado depois dela.
#[tauri::command]
async fn permissions_request(
    id: permissions::PermissionId,
) -> Result<permissions::PermissionState, String> {
    tauri::async_runtime::spawn_blocking(move || permissions::request(id))
        .await
        .map_err(|e| e.to_string())?
}

/// "Reabrir os N panes" (Permissões do Mac): cada pane aberto antes do
/// acesso total ao disco é morto (o grupo inteiro, pelo `dispose` de sempre) e
/// vira um shell novo na mesma pasta e no mesmo lugar do layout. O pane com
/// agente na frente fica e é contado. Um de cada vez
/// ([`permissions::REOPENING`]): o segundo clique espera e recalcula.
#[tauri::command]
async fn permissions_reopen_stale(app: AppHandle) -> Result<permissions::ReopenReport, String> {
    off_main(app, |app, state| {
        let _one = permissions::REOPENING
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let stale = permissions::stale_now(&state.sessions.live_local_spawns());
        let panes = stale.into_iter().filter_map(|id| {
            let s = state.sessions.get(id)?;
            Some((id, s.has_foreground_agent()))
        });
        let (reopen, skipped_agents) = permissions::split_reopen(panes);
        let mut reopened = 0;
        for id in reopen {
            // De novo, logo antes: pode ter fechado, saído do layout ou
            // aberto um agente desde a lista.
            let agent = state.sessions.get(id).map(|s| s.has_foreground_agent());
            let in_layout = state.layout.pane_of_session(id).is_some();
            if !permissions::may_reopen(agent, in_layout) {
                continue;
            }
            // A pasta real do processo (kernel), nunca o OSC 7: um programa
            // no pane (ssh, `tail -f`) forja esse.
            let cwd = state.pty_pool.leader_pid(id).and_then(repo::process_cwd);
            if reopen_tab_shell_in(app, id, cwd) {
                reopened += 1;
            }
        }
        permissions::ReopenReport {
            reopened,
            skipped_agents,
        }
    })
    .await
}

/// Convite da primeira abertura no Mac (Permissões do Mac, quadro M3): o
/// relatório, se o convite deve aparecer agora, e `None` nas outras vezes.
/// A decisão grava a chave na mesma hora: aparece uma vez só.
#[tauri::command]
async fn permissions_invite(
    app: AppHandle,
) -> Result<Option<permissions::PermissionsReport>, String> {
    off_main(app, |app, state| {
        // A chave antes do sistema: já decidido, nem lê as permissões (até
        // ~2 s no centro de avisos) a cada abertura e janela nova.
        if !permissions::invite_pending(&state.store) {
            return None;
        }
        let dir = std::env::var_os("TYBA_DATA_DIR")
            .map(std::path::PathBuf::from)
            .or_else(|| app.path().app_data_dir().ok());
        let report = permissions::status(&state.sessions.live_local_spawns(), dir.as_deref());
        permissions::take_invite(&state.store, &report.items).then_some(report)
    })
    .await
}

/// Um `.tyba/config.toml` aprovado, para "Ver aprovados" (Segurança).
/// `current`: o arquivo de hoje é o mesmo que foi aprovado (mudou, vale de
/// novo só depois de outra aprovação).
#[derive(serde::Serialize)]
struct ApprovedRepoConfig {
    repo_root: String,
    decided_at: String,
    current: bool,
}

#[tauri::command]
async fn list_approved_configs(app: AppHandle) -> Result<Vec<ApprovedRepoConfig>, String> {
    off_main(app, move |_app, state| {
        let approved = state.store.approved_configs().map_err(|e| e.to_string())?;
        Ok(approved
            .into_iter()
            .map(|c| {
                let current = repo_config::load(std::path::Path::new(&c.repo_root))
                    .ok()
                    .flatten()
                    .is_some_and(|(_, hash)| hash == c.config_hash);
                ApprovedRepoConfig {
                    repo_root: c.repo_root,
                    decided_at: c.decided_at,
                    current,
                }
            })
            .collect())
    })
    .await?
}

/// "Testar aviso" das Configurações: um aviso do sistema na hora, para ver
/// se chega (ou se os Ajustes do Sistema o bloqueiam). O texto vem traduzido
/// do front e é cortado: é só um teste, não um canal.
#[tauri::command]
fn test_notification(app: AppHandle, title: String, body: String) -> Result<(), String> {
    use tauri_plugin_notification::NotificationExt;
    let cut = |s: &str| s.chars().take(120).collect::<String>();
    app.notification()
        .builder()
        .title(cut(&title))
        .body(cut(&body))
        .show()
        .map_err(|e| e.to_string())
}

/// Abre os Ajustes do Sistema em Notificações (endereço fixo, só macOS).
#[tauri::command]
async fn open_notification_settings() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(open_notification_settings_blocking)
        .await
        .map_err(|e| e.to_string())?
}

fn open_notification_settings_blocking() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let mut child = std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.Notifications-Settings.extension")
            .stdin(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    Ok(())
}

#[tauri::command]
fn open_view_tab(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    view: String,
) -> Result<(), String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    if view != layout::VIEW_SETTINGS
        && view != layout::VIEW_WORKSPACE
        && view != layout::VIEW_CONNECTIONS
        && view != layout::VIEW_STATS
        && view != layout::VIEW_AGENT_BOARD
    {
        return Err(format!("view desconhecida: {view}"));
    }
    state
        .layout
        .open_view_tab(&view)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// `docker compose up -d|restart|down` de um projeto local, sem terminal: a
/// tela de Docker espera o fim e mostra o erro, se houver. `down` só chega
/// aqui depois da confirmação da tela.
#[tauri::command]
async fn docker_compose_op(
    app: AppHandle,
    state: State<'_, AppState>,
    project: String,
    op: docker::ComposeOp,
) -> Result<(), String> {
    let docker = Arc::clone(&state.docker);
    docker_blocking(move || {
        // Saída em lotes (o core junta ~16 ms), nunca um evento por pedaço.
        docker
            .compose_op(&project, op, |batch| {
                let _ = app.emit("docker-compose-output", batch);
            })
            .map_err(|e| e.to_string())
    })
    .await?
}

/// Compose em andamento, última falha e saída por projeto: a tela pede junto
/// do refresh e junta os lotes de `docker-compose-output` por posição.
#[tauri::command]
fn docker_compose_runs(
    state: State<'_, AppState>,
) -> std::collections::HashMap<String, docker::ComposeRun> {
    state.docker.compose_runs()
}

#[tauri::command]
fn docker_open_project(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    project: String,
) -> Result<(), String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    let info = state
        .docker
        .project_info(&project)
        .map_err(|e| e.to_string())?;
    docker::validate_working_dir(&info.working_dir).map_err(|e| e.to_string())?;

    let existing = state
        .layout
        .state()
        .workspaces
        .iter()
        .find(|w| w.repo_root.as_deref() == Some(info.working_dir.as_str()))
        .map(|w| w.id);
    if let Some(id) = existing {
        state
            .layout
            .activate_workspace(id)
            .map_err(|e| e.to_string())?;
        emit_layout(&app, &state);
        return Ok(());
    }

    let handle = app.clone();
    let session = state
        .sessions
        .create_shell_session(
            app.clone(),
            &state.pty_pool,
            CreateSessionOpts {
                kind: SessionKind::Shell,
                title: None,
                cwd: Some(std::path::PathBuf::from(&info.working_dir)),
                cols: 100,
                rows: 30,
                worktree_task: None,
                attach_existing: false,
                shell: None,
                inherit_cwd_from: None,
                initial_prompt: None,
                agent_model: None,
                agent_command: None,
                prepared_worktree: None,
                account_profile: None,
                profile_mode: None,
            },
            move |id| session_exited(&handle, id),
        )
        .map_err(|e| e.to_string())?;
    state
        .layout
        .create_workspace(&project, Some(info.working_dir), session.id)
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

/// Abre o(s) arquivo(s) compose do projeto na tela de Arquivos da sessão,
/// **só leitura** (view `compose-file:`): vale para projeto de qualquer pasta,
/// porque nada é gravado fora do worktree. Só sessão local (o caminho é desta
/// máquina); o primeiro arquivo fica em foco.
#[tauri::command]
fn docker_open_compose_file(
    app: AppHandle,
    state: State<'_, AppState>,
    session: SessionId,
    project: String,
) -> Result<(), String> {
    if state.sessions.get(session).is_none() {
        return Err(format!("sessão não encontrada: {session}"));
    }
    if remote_target(&state, session).is_some() {
        return Err("compose só na máquina local".into());
    }
    if !docker::is_valid_project_name(&project) {
        return Err("projeto inválido".into());
    }
    let info = state
        .docker
        .project_info(&project)
        .map_err(|e| e.to_string())?;
    if info.config_files.is_empty() {
        return Err("projeto sem arquivo compose".into());
    }
    let views: Vec<String> = info
        .config_files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            docker::validate_compose_file(file).map_err(|e| e.to_string())?;
            let name = std::path::Path::new(file)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "compose.yml".into());
            Ok(layout::compose_file_view(session, &project, index, &name))
        })
        .collect::<Result<_, String>>()?;
    let previous = session_side_view(&state, session);
    for view in views
        .iter()
        .chain(views.first().filter(|_| views.len() > 1))
    {
        state
            .layout
            .open_file_screen(session, view, false)
            .map_err(|e| e.to_string())?;
    }
    close_orphaned_files_panel(&state, previous, Some(&layout::files_view(session)));
    emit_layout(&app, &state);
    Ok(())
}

/// O texto de um arquivo compose (só leitura) para a aba `compose-file:`.
#[tauri::command]
async fn docker_compose_file(
    state: State<'_, AppState>,
    project: String,
    index: usize,
) -> Result<docker::ComposeFile, String> {
    let docker = Arc::clone(&state.docker);
    docker_blocking(move || {
        docker
            .compose_file(&project, index)
            .map_err(|e| e.to_string())
    })
    .await?
}

#[tauri::command]
async fn docker_remove_container(
    state: State<'_, AppState>,
    container_id: String,
    host: Option<String>,
) -> Result<(), String> {
    let docker = Arc::clone(&state.docker);
    let logs = Arc::clone(&state.docker_logs);
    docker_blocking(move || {
        logs.stop(&container_id);
        docker
            .remove(&container_id, host.as_deref())
            .map_err(|e| e.to_string())
    })
    .await?
}

#[tauri::command]
async fn docker_container_op(
    state: State<'_, AppState>,
    container_id: String,
    op: docker::ContainerOp,
    host: Option<String>,
) -> Result<(), String> {
    let docker = Arc::clone(&state.docker);
    let logs = Arc::clone(&state.docker_logs);
    docker_blocking(move || {
        docker
            .container_op(&container_id, op, host.as_deref())
            .map_err(|e| e.to_string())?;
        if op == docker::ContainerOp::Restart {
            reopen_logs_after_restart(&logs, &container_id, host.as_deref());
        }
        Ok(())
    })
    .await?
}

/// CPU/RAM e motivo de saída para o painel Docker (só ele chama, só aberto).
#[tauri::command]
async fn docker_panel_usage(
    state: State<'_, AppState>,
    exited: Vec<String>,
    host: Option<String>,
) -> Result<docker::PanelUsage, String> {
    let docker = Arc::clone(&state.docker);
    docker_blocking(move || {
        docker
            .panel_usage(&exited, host.as_deref())
            .map_err(|e| e.to_string())
    })
    .await?
}

#[tauri::command]
async fn docker_open_desktop() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(open_docker_desktop)
        .await
        .map_err(|e| e.to_string())?
}

fn open_docker_desktop() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let attempts: [&[&str]; 2] = [&["-a", "Docker"], &["-b", "com.docker.docker"]];
        let mut last_error = String::new();
        for args in attempts {
            match std::process::Command::new("/usr/bin/open")
                .args(args)
                .output()
            {
                Ok(out) if out.status.success() => return Ok(()),
                Ok(out) => {
                    last_error = String::from_utf8_lossy(&out.stderr).trim().to_string();
                }
                Err(e) => last_error = e.to_string(),
            }
        }
        if last_error.is_empty() {
            last_error = "não foi possível abrir o Docker Desktop".into();
        }
        Err(last_error)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("disponível apenas no macOS".into())
    }
}

#[tauri::command]
fn request_approval(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: SessionId,
    command: String,
    cwd: Option<String>,
    context: Option<String>,
) -> Result<ApprovalRequest, String> {
    state
        .approvals
        .request(&app, session_id, command, cwd, context)
}

#[tauri::command]
fn list_approvals(state: State<'_, AppState>) -> Vec<ApprovalRequest> {
    state.approvals.list_pending()
}

#[tauri::command]
fn resolve_approval(
    app: AppHandle,
    state: State<'_, AppState>,
    id: u64,
    decision: Decision,
    feedback: Option<String>,
) -> Result<(), String> {
    let request = state.approvals.resolve(&app, id, decision, feedback)?;
    agent::session::record_history(
        &state.store,
        request.session_id,
        request.command,
        request.cwd,
        request.risk,
        agent::session::decision_label(decision),
        request.requested_at_ms,
    );
    Ok(())
}

#[tauri::command]
fn list_subagents(
    state: State<'_, AppState>,
    session_id: SessionId,
) -> agent::subagents::SubagentSnapshot {
    state.subagents.snapshot(session_id)
}

#[tauri::command]
fn focus_subagent(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: SessionId,
    agent_id: String,
) -> agent::subagents::SubagentSnapshot {
    state.subagents.focus(&app, session_id, agent_id);
    state.subagents.snapshot(session_id)
}

/// M6-B: estado da integração com o Claude Code (o plugin do TYBA).
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
async fn claude_plugin_status() -> Result<agent::claude_plugin::PluginStatus, String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .ok_or("HOME indisponível")?;
    // `resolved_binary` pode resolver o PATH de login (`$SHELL -lic`): fora
    // do worker do runtime.
    tauri::async_runtime::spawn_blocking(move || agent::claude_plugin::status(&home, None))
        .await
        .map_err(|e| e.to_string())
}

/// Onde o TYBA grava o marketplace local do plugin.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn claude_plugin_marketplace_dir(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    Ok(std::env::var_os("TYBA_DATA_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| app.path().app_data_dir().ok())
        .ok_or("pasta de dados do TYBA indisponível")?
        .join("claude-plugin"))
}

/// Perfil recém-criado: instala o plugin do TYBA no Claude dele, fora da
/// thread do comando ([`account_profile::install_claude_plugin`]). Falhou,
/// fica no log e o chip do pane segue oferecendo.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn seed_profile_claude_plugin(
    app: &AppHandle,
    profile: account_profile::AccountProfile,
    home: std::path::PathBuf,
) {
    let app = app.clone();
    std::thread::spawn(move || {
        let still_exists = || {
            app.state::<AppState>()
                .store
                .load_account_profiles()
                .is_ok_and(|all| all.iter().any(|p| p.id == profile.id))
        };
        let install = |marketplace: std::path::PathBuf, claude_dir: &std::path::Path| {
            let claude = agent::resolved_binary(&session::AgentRunnerKind::ClaudeCode)
                .ok_or("claude não encontrado no PATH")?;
            // O env do perfil, não o do TYBA: os tokens do dono não chegam
            // a um `claude` rodado em nome de outra conta.
            let env = account_profile::command_env(&profile);
            agent::claude_plugin::install_with(&claude, &marketplace, &|argv| {
                account_profile::run_claude(argv, &env, claude_dir, account_profile::PLUGIN_TIMEOUT)
            })
        };
        let installed = claude_plugin_marketplace_dir(&app).and_then(|marketplace| {
            account_profile::install_claude_plugin(
                &profile,
                &home,
                &|k| std::env::var(k).ok(),
                still_exists,
                |claude_dir| install(marketplace, claude_dir),
            )
        });
        match installed {
            Ok(()) => reemit_agent_payloads(&app),
            Err(e) => eprintln!(
                "[tyba] perfil {}: plugin do TYBA não instalado ({e})",
                profile.id
            ),
        }
    });
}

/// M6-B: instala o plugin do TYBA no Claude Code do usuário. Só por clique
/// explícito em Configurações → Integrações: mexe na config global do Claude.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
async fn install_claude_plugin(
    app: AppHandle,
    session_id: Option<SessionId>,
) -> Result<agent::claude_plugin::PluginStatus, String> {
    // Pelo chip: o config do Claude é o do claude daquele pane.
    let config_dir = session_id
        .and_then(|id| app.state::<AppState>().agent_prober.detected(id))
        .and_then(|d| pane_claude_config_dir(d.pid));
    let dir = claude_plugin_marketplace_dir(&app)?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .ok_or("HOME indisponível")?;
    let status = tauri::async_runtime::spawn_blocking(move || {
        agent::claude_plugin::install(&dir, config_dir.as_deref())?;
        Ok(agent::claude_plugin::status(&home, config_dir.as_deref()))
    })
    .await
    .map_err(|e| e.to_string())?;
    reemit_agent_payloads(&app);
    status
}

/// M6-B: remove o plugin e o marketplace local do Claude Code.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tauri::command]
async fn uninstall_claude_plugin(
    app: AppHandle,
) -> Result<agent::claude_plugin::PluginStatus, String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .ok_or("HOME indisponível")?;
    let status = tauri::async_runtime::spawn_blocking(move || {
        agent::claude_plugin::uninstall()?;
        Ok(agent::claude_plugin::status(&home, None))
    })
    .await
    .map_err(|e| e.to_string())?;
    reemit_agent_payloads(&app);
    status
}

/// Se a sessão morta ainda dá para retomar pela conversa nativa do agente.
///
/// O front pergunta antes de desenhar o convite: a decisão é do core, porque só
/// ele sabe se o id foi capturado, se o binário do runner continua no PATH e se
/// a pasta ainda existe. Falso é silêncio — nada de convite que abre em erro.
#[tauri::command]
async fn can_resume_agent_session(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<bool, String> {
    let _ = wait_for_boot(Arc::clone(&state.boot)).await;
    Ok(!state.sessions.is_elsewhere(id)
        && state
            .sessions
            .get(id)
            .map(|s| agent::session::can_resume(&s))
            .unwrap_or(false))
}

/// Retoma a conversa nativa do agente na sessão morta `id`, com o comando de
/// resume da CLI dele.
///
/// Só por clique do usuário: o boot devolve a sessão de agente parada de
/// propósito (ver `resume_startup`), porque religá-la sozinha levantaria um
/// processo com contexto que pode voltar a agir sem ninguém ter pedido.
#[tauri::command]
async fn resume_agent_session(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    cols: u16,
    rows: u16,
) -> Result<Session, String> {
    let _ = wait_for_boot(Arc::clone(&state.boot)).await;
    // Mensagens deste caminho são texto direto, como as do resto do
    // `agent::session`: o `translateError` do front repassa string crua.
    let dead = state.sessions.get(id).ok_or("a sessão não existe mais")?;
    // Dois agentes na mesma conversa: o dela segue no outro TYBA.
    if state.sessions.is_elsewhere(id) {
        return Err(ELSEWHERE_REFUSAL.into());
    }
    let ctx = agent::session::AgentSessionCtx {
        app: app.clone(),
        sessions: Arc::clone(&state.sessions),
        pty_pool: Arc::clone(&state.pty_pool),
        approvals: Arc::clone(&state.approvals),
        store: Arc::clone(&state.store),
        servers: Arc::clone(&state.hook_servers),
        subagents: Arc::clone(&state.subagents),
    };
    let handle = app.clone();
    agent::session::resume_agent_session(&ctx, &dead, cols, rows, move |id| {
        session_exited(&handle, id)
    })
}

/// Retoma, no shell restaurado, a conversa do Claude que rodava nele antes do
/// restart (item 3 do claude-monitor). Só por clique no convite do pane.
///
/// O core digita `claude --resume <id>` no próprio shell: o comando passa pelo
/// shim e pelo `_jail` como qualquer `claude` digitado, então gate, jaula e a
/// validação do id do lado do canal (M4/M6-A) valem iguais — este caminho não
/// sobe processo nenhum por conta própria. O id sai de
/// [`session::SessionManager::shell_resume_target`], já validado por
/// `conversation::is_plausible`: só `[A-Za-z0-9_-]`, nada que o shell
/// interprete.
///
/// Nunca digita por cima de um programa rodando nem de um agente vivo, e o
/// `^U` da frente limpa o que o dono tiver deixado pela metade na linha.
#[tauri::command]
async fn resume_shell_conversation(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<(), String> {
    let _ = wait_for_boot(Arc::clone(&state.boot)).await;
    // A sessão no daemon de um host (R2): nada dela é desta máquina (nem o
    // prompt pelo grupo, nem a pasta do `claude`), então não se digita nada.
    if matches!(
        state.sessions.get(id).map(|s| s.kind),
        Some(SessionKind::Remote { .. })
    ) {
        return Err(crate::error::AppError::new("session.resume_remote").json());
    }
    let (conversation, recorded) = state.sessions.shell_resume_target(id)?;
    if state.agent_prober.detected(id).is_some() {
        return Err(crate::error::AppError::new("session.resume_agent_running").json());
    }
    // A integração do shell (OSC 133) tem de dizer "prompt pintado, nada
    // rodando". Sem ela — `exec ssh`, um `read` do rc, shell sem integração —
    // não se digita nada: o convite fica e o dono tenta de novo no prompt.
    if state.pty_pool.hook_expected(id) != Some(true) {
        return Err(crate::error::AppError::new("session.resume_no_integration").json());
    }
    if state.pty_pool.shell_at_prompt(id) != Some(true) {
        return Err(crate::error::AppError::new("session.resume_not_at_prompt").json());
    }
    // A pasta gravada com a conversa, validada; senão a pasta de AGORA (não a
    // do boot): depois de um `cd` o `--resume` procuraria em outro slug.
    let here = state.pty_pool.leader_pid(id).and_then(repo::process_cwd);
    let home = crate::ssh::home_dir().ok_or("HOME indisponível")?;
    let profile = state.sessions.get(id).and_then(|s| s.profile);
    let dir = agent::claude_resume_dir(
        &home,
        &account_profile::claude_dir(profile.as_ref(), &home).join("projects"),
        recorded.as_deref(),
        here.as_deref(),
        &conversation,
    )
    .ok_or_else(|| crate::error::AppError::new("session.resume_gone").json())?;
    let line = shell_resume_line(&conversation, &dir)
        .ok_or_else(|| crate::error::AppError::new("session.resume_untypeable").json())?;
    {
        let _submitting = state.rich_input_submit.lock();
        state.pty_pool.write(id, &line).map_err(|e| e.to_string())?;
    }
    // Outro shell restaurado com a mesma conversa perde o convite: aceitar os
    // dois subiria dois `claude` escrevendo no mesmo transcript.
    state
        .sessions
        .clear_shell_resume_offers_for(&app, &conversation);
    Ok(())
}

/// A linha que o [`resume_shell_conversation`] digita. Limpa a linha inteira
/// antes: o [`KILL_LINE`] do rc do TYBA (em todo keymap, inclusive o modo de
/// comando do vi) e, de reserva, `^E^U` (fim da linha e apaga tudo para trás).
/// Só `^U` não basta no bash: ele apaga do cursor para trás, e o que sobrasse
/// depois do cursor iria junto no Enter.
///
/// Com [`agent::ResumeDir::Cd`], entra antes na pasta da conversa, entre aspas
/// simples e com `builtin` (um `cd` redefinido pelo dono, como o do zoxide,
/// não decide para onde vai). `None` se o caminho não dá para digitar.
fn shell_resume_line(conversation: &str, dir: &agent::ResumeDir) -> Option<Vec<u8>> {
    let command = match dir {
        agent::ResumeDir::Here => format!("claude --resume {conversation}"),
        agent::ResumeDir::Cd(path) => format!(
            "builtin cd -- {} && claude --resume {conversation}",
            agent::shell_single_quote(path)?
        ),
    };
    let mut bytes = KILL_LINE.to_vec();
    bytes.extend_from_slice(b"\x05\x15");
    bytes.extend_from_slice(command.as_bytes());
    bytes.push(b'\r');
    Some(bytes)
}

/// O dono dispensou o convite de retomar a conversa no shell restaurado.
#[tauri::command]
fn dismiss_shell_resume_offer(app: AppHandle, state: State<'_, AppState>, id: SessionId) {
    state.sessions.clear_shell_resume_offer(&app, id);
}

/// Abre ou fecha a fila de agentes no workspace ativo.
#[tauri::command]
fn toggle_agent_queue(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
) -> Result<(), String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    state
        .layout
        .toggle_agent_queue()
        .map_err(|e| e.to_string())?;
    emit_layout(&app, &state);
    Ok(())
}

#[tauri::command]
fn open_agents_panel(
    app: AppHandle,
    window: tauri::Window,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<(), String> {
    // A mudança de sessão ativa vale para esta janela (S3, gate da S3a).
    let _in_window = layout::in_window(window.label());
    let previous = session_side_view(&state, id);
    state
        .layout
        .open_workspace_side_view(id, &layout::agents_view(id))
        .map_err(|e| e.to_string())?;
    close_orphaned_files_panel(&state, previous, None);
    emit_layout(&app, &state);
    Ok(())
}

/// Estado das gavetas Fila/Agentes (quadros 4A′–4E), para a carga inicial.
#[tauri::command]
fn agents_drawer_list(state: State<'_, AppState>) -> Vec<agent::subagents::DrawerState> {
    state.subagents.drawer_states()
}

fn emit_drawer(app: &AppHandle, drawer: agent::subagents::DrawerState) {
    let _ = app.emit(agent::subagents::EVENT_DRAWER_CHANGED, drawer);
}

/// O dono clicou na pílula: a gaveta abre e fica até ele recolher. `tab` é a
/// aba em que o clique abre, quando não é a da regra.
#[tauri::command]
fn agents_drawer_open(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: SessionId,
    tab: Option<agent::subagents::DrawerTab>,
) {
    emit_drawer(&app, state.subagents.open_drawer(session_id, tab));
}

/// O dono recolheu a gaveta (⌄ ou Esc).
#[tauri::command]
fn agents_drawer_collapse(app: AppHandle, state: State<'_, AppState>, session_id: SessionId) {
    emit_drawer(&app, state.subagents.collapse_drawer(session_id));
}

/// O dono escolheu a aba; vale até a gaveta recolher.
#[tauri::command]
fn agents_drawer_tab(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: SessionId,
    tab: agent::subagents::DrawerTab,
) {
    emit_drawer(&app, state.subagents.set_drawer_tab(session_id, tab));
}

/// Mouse em cima ou foco dentro da gaveta: segura o recolhimento automático
/// até o dono sair.
#[tauri::command]
fn agents_drawer_presence(state: State<'_, AppState>, session_id: SessionId, present: bool) {
    state.subagents.set_drawer_presence(session_id, present);
}

/// Mouse em cima ou foco dentro do detalhe do subagente: segura o
/// fechamento do fim da rodada até o dono sair.
#[tauri::command]
fn agents_detail_presence(state: State<'_, AppState>, session_id: SessionId, present: bool) {
    state.subagents.set_detail_presence(session_id, present);
}

/// Onde e com quê o subagente roda (linha de contexto do detalhe). A tela
/// pede de novo a cada poucos segundos enquanto ele roda; o git tem prazo.
#[tauri::command]
async fn subagent_context(
    app: AppHandle,
    session_id: SessionId,
    agent_id: String,
) -> Result<status::subagent_context::SubagentContext, String> {
    off_main(app, move |_app, state| {
        let path = state
            .subagents
            .resolve_transcript_path(session_id, &agent_id)
            .ok_or("subagente sem transcript disponível")?;
        let found = status::subagent_context::transcript_context(&path);
        let dir = status::subagent_context::working_dir(&found.work_paths, found.cwd.as_deref());
        let mut ctx = match dir {
            Some(dir) => {
                let parent = session_repo_context(&state, session_id).ok();
                status::subagent_context::git_context(
                    &dir,
                    parent.as_ref().map(|p| p.path.as_path()),
                )
            }
            None => Default::default(),
        };
        ctx.model = found.model;
        Ok(ctx)
    })
    .await?
}

#[derive(serde::Serialize)]
struct SubagentTranscript {
    entries: Vec<status::subagent_transcript::TranscriptEntry>,
    cursor: u64,
    complete: bool,
}

#[tauri::command]
async fn subagent_transcript(
    app: AppHandle,
    session_id: SessionId,
    agent_id: String,
    cursor: Option<u64>,
) -> Result<SubagentTranscript, String> {
    off_main(app, move |_app, state| {
        let path = state
            .subagents
            .resolve_transcript_path(session_id, &agent_id)
            .ok_or("subagente sem transcript disponível")?;
        let (entries, cursor, complete) = status::subagent_transcript::read_entries(
            &path,
            cursor,
            status::subagent_transcript::TAIL_ENTRIES,
        );
        Ok(SubagentTranscript {
            entries,
            cursor,
            complete,
        })
    })
    .await?
}

#[derive(serde::Serialize)]
struct AgentConfigInfo {
    hash: String,
    default_agent: Option<String>,
    env_allow: Vec<String>,
    /// Os snippets do repo (`nome — comando`): entram na paleta do dono só
    /// depois do consentimento, e o diálogo mostra o que eles rodam.
    snippets: Vec<String>,
    consent: Option<bool>,
}

/// Fora do threadpool de blocking isto é uma bomba armada: por baixo,
/// `agent_path()` resolve o PATH de login spawnando `$SHELL -lic` — shell
/// **interativo**, roda o `.zshrc` inteiro — com busy-wait de até 3 s, e é
/// `OnceLock`, então a primeira chamada segura quem passar por ela. Nesta
/// máquina, `zsh -lic` custa ~660 ms. Na main thread isso era beachball; num
/// worker do runtime seria um worker sequestrado.
#[tauri::command]
async fn agent_binary_available(runner: crate::session::AgentRunnerKind) -> bool {
    tauri::async_runtime::spawn_blocking(move || agent::binary_available(&runner))
        .await
        .unwrap_or(false)
}

/// Handoff entre agentes: os agentes para onde a sessão pode passar o
/// trabalho. `spawn_blocking` pelo mesmo motivo de [`agent_binary_available`].
#[tauri::command]
async fn handoff_targets(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<Vec<agent::handoff::HandoffTarget>, String> {
    let session = state.sessions.get(id).ok_or("sessão não encontrada")?;
    let origin = agent::handoff::origin_agent(&session).ok_or("a sessão não é de agente")?;
    tauri::async_runtime::spawn_blocking(move || {
        agent::handoff::targets(&origin, agent::binary_available)
    })
    .await
    .map_err(|e| e.to_string())
}

async fn prepare_handoff(
    state: &State<'_, AppState>,
    id: SessionId,
    target: String,
    note: String,
) -> Result<agent::handoff::Prepared, String> {
    let session = state.sessions.get(id).ok_or("sessão não encontrada")?;
    tauri::async_runtime::spawn_blocking(move || {
        agent::handoff::prepare(&session, &target, &note, agent::binary_available, |p| {
            repo::toplevel(p).is_some()
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// O texto exato que o handoff vai mandar, já redigido no core.
#[tauri::command]
async fn session_handoff_preview(
    state: State<'_, AppState>,
    id: SessionId,
    target: String,
    note: String,
) -> Result<agent::handoff::HandoffPreview, String> {
    Ok(prepare_handoff(&state, id, target, note).await?.preview)
}

/// Abre o agente de destino na MESMA pasta da origem (nunca worktree novo),
/// pelo caminho da launch config: `create_session` em attach e o texto como
/// prompt inicial, escrito no pane esperando o Enter. O texto é remontado e
/// redigido aqui de novo: do webview vêm só o agente e a nota. A origem não
/// é tocada e nenhuma aprovação passa para a sessão nova.
#[tauri::command]
async fn session_handoff_open(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    target: String,
    note: String,
) -> Result<Session, String> {
    let agent::handoff::Prepared {
        runner,
        folder,
        preview,
    } = prepare_handoff(&state, id, target, note).await?;
    let session = create_session(
        app.clone(),
        state.clone(),
        CreateSessionOpts {
            kind: SessionKind::Agent { runner },
            title: Some(preview.target_label),
            cwd: Some(folder),
            cols: 100,
            rows: 30,
            worktree_task: None,
            attach_existing: true,
            shell: None,
            inherit_cwd_from: None,
            initial_prompt: None,
            agent_model: None,
            agent_command: None,
            prepared_worktree: None,
            account_profile: None,
            profile_mode: None,
        },
    )
    .await?;
    let _ = app.emit(
        launch_config::EVENT_PREFILL,
        PrefillPayload {
            session_id: session.id,
            prompt: preview.text,
            submit: false,
        },
    );
    Ok(session)
}

/// Agente (claude/codex) detectado rodando na sessão de shell `session_id`, se
/// houver. Estado alimentado pelo poll de [`poll_agent_probers`]. Mesma forma
/// de payload que `agent-detected://changed` (Track C, tech-spec §7) — o
/// front consome os dois pelo mesmo tipo: esta é a leitura sob demanda (nova
/// sessão de shell ainda não sondada), o evento é a atualização contínua.
#[tauri::command]
async fn detected_agent(
    state: State<'_, AppState>,
    session_id: SessionId,
) -> Result<Option<agent::process_probe::AgentDetectedPayload>, String> {
    Ok(state
        .agent_prober
        .detected(session_id)
        .map(|detected| agent_payload(session_id, Some(detected))))
}

#[tauri::command]
async fn agent_repo_config(
    app: AppHandle,
    repo_root: String,
) -> Result<Option<AgentConfigInfo>, String> {
    off_main(app, move |_app, state| {
        let param = repo::canonicalize_or(std::path::Path::new(&repo_root));
        let root = repo::toplevel(&param)
            .map(|t| repo::canonicalize_or(&t))
            .ok_or("fora de repositório git")?;
        let Some((config, hash)) = repo_config::load(&root).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let consent = state
            .store
            .config_consent(&root.to_string_lossy(), &hash)
            .ok()
            .flatten();
        Ok(Some(AgentConfigInfo {
            hash,
            default_agent: config.default_agent,
            env_allow: config.env_allow,
            snippets: config
                .snippets
                .iter()
                .map(|s| format!("{} — {}", s.name, s.command))
                .collect(),
            consent,
        }))
    })
    .await?
}

#[tauri::command]
async fn set_agent_config_consent(
    app: AppHandle,
    repo_root: String,
    hash: String,
    allowed: bool,
) -> Result<(), String> {
    off_main(app, move |_app, state| {
        let param = repo::canonicalize_or(std::path::Path::new(&repo_root));
        let root = repo::toplevel(&param)
            .map(|t| repo::canonicalize_or(&t))
            .ok_or("fora de repositório git")?;
        state
            .store
            .set_config_consent(&root.to_string_lossy(), &hash, allowed)
            .map_err(|e| e.to_string())
    })
    .await?
}

#[tauri::command]
fn set_app_menu(app: AppHandle, spec: menu::MenuSpec) -> Result<(), String> {
    menu::install(&app, &spec)
}

/// Limpa a linha do shell antes de escrever nela (`bindkey '\e=' kill-buffer`).
/// Em modo prompt o usuário não digita ali, mas um widget do próprio zsh ou um
/// toggle no meio do caminho pode ter deixado texto — que se somaria ao nosso.
const KILL_LINE: &[u8] = b"\x1b=";

/// Alterna o modo prompt dentro da sessão viva (`bindkey '\e~'`). É a válvula
/// de escape: toda heurística falha, e o caminho de volta não pode ser fechar o
/// app.
const TOGGLE_PROMPT_MODE: &[u8] = b"\x1b~";

/// Teto da espera pelo editor de linha do shell. O rc do dono leva 1,4 s; um
/// `.zshrc` pesado em máquina fria leva mais.
///
/// O teto existe para o shell que **nunca** chega lá — sem integração, ou morto
/// carregando. Estourado, a linha é escrita assim mesmo: sem o `633;P` não há
/// como saber, e escrever é o que o comando fazia antes do portão. Recusar
/// tornaria pior um caso que hoje funciona.
const LINE_EDITOR_WAIT: Duration = Duration::from_secs(5);

/// Segura a submissão até o shell alcançar o editor de linha, e devolve se
/// alcançou.
///
/// `spawn_blocking` e portão por valor pelas mesmas duas razões do
/// [`wait_for_boot`]: a espera é condvar bloqueante, e empréstimo não atravessa
/// `.await`.
async fn wait_for_line_editor(gate: Arc<pty::LineEditorGate>) -> bool {
    tauri::async_runtime::spawn_blocking(move || gate.wait_open(LINE_EDITOR_WAIT))
        .await
        .unwrap_or(false)
}

/// `async` de propósito: a espera é o que mantém a injeção fora do eco do
/// terminal.
///
/// Antes daqui a linha era escrita no PTY sem nada garantir que houvesse quem a
/// lesse. Isso não a perdia — o driver enfileira e o zsh executa quando assume
/// —, mas durante o carregamento do rc o tty está canônico e ECOA os bytes
/// crus: a injeção aparecia como `^[=<comando>` no topo da sessão, fora de
/// qualquer bloco, e o comando só rodava 1,4 s depois. Ver
/// [`pty::LineEditorGate`] para a medição e para o que já foi medido e é falso.
#[tauri::command]
async fn submit_shell_line(
    state: State<'_, AppState>,
    id: SessionId,
    text: String,
) -> Result<ShellSubmit, String> {
    // A espera vem ANTES do lock de submissão: um shell que demora seguraria a
    // fila de todas as outras sessões por [`LINE_EDITOR_WAIT`].
    //
    // O valor devolvido é ignorado de propósito — ver [`LINE_EDITOR_WAIT`]:
    // estourar o teto significa "não dá para saber", e a resposta a isso é
    // escrever, que é o que este comando fazia antes de existir portão.
    let gate = state
        .pty_pool
        .line_editor_gate(id)
        .ok_or_else(|| format!("sessão não encontrada: {id}"))?;
    let _ = wait_for_line_editor(gate).await;

    // Lido DEPOIS da espera: quem liga o bracketed paste é o editor de linha
    // do shell, e lido antes, numa sessão nova, ainda daria `false` — o
    // multiline seria recusado por um estado que já não valia.
    let bracketed = state
        .pty_pool
        .bracketed_paste(id)
        .ok_or_else(|| format!("sessão não encontrada: {id}"))?;
    let continuing = state.pty_pool.continuation(id).unwrap_or(false);
    let (normalized, _) = rich_input::normalize(&text);
    // Snippet chamado pelo nome vira o comando dele (S5). Só no começo de um
    // comando: na continuação o texto é o resto de outro.
    let normalized = if continuing {
        normalized
    } else {
        match expand_snippet_alias(&state, id, &normalized)? {
            Some(SnippetAlias::Run(command)) => command,
            // Segredo: nada vai ao PTY agora. O diálogo pede, mascarado, e
            // quem escreve depois é o `run_snippet`.
            Some(SnippetAlias::Ask(ask)) => return Ok(ShellSubmit::Ask(ask)),
            None => normalized,
        }
    };
    if shell_line_waits(&normalized, bracketed, continuing) {
        return Ok(ShellSubmit::Incomplete);
    }
    let bytes = shell_line_bytes(&normalized, bracketed)?;

    let _submitting = state.rich_input_submit.lock();
    state
        .pty_pool
        .write(id, &bytes)
        .map_err(|e| e.to_string())?;
    Ok(ShellSubmit::Sent)
}

/// O que o nome de um snippet na linha virou.
enum SnippetAlias {
    Run(String),
    Ask(SnippetAsk),
}

/// O pedido de segredo do quadro D2: o snippet e os campos, os comuns já com
/// o que veio pela linha. O segredo nunca vem preenchido.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SnippetAsk {
    snippet_id: String,
    name: String,
    description: Option<String>,
    command: String,
    fields: Vec<snippet::AskField>,
    /// De onde o snippet veio: o de repositório foi escrito por outra pessoa,
    /// e o diálogo diz isso antes de o segredo ser colado.
    source: snippet::Source,
    /// A pasta do repositório, quando o snippet veio de lá.
    repo: Option<String>,
}

/// O nome da pasta do repositório de `cwd` (`.tyba/config.toml` mora nela).
fn repo_name_of(cwd: Option<&std::path::Path>) -> Option<String> {
    let top = repo::toplevel(&repo::canonicalize_or(cwd?))?;
    Some(top.file_name()?.to_string_lossy().into_owned())
}

/// A linha, se ela chama um snippet pelo nome, já trocada pelo comando dele.
/// Ver [`snippet::expand_alias`].
fn expand_snippet_alias(
    state: &AppState,
    id: SessionId,
    line: &str,
) -> Result<Option<SnippetAlias>, String> {
    let cwd = session_cwd_of(state, id).ok();
    let snippets = snippets_for(state, cwd.as_deref()).unwrap_or_default();
    if snippets.is_empty() {
        return Ok(None);
    }
    let sid = id.to_string();
    let shadows = |name: &str| {
        completion::binary::path_names(&sid)
            .iter()
            .any(|n| n == name)
            || completion::binary::reported(&sid)
                .iter()
                .any(|c| c.name == name)
    };
    match snippet::expand_alias(line, &snippets, &shadows) {
        Ok(Some((hit, snippet::Expansion::Command(command)))) => {
            let _ = state.store.touch_snippet(&hit.id);
            Ok(Some(SnippetAlias::Run(command)))
        }
        Ok(Some((hit, snippet::Expansion::Ask(fields)))) => {
            Ok(Some(SnippetAlias::Ask(SnippetAsk {
                snippet_id: hit.id.clone(),
                name: hit.name.clone(),
                description: hit.description.clone(),
                command: hit.command.clone(),
                fields,
                source: hit.source,
                repo: (hit.source == snippet::Source::Repo)
                    .then(|| repo_name_of(cwd.as_deref()))
                    .flatten(),
            })))
        }
        Ok(None) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// O que o Enter da linha do TYBA fez.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum ShellSubmit {
    /// Foi para o shell.
    Sent,
    /// O comando está pela metade: nada foi escrito, e a caixa quebra a linha.
    Incomplete,
    /// Snippet com segredo: nada foi escrito, e o front abre o diálogo
    /// mascarado. A linha fica como está até o dono rodar ou cancelar.
    Ask(SnippetAsk),
}

/// Roda um snippet com segredo (quadro D2) pela MESMA escrita do Enter da
/// linha: portão do editor de linha, `shell_line_bytes` e o lock de
/// submissão. A quebra que executa é montada aqui, no core, depois das
/// checagens — o webview só manda o id do snippet e os valores.
///
/// O segredo entra na redação ANTES de chegar ao PTY: bloco, checkpoint,
/// histórico e o header do comando em execução só o veem redigido — também
/// depois de reiniciar, pelo replay do daemon. No disco fica só a impressão
/// ([`session::prints`]), nunca o valor.
#[tauri::command]
async fn run_snippet(
    state: State<'_, AppState>,
    id: SessionId,
    snippet_id: String,
    values: Vec<(String, String)>,
) -> Result<(), String> {
    let cwd = session_cwd_of(&state, id).ok();
    let found = snippets_for(&state, cwd.as_deref())?
        .into_iter()
        .find(|s| s.id == snippet_id)
        .ok_or("snippet não encontrado")?;
    let fields = snippet::placeholders(&found.command);
    let secrets: Vec<String> = fields
        .iter()
        .filter(|f| f.secret)
        .map(|f| {
            let value = values
                .iter()
                .find(|(k, _)| *k == f.name)
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            snippet::check_secret(&f.name, &value).map(|()| value)
        })
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let command = snippet::render(&found.command, &values);
    snippet::validate(&found.name, &command).map_err(|e| e.to_string())?;
    if command.contains('\n') {
        return Err(snippet::AliasError::Multiline(found.name).to_string());
    }
    // O Enter da linha seguraria isto como continuação; aqui não há caixa
    // para quebrar a linha, então a aspa aberta é recusada.
    if rich_input::is_incomplete(&command) {
        return Err("o comando do snippet ficou com aspas ou barra abertas".into());
    }
    let gate = state
        .pty_pool
        .line_editor_gate(id)
        .ok_or_else(|| format!("sessão não encontrada: {id}"))?;
    let _ = wait_for_line_editor(gate).await;
    if state.pty_pool.continuation(id).unwrap_or(false) {
        return Err("o shell ainda espera o resto de outro comando".into());
    }
    let bracketed = state
        .pty_pool
        .bracketed_paste(id)
        .ok_or_else(|| format!("sessão não encontrada: {id}"))?;
    let bytes = shell_line_bytes(&command, bracketed)?;
    for value in &secrets {
        session::prints::remember(value);
    }
    let _submitting = state.rich_input_submit.lock();
    state
        .pty_pool
        .write(id, &bytes)
        .map_err(|e| e.to_string())?;
    let _ = state.store.touch_snippet(&found.id);
    Ok(())
}

/// Prévia do quadro D2 ("Vai rodar"): o comando com os campos comuns
/// preenchidos e o segredo mascarado. Não toca o snippet.
#[tauri::command]
fn snippet_ask_preview(command: String, values: Vec<(String, String)>) -> String {
    let masked: Vec<(String, String)> = snippet::placeholders(&command)
        .into_iter()
        .map(|p| {
            let value = if p.secret {
                "••••".to_string()
            } else {
                values
                    .iter()
                    .find(|(k, _)| *k == p.name)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default()
            };
            (p.name, value)
        })
        .collect();
    snippet::render(&command, &masked)
}

/// O "Salvar como snippet" (quadro B): alias sugerido e campos, com o
/// segredo já mascarado. `command` é o do bloco ou do histórico, já redigido.
#[tauri::command]
fn snippet_suggest(command: String) -> Result<snippet::suggest::Suggestion, String> {
    snippet::suggest::suggest(&command).map_err(|e| e.to_string())
}

/// A prévia do comando que fica salvo, com as escolhas aplicadas.
#[tauri::command]
fn snippet_suggest_preview(
    command: String,
    choices: Vec<snippet::suggest::Choice>,
) -> Result<String, String> {
    let suggestion = snippet::suggest::suggest(&command).map_err(|e| e.to_string())?;
    snippet::suggest::apply(&command, &suggestion, &choices).map_err(|e| e.to_string())
}

/// O alias está livre? `shell` quando um binário, alias ou função do shell da
/// sessão já atende pelo nome (o snippet local ganharia dele: o diálogo
/// avisa), `snippet` quando outro snippet já o usa, `invalid` quando não serve
/// de nome.
fn alias_status(state: &AppState, id: Option<SessionId>, alias: &str) -> &'static str {
    let valid = !alias.is_empty()
        && alias.len() <= 64
        && !alias.starts_with('-')
        && alias
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid {
        return "invalid";
    }
    let taken = state
        .store
        .list_snippets()
        .unwrap_or_default()
        .iter()
        .any(|s| s.name == alias);
    if taken {
        return "snippet";
    }
    if let Some(id) = id {
        let sid = id.to_string();
        let shell = completion::binary::path_names(&sid)
            .iter()
            .any(|n| n == alias)
            || completion::binary::reported(&sid)
                .iter()
                .any(|c| c.name == alias);
        if shell {
            return "shell";
        }
    }
    "free"
}

#[tauri::command]
fn snippet_alias_status(
    state: State<'_, AppState>,
    id: Option<SessionId>,
    alias: String,
) -> &'static str {
    alias_status(&state, id, alias.trim())
}

/// Grava o snippet do diálogo. O comando sai do core com as escolhas
/// aplicadas: o webview manda o alias e as escolhas, não o texto final.
#[tauri::command]
fn snippet_save_suggested(
    state: State<'_, AppState>,
    command: String,
    alias: String,
    description: Option<String>,
    choices: Vec<snippet::suggest::Choice>,
) -> Result<(), String> {
    let suggestion = snippet::suggest::suggest(&command).map_err(|e| e.to_string())?;
    let saved =
        snippet::suggest::apply(&command, &suggestion, &choices).map_err(|e| e.to_string())?;
    let alias = alias.trim().to_string();
    snippet::validate(&alias, &saved).map_err(|e| e.to_string())?;
    match alias_status(&state, None, &alias) {
        "free" => {}
        "snippet" => return Err(format!("{alias}: já existe um snippet com esse nome")),
        _ => return Err(format!("{alias}: nome inválido")),
    }
    state
        .store
        .save_snippet(&snippet::Snippet {
            id: uuid::Uuid::new_v4().to_string(),
            name: alias,
            command: saved,
            description: description
                .map(|d| d.trim().to_string())
                .filter(|d| !d.is_empty()),
            tags: Vec::new(),
            source: snippet::Source::Local,
        })
        .map_err(|e| e.to_string())
}

/// "Não perguntar mais para este comando": grava a assinatura do curl,
/// calculada aqui a partir do comando do bloco, e nunca o comando.
#[tauri::command]
fn snippet_invite_refuse(state: State<'_, AppState>, command: String) -> Result<(), String> {
    let sig = snippet::suggest::signature(&command).ok_or("não é um curl")?;
    state
        .store
        .refuse_snippet_invite(&sig)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn snippet_invite_refusals(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    state
        .store
        .list_snippet_invite_refusals()
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn snippet_invite_unrefuse(state: State<'_, AppState>, signature: String) -> Result<(), String> {
    state
        .store
        .delete_snippet_invite_refusal(&signature)
        .map_err(|e| e.to_string())
}

/// O Enter deve virar quebra de linha na caixa em vez de submissão?
///
/// Só quando o comando inteiro pode sair depois como UM bracketed paste. Sem
/// bracketed paste (bash 3.2 do macOS) o multiline é recusado, e segurar o
/// `ls \` na caixa trocaria uma continuação que funciona — o shell no `PS2`,
/// linha a linha — por um erro. Na continuação o texto é o RESTO de um
/// comando que o shell já tem: julgá-lo sozinho daria errado (`echo "` fecha
/// aspas abertas antes, não abre novas).
fn shell_line_waits(normalized: &str, bracketed: bool, continuing: bool) -> bool {
    bracketed && !continuing && rich_input::is_incomplete(normalized)
}

/// O que a linha do TYBA escreve no PTY por um Enter: limpa, texto, quebra.
///
/// Linha vazia é só o Enter, e não nada. Ela é resposta legítima quando o
/// shell está no `PS2` — fecha o `ls \` que não tinha mais o que dizer, ou o
/// `cat <<EOF` sem corpo —, e a linha do TYBA é quem digita a continuação (o
/// terminal fica escondido em modo prompt). No `PS1` um Enter vazio só repinta
/// o prompt, e a caixa nem chega a enviá-lo.
fn shell_line_bytes(normalized: &str, bracketed: bool) -> Result<Vec<u8>, String> {
    let payload = if normalized.trim().is_empty() {
        Vec::new()
    } else {
        rich_input::plan_injection(normalized, bracketed)?
    };
    let mut bytes = Vec::with_capacity(KILL_LINE.len() + payload.len() + 1);
    bytes.extend_from_slice(KILL_LINE);
    bytes.extend_from_slice(&payload);
    bytes.push(b'\n');
    Ok(bytes)
}

/// Bytes crus para o PTY: sinais (Ctrl+C/D/Z) que a linha do TYBA nunca consome.
#[tauri::command]
fn write_control(state: State<'_, AppState>, id: SessionId, bytes: String) -> Result<(), String> {
    if bytes.len() > 8 || !bytes.chars().all(|c| c.is_control()) {
        return Err("apenas caracteres de controle".into());
    }
    state
        .owner_input
        .record(&id.to_string(), bytes.as_bytes(), approvals::now_ms());
    state
        .pty_pool
        .write(id, bytes.as_bytes())
        .map_err(|e| e.to_string())
}

/// Pausa/retoma o agente da sessão (botão ‖ do FocusHUD): SIGSTOP/SIGCONT
/// no process group e o estado no core. Só Unix; no Windows a UI nem
/// mostra o botão.
#[tauri::command]
fn agent_pause(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
    paused: bool,
) -> Result<(), String> {
    pause_agent(&app, &state, id, paused)
}

#[cfg(unix)]
fn pause_agent(
    app: &AppHandle,
    state: &AppState,
    id: SessionId,
    paused: bool,
) -> Result<(), String> {
    let now = approvals::now_ms();
    let session = state.sessions.get(id).ok_or("sessão não existe")?;
    if session.paused_at_ms.is_some() == paused {
        return Ok(());
    }
    // Checa antes de mandar o sinal: nada de parar um processo que o core
    // não vai registrar como pausado.
    if paused {
        if !matches!(session.kind, session::SessionKind::Agent { .. }) {
            return Err(crate::error::AppError::new("session.pause_not_agent").json());
        }
        if session.turn_started_at_ms.is_none() {
            return Err(crate::error::AppError::new("session.pause_no_turn").json());
        }
    }
    state
        .pty_pool
        .pause_group(id, paused)
        .map_err(|e| e.to_string())?;
    state.sessions.set_paused(app, id, paused, now)
}

#[cfg(not(unix))]
fn pause_agent(_: &AppHandle, _: &AppState, _: SessionId, _: bool) -> Result<(), String> {
    Err(crate::error::AppError::new("session.pause_unsupported_os").json())
}

/// Encerra o turno do agente como o dono faria: Esc no PTY (Claude Code e
/// Codex cancelam o turno com Esc). Nunca mata a sessão. Pausado, retoma
/// antes: parado, o agente não leria a tecla.
#[tauri::command]
fn agent_stop_turn(
    app: AppHandle,
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<(), String> {
    if state
        .sessions
        .get(id)
        .is_some_and(|s| s.paused_at_ms.is_some())
    {
        pause_agent(&app, &state, id, false)?;
    }
    state
        .owner_input
        .record(&id.to_string(), b"\x1b", approvals::now_ms());
    state.pty_pool.write(id, b"\x1b").map_err(|e| e.to_string())
}

/// Consulta o modo prompt em vez de esperar o evento: quem assina depois do
/// primeiro prompt nunca receberia o `633;P` e ficaria sem a linha de comando.
/// Prévia de texto de uma sessão (nó do Orbit fora do zoom 100%): as
/// últimas linhas da tela renderizada pelo core, no tamanho real do PTY.
#[tauri::command]
fn session_screen_lines(state: State<'_, AppState>, id: SessionId, max: usize) -> Vec<String> {
    state
        .pty_pool
        .screen_lines(id, max.min(200))
        .unwrap_or_default()
}

/// Ctrl+L na linha de comando: limpa a lista de blocos da sessão, pelo mesmo
/// caminho do `clear` (apaga do disco e avisa o front), sem rodar comando nem
/// deixar bloco.
#[tauri::command]
fn wipe_blocks(id: SessionId) {
    blocks::submit(blocks::Work::Wipe(id.to_string()));
}

/// Blocos já gravados de uma sessão, para reabrir mostrando o que aconteceu
/// antes. Nada é gravado sem ser usado (ADR de 2026-07-10).
#[tauri::command]
async fn session_blocks(
    state: State<'_, AppState>,
    id: SessionId,
) -> Result<Vec<blocks::Block>, String> {
    // Sessão efêmera (nó Terminal do Orbit): os blocos só existem em memória.
    if let Some(live) = blocks::LIVE.list(&id.to_string()) {
        return Ok(live);
    }
    state
        .store
        .list_blocks(&id.to_string(), 200)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn session_prompt_mode(state: State<'_, AppState>, id: SessionId) -> bool {
    state.pty_pool.prompt_mode(id).unwrap_or(false)
}

/// O estado do comando da sessão, o mesmo do `session://command/{id}`.
/// Consulta além do evento: o religar do daemon (D4) refaz o comando em curso
/// no boot, antes de o front assinar, e quem assina tarde não ouve nada.
/// `None` para sessão inexistente ou já morta.
#[tauri::command]
fn session_command(
    state: State<'_, AppState>,
    id: SessionId,
) -> Option<pty::SessionCommandPayload> {
    state.pty_pool.command_state(id)
}

/// Esta sessão subiu com o hook do TYBA injetado?
///
/// Separado de [`session_prompt_mode`] porque `false` lá é ambíguo — responde
/// tanto "ainda não reportou" quanto "nunca vai reportar". A integração só
/// existe para `bash` e `zsh`; sem esta pergunta a interface não distingue um
/// `zsh` que ainda está carregando o `rc` de um `fish` que jamais vai reportar,
/// e acaba prometendo uma linha de comando que nunca chega.
///
/// `false` também para sessão inexistente ou já morta: sem PTY não há hook.
/// O shell que está subindo (qual, e o rc que lê): a etapa real da linha do
/// TYBA enquanto o primeiro prompt não chega. `None` em sessão remota, de
/// agente ou já morta.
#[tauri::command]
fn session_shell_boot(state: State<'_, AppState>, id: SessionId) -> Option<pty::ShellBoot> {
    state.pty_pool.shell_boot(id)
}

#[tauri::command]
fn session_hook_expected(state: State<'_, AppState>, id: SessionId) -> bool {
    state.pty_pool.hook_expected(id).unwrap_or(false)
}

/// O tty está entregando linhas (eco ligado) ou teclas (raw)?
///
/// Decide para onde vai a seta enquanto um comando roda: em modo linha ela é
/// byte literal que ninguém interpreta e ainda é ecoada, virando `^[[A` na
/// saída gravada do bloco. Ver `PtyPool::line_echo`.
///
/// `false` quando não há como saber (Windows, sessão morta): é o estado de
/// sempre, com a tecla indo para o PTY.
#[tauri::command]
fn session_line_echo(state: State<'_, AppState>, id: SessionId) -> bool {
    state.pty_pool.line_echo(id).unwrap_or(false)
}

#[tauri::command]
fn toggle_prompt_mode(state: State<'_, AppState>, id: SessionId) -> Result<(), String> {
    state
        .pty_pool
        .write(id, TOGGLE_PROMPT_MODE)
        .map_err(|e| e.to_string())
}

pub const HISTORY_PREF_KEY: &str = "pref.commandHistory";

fn history_enabled(store: &Store) -> bool {
    store
        .get_setting(HISTORY_PREF_KEY)
        .ok()
        .flatten()
        .map(|value| value != "off")
        .unwrap_or(true)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryHit {
    command: String,
    cwd: Option<String>,
    uses: u32,
    last_used_at_ms: i64,
    in_cwd: bool,
    in_repo: bool,
    /// Nunca saiu com exit code 0. Continua no histórico e ainda completa no
    /// ghost text quando é prefixo do que o usuário digitou — mas não é
    /// oferecido numa lista: `lljh` foi um erro de digitação, e devolvê-lo como
    /// opção é sugerir o próprio engano.
    failed: bool,
}

/// As fontes de histórico que existem no disco, com a contagem de cada uma.
///
/// Só conta: nada entra no banco antes de o usuário mandar importar. É o que o
/// convite de primeiro uso mostra.
#[tauri::command]
async fn scan_shell_history_sources() -> Result<Vec<history::import::source::SourceScan>, String> {
    tauri::async_runtime::spawn_blocking(scan_history_sources)
        .await
        .map_err(|e| e.to_string())?
}

fn scan_history_sources() -> Result<Vec<history::import::source::SourceScan>, String> {
    let Some(home) = ssh::home_dir() else {
        return Ok(Vec::new());
    };
    let sources = history::import::source::resolve(&home, &|name| std::env::var(name).ok());
    Ok(sources
        .iter()
        .filter_map(|source| history::import::source::scan(source).ok())
        .collect())
}

/// Importa o histórico do shell para dentro do `command_history`.
///
/// Superfície **humana**: nenhum hook, tool ou comando de sessão de agente chega
/// aqui. O único canal que o agente tem com o core é o socket de hook, e a
/// resposta dele é uma decisão (`HookAction`), nunca uma ação como esta.
#[tauri::command]
async fn import_shell_history(app: AppHandle) -> Result<history::import::ImportReport, String> {
    off_main(app, move |app, state| {
        let Some(home) = ssh::home_dir() else {
            return Err("history_import_no_home".into());
        };
        let sources = history::import::source::resolve(&home, &|name| std::env::var(name).ok());
        let report = history::import::run(&state.store, &sources, &mut |progress| {
            let _ = app.emit(history::import::EVENT_PROGRESS, progress);
        })
        .map_err(|error| error.to_string())?;
        Ok(report)
    })
    .await?
}

/// Fuzzy + frecência no core: o webview recebe a lista já ordenada (princípio #1).
#[tauri::command]
async fn search_command_history(
    state: State<'_, AppState>,
    query: String,
    cwd: Option<String>,
    repo_root: Option<String>,
    session_id: Option<String>,
    filter: Option<history::HistoryFilter>,
    limit: usize,
) -> Result<Vec<HistoryHit>, String> {
    // Janela que começa no futuro devolveria vazio sem explicação, e o usuário
    // leria isso como "não tenho histórico". É erro de quem chamou: cai para
    // sem filtro de período em vez de mentir com uma lista vazia.
    let mut filter = filter.unwrap_or_default();
    if !filter.since_is_sane(approvals::now_ms() as i64) {
        filter.since_ms = None;
    }
    history_hits_filtered(
        &state,
        &query,
        cwd.as_deref(),
        repo_root.as_deref(),
        session_id.as_deref(),
        &filter,
        limit,
        // A paleta é um REGISTRO: a pergunta ali é "o que eu rodei", e o mais
        // recente vem primeiro.
        history::Ordem::Recencia,
    )
}

/// O corpo do comando, síncrono, para quem já está numa thread — `suggest_line`
/// chama daqui em vez de `.await` no comando só para não virar duas travessias.
fn history_hits(
    state: &AppState,
    query: &str,
    cwd: Option<&str>,
    repo_root: Option<&str>,
    limit: usize,
    ordem: history::Ordem,
) -> Result<Vec<HistoryHit>, String> {
    history_hits_filtered(
        state,
        query,
        cwd,
        repo_root,
        None,
        &history::HistoryFilter::default(),
        limit,
        ordem,
    )
}

#[allow(clippy::too_many_arguments)]
fn history_hits_filtered(
    state: &AppState,
    query: &str,
    cwd: Option<&str>,
    repo_root: Option<&str>,
    session_id: Option<&str>,
    filter: &history::HistoryFilter,
    limit: usize,
    ordem: history::Ordem,
) -> Result<Vec<HistoryHit>, String> {
    let candidates = state
        .store
        .history_candidates_filtered(Some(query.trim()), cwd, repo_root, session_id, filter)
        .map_err(|e| e.to_string())?;
    let grid = rank_history(candidates, query, limit, ordem);
    let Some(mut own) = own_history_hits(session_id, query, cwd, repo_root, filter, limit, ordem)
    else {
        return Ok(grid);
    };
    // Sessão efêmera: o histórico dela primeiro; o da grade, que é do mesmo
    // dono, depois — sem repetir o que ela já mostra.
    for hit in grid {
        if !own.iter().any(|mine| mine.command == hit.command) {
            own.push(hit);
        }
    }
    own.truncate(limit.min(500));
    Ok(own)
}

/// O histórico da própria sessão efêmera (`history::LIVE`), ranqueado como o
/// do banco. `None` quando a sessão não é efêmera (então só o banco responde).
fn own_history_hits(
    session_id: Option<&str>,
    query: &str,
    cwd: Option<&str>,
    repo_root: Option<&str>,
    filter: &history::HistoryFilter,
    limit: usize,
    ordem: history::Ordem,
) -> Option<Vec<HistoryHit>> {
    let records = history::LIVE.list(session_id?)?;
    let candidates = history::live_candidates(&records, cwd, repo_root, filter);
    Some(rank_history(candidates, query, limit, ordem))
}

/// Fuzzy filtra, a `ordem` ordena, o teto corta.
fn rank_history(
    candidates: Vec<history::HistoryCandidate>,
    query: &str,
    limit: usize,
    ordem: history::Ordem,
) -> Vec<HistoryHit> {
    use fuzzy_matcher::skim::SkimMatcherV2;
    use fuzzy_matcher::FuzzyMatcher;

    let query = query.trim();
    let matcher = SkimMatcherV2::default();
    let now = approvals::now_ms() as i64;
    // O fuzzy FILTRA — decide quem aparece. Quem ordena é a `ordem`, e ela
    // depende da pergunta que a superfície faz. Multiplicar a relevância do
    // fuzzy pela frecência, como era antes, misturava as duas coisas e fazia a
    // paleta responder "o que você provavelmente quer" quando a pergunta era
    // "o que eu acabei de rodar".
    let mut candidates: Vec<history::HistoryCandidate> = candidates
        .into_iter()
        .filter(|candidate| {
            query.is_empty() || matcher.fuzzy_match(&candidate.command, query).is_some()
        })
        .collect();
    history::ordenar(&mut candidates, ordem, now);
    let mut scored: Vec<(f64, HistoryHit)> = candidates
        .into_iter()
        .enumerate()
        .map(|(posicao, candidate)| {
            // A ordem já está decidida acima; o score aqui só a preserva.
            let score = -(posicao as f64);
            (
                score,
                HistoryHit {
                    // Mesma regra da frecência: sem exit code conhecido não há
                    // fracasso a marcar. Comando importado não grava código, e
                    // carimbá-lo de "falhou" seria mentira na UI.
                    failed: candidate.known_exit_codes > 0 && candidate.successes == 0,
                    command: candidate.command,
                    cwd: candidate.cwd,
                    uses: candidate.uses,
                    last_used_at_ms: candidate.last_used_at_ms,
                    in_cwd: candidate.in_cwd,
                    in_repo: candidate.in_repo,
                },
            )
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored
        .into_iter()
        .take(limit.min(500))
        .map(|(_, hit)| hit)
        .collect()
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CommandSuggestion {
    command: String,
    /// Só serve para o ghost text; a lista filtra.
    failed: bool,
    /// `history` ou `snippet` — a UI marca a origem; o usuário precisa saber que
    /// aquele comando é um snippet, não algo que ele já rodou.
    kind: &'static str,
    label: Option<String>,
}

const SUGGEST_LIMIT: usize = 8;

/// O que aparece na lista da linha de comando: histórico em ORDEM DE EXECUÇÃO
/// e, depois dele, snippets. O ranking fica no core (princípio #1) — o webview
/// recebe pronto e só desenha.
#[tauri::command]
async fn suggest_commands(
    state: State<'_, AppState>,
    query: String,
    cwd: Option<String>,
    repo_root: Option<String>,
) -> Result<Vec<CommandSuggestion>, String> {
    command_suggestions(&state, &query, cwd.as_deref(), repo_root.as_deref(), None)
}

/// A lista responde "o que eu rodei?", e a resposta é cronológica.
///
/// Ela era ordenada por frecência — a mesma conta do ghost — e o comando que
/// acabou de rodar aparecia no meio, abaixo de um que se usa todo dia. Quem
/// abre a lista com ↑ espera o gesto do shell: o último executado, já
/// escolhido, colado na caixa. A frecência continua mandando no cinza (ver
/// [`ghost_command`]), que é previsão, não registro.
///
/// Snippet vem DEPOIS do histórico: antes ele vinha primeiro, e com a lista
/// abrindo acima da caixa isso o punha no lugar do último comando executado —
/// justamente o item que o ↑ escolhe.
///
/// Sessão efêmera (nó Terminal do Orbit): a lista é SÓ o histórico dela. O ↑
/// já escolhe o primeiro item, e ↑ e Enter rodando um comando da grade, nunca
/// digitado no nó, é o defeito que isto fecha. A grade ainda entra no cinza
/// ([`ghost_command`]), que é previsão e só o `→` aceita.
fn command_suggestions(
    state: &AppState,
    query: &str,
    cwd: Option<&str>,
    repo_root: Option<&str>,
    session_id: Option<&str>,
) -> Result<Vec<CommandSuggestion>, String> {
    use fuzzy_matcher::skim::SkimMatcherV2;
    use fuzzy_matcher::FuzzyMatcher;

    let query = query.trim();
    let matcher = SkimMatcherV2::default();
    let mut snippets: Vec<CommandSuggestion> = Vec::new();
    if !query.is_empty() {
        for snippet in state.store.list_snippets().unwrap_or_default() {
            if matcher.fuzzy_match(&snippet.name, query).is_some()
                || snippet.command.starts_with(query)
            {
                snippets.push(CommandSuggestion {
                    command: snippet.command,
                    failed: false,
                    kind: "snippet",
                    label: Some(snippet.name),
                });
            }
            if snippets.len() >= 3 {
                break;
            }
        }
    }

    let own = own_history_hits(
        session_id,
        query,
        cwd,
        repo_root,
        &history::HistoryFilter::default(),
        SUGGEST_LIMIT,
        history::Ordem::Recencia,
    );
    let history = match own {
        Some(own) => own,
        None => history_hits(
            state,
            query,
            cwd,
            repo_root,
            SUGGEST_LIMIT,
            history::Ordem::Recencia,
        )?,
    }
    .into_iter()
    .map(|hit| CommandSuggestion {
        command: hit.command,
        failed: hit.failed,
        kind: "history",
        label: None,
    })
    .collect();
    Ok(history_then_snippets(history, snippets, SUGGEST_LIMIT))
}

/// Histórico na ordem em que chegou, depois os snippets que ainda não estão
/// nele, até o limite. Snippet que repete um comando do histórico sai: o
/// histórico já o mostra, e mais perto da caixa.
fn history_then_snippets(
    history: Vec<CommandSuggestion>,
    snippets: Vec<CommandSuggestion>,
    limit: usize,
) -> Vec<CommandSuggestion> {
    let mut out = history;
    for snippet in snippets {
        if !out.iter().any(|s| s.command == snippet.command) {
            out.push(snippet);
        }
    }
    out.truncate(limit);
    out
}

/// O resto em cinza: o comando que o dono PROVAVELMENTE vai rodar.
///
/// Frecência, e não recência: o que se usa todo dia vale mais que o que rodou
/// uma vez — trocar por recência faria o cinza sugerir o último comando em vez
/// do provável. Só serve comando que começa EXATAMENTE com o que está escrito
/// (sem `trim`): ghost que não é prefixo mentiria sobre o que o `→` completa.
///
/// Sessão efêmera: o histórico dela primeiro, a grade depois
/// ([`history_hits_filtered`]).
fn ghost_command(
    state: &AppState,
    raw_query: &str,
    cwd: Option<&str>,
    repo_root: Option<&str>,
    session_id: Option<&str>,
) -> Option<String> {
    if raw_query.trim().is_empty() {
        return None;
    }
    history_hits_filtered(
        state,
        raw_query,
        cwd,
        repo_root,
        session_id,
        &history::HistoryFilter::default(),
        SUGGEST_LIMIT,
        history::Ordem::Frecencia,
    )
    .ok()?
    .into_iter()
    .map(|hit| hit.command)
    .find(|command| command.len() > raw_query.len() && command.starts_with(raw_query))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BinarySuggestion {
    name: String,
    /// `path` | `alias` | `function` | `builtin` — o que a lista mostra ao lado
    /// do nome para o dono distinguir o que é dele do que é do sistema.
    kind: &'static str,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct LineSuggestions {
    commands: Vec<CommandSuggestion>,
    /// Ver [`ghost_command`]. Separado de `commands` porque as duas perguntas
    /// têm ordens diferentes: a lista é cronológica, o cinza é frecência.
    ghost: Option<String>,
    paths: Vec<String>,
    arguments: Vec<ArgumentSuggestion>,
    binaries: Vec<BinarySuggestion>,
}

/// Caminhos do servidor para uma sessão SSH. `None` quando a sessão não é SSH
/// — aí quem responde é a completação local, como sempre.
///
/// Sem canal (regra 25) devolve lista vazia, e vazia é o certo: sugerir o que
/// existe na máquina local seria responder sobre outro disco.
fn remote_path_suggestions(
    state: &AppState,
    session_id: Option<&str>,
    cwd: &str,
    token: &str,
) -> Option<Vec<String>> {
    let id = SessionId::parse_str(session_id?).ok()?;
    // A sessão no daemon de um host: o painel de arquivos de lá ainda não
    // existe (R2), e o disco local responderia sobre outra máquina (regra 25).
    if matches!(state.sessions.get(id)?.kind, SessionKind::Remote { .. }) {
        return Some(Vec::new());
    }
    let (host_id, alias, _) = ssh_target(state, id)?;
    let panel = state
        .remote_files
        .ensure(id, || files::remote::build_panel(&alias, None))
        .ok();
    let _ = host_id;
    Some(match panel {
        Some(panel) => panel.complete_path(cwd, token),
        None => Vec::new(),
    })
}

/// O Host de uma sessão SSH, pelo id que o front manda como texto.
fn host_of_session(state: &AppState, session_id: &str) -> Option<String> {
    let id = SessionId::parse_str(session_id).ok()?;
    // A sessão no daemon de um host também é do servidor: sem os nomes de
    // lá a lista fica vazia, nunca a do disco local (regra 25).
    match state.sessions.get(id)?.kind {
        SessionKind::Ssh { host_id } | SessionKind::Remote { host_id } => Some(host_id),
        _ => None,
    }
}

/// Os comandos que existem na sessão e começam com o prefixo.
///
/// Só é chamado quando o caret está no PRIMEIRO token — quem sabe disso é o
/// front, que tem o caret, e por isso `command_prefix` chega `None` fora dali.
/// Lista vazia não custa consulta nenhuma.
fn binary_suggestions(
    state: &AppState,
    session_id: Option<&str>,
    command_prefix: Option<&str>,
) -> Vec<BinarySuggestion> {
    use completion::binary::{Command as BinaryCommand, Kind};

    let (Some(session_id), Some(prefix)) = (session_id, command_prefix) else {
        return Vec::new();
    };
    if prefix.is_empty() {
        return Vec::new();
    }

    let mut found: Vec<BinaryCommand> = completion::binary::reported(session_id)
        .into_iter()
        .filter(|c| c.name.starts_with(prefix))
        .collect();
    for name in completion::binary::path_names(session_id) {
        if !name.starts_with(prefix) || found.iter().any(|seen| seen.name == name) {
            continue;
        }
        found.push(BinaryCommand {
            name,
            kind: Kind::Path,
        });
    }

    // A frecência que ordena é a MESMA do histórico — não há segunda régua. Só o
    // primeiro token de cada comando interessa: o histórico guarda a linha
    // inteira, e `git commit -m x` diz que `git` é usado, não `git commit -m x`.
    let used: Vec<String> = state
        .store
        .history_with_prefix_of_host(prefix, 200, host_of_session(state, session_id).as_deref())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|line| line.split_whitespace().next().map(str::to_string))
        .collect();

    completion::binary::rank(found, &used)
        .into_iter()
        .take(SUGGEST_LIMIT)
        .map(|c| BinarySuggestion {
            name: c.name,
            kind: match c.kind {
                Kind::Path => "path",
                Kind::Alias => "alias",
                Kind::Function => "function",
                Kind::Builtin => "builtin",
            },
        })
        .collect()
}

/// Uma chamada por tecla, não três.
///
/// Histórico, caminho e argumento eram três `invoke` separados a cada
/// digitação: três travessias da ponte do webview e três consultas, para uma
/// única mudança de estado na tela.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn suggest_line(
    state: State<'_, AppState>,
    query: String,
    cwd: Option<String>,
    repo_root: Option<String>,
    path_token: Option<String>,
    arg_prefix: Option<String>,
    arg_token: Option<String>,
    session_id: Option<String>,
    command_prefix: Option<String>,
) -> Result<LineSuggestions, String> {
    let paths = match (&cwd, &path_token) {
        // Regra 21: numa sessão SSH o caminho é do servidor, pelo SFTP que o
        // explorador remoto já usa. Nunca o disco local: o `cwd` que chega aqui
        // é o do shell REMOTO, e listá-lo aqui responderia sobre outra máquina.
        (Some(cwd), Some(token)) if !cwd.is_empty() => {
            match remote_path_suggestions(&state, session_id.as_deref(), cwd, token) {
                Some(found) => found,
                None => completion::complete_path(std::path::Path::new(cwd), token),
            }
        }
        _ => Vec::new(),
    };
    let arguments = match (&arg_prefix, &arg_token) {
        (Some(prefix), Some(token)) => {
            argument_candidates(&state, prefix, token, cwd.as_deref(), repo_root.as_deref())?
        }
        _ => Vec::new(),
    };
    let commands = command_suggestions(
        &state,
        &query,
        cwd.as_deref(),
        repo_root.as_deref(),
        session_id.as_deref(),
    )?;
    let ghost = ghost_command(
        &state,
        &query,
        cwd.as_deref(),
        repo_root.as_deref(),
        session_id.as_deref(),
    );
    let binaries = binary_suggestions(&state, session_id.as_deref(), command_prefix.as_deref());
    Ok(LineSuggestions {
        commands,
        ghost,
        paths,
        arguments,
        binaries,
    })
}

/// O `cwd` vem do front, que o recebe por `OSC 7` — atacante-controlável, e por
/// isso **display-only** (ADR de 2026-07-08). Aqui ele só escolhe qual diretório
/// listar para sugerir: nenhuma decisão de segurança sai daqui, e o usuário
/// alcança qualquer caminho digitando de qualquer jeito.
#[tauri::command]
async fn complete_path(cwd: String, token: String) -> Vec<String> {
    if cwd.is_empty() {
        return Vec::new();
    }
    blocking_or_default(move || completion::complete_path(std::path::Path::new(&cwd), &token)).await
}

/// Candidatos vindos de quem sabe: o git, o `package.json`, o `Makefile`, o
/// gestor de conexões.
///
/// Só roda quando a tabela de `completion::argument` reconhece o prefixo, o que
/// é raro — só depois de `git checkout `, `npm run ` e afins. Fora disso não há
/// leitura de disco nem processo novo, e a completação segue pelo histórico
/// como antes. É o que mantém isto fora do caminho quente da digitação.
fn provider_candidates(
    state: &AppState,
    prefix: &str,
    cwd: Option<&str>,
    repo_root: Option<&str>,
) -> Vec<String> {
    use completion::argument::{find_upwards, parse_make_targets, parse_package_scripts, Provider};

    let Some(provider) = completion::argument::provider_for(prefix) else {
        return Vec::new();
    };
    let root = repo_root.map(std::path::Path::new);
    let here = cwd.map(std::path::Path::new);

    use completion::generator::GitQuery;
    // Onde o git roda: o diretório do painel, quando ele está dentro do repo —
    // é o que faz `git add ` em `src/` oferecer `main.rs` e não `src/main.rs`.
    // Fora do repo (ou sem repo, como na sessão SSH, cujo cwd é de OUTRA
    // máquina) não há o que perguntar ao git local.
    let git_dir = root.map(|repo| match here {
        Some(dir) if dir.starts_with(repo) => dir,
        _ => repo,
    });
    let ask_git = |query: GitQuery| -> Vec<String> {
        git_dir
            .map(|dir| completion::generator::run(query, dir))
            .unwrap_or_default()
    };

    match provider {
        Provider::GitBranch => ask_git(GitQuery::Branches),
        Provider::GitRemote => ask_git(GitQuery::Remotes),
        Provider::GitChangedFile => ask_git(GitQuery::ChangedFiles),
        Provider::NpmScript => here
            .and_then(|dir| find_upwards(dir, "package.json", root))
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|source| parse_package_scripts(&source))
            .unwrap_or_default(),
        Provider::MakeTarget => here
            .and_then(|dir| find_upwards(dir, "Makefile", root))
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|source| parse_make_targets(&source))
            .unwrap_or_default(),
        Provider::SshHost => state
            .store
            .load_hosts()
            .map(|hosts| hosts.into_iter().map(|h| h.alias).collect())
            .unwrap_or_default(),
        Provider::DockerContainer => state.docker.completion_names(),
    }
}

/// Os candidatos de argumento, do provedor e do histórico, sem repetir.
///
/// O provedor manda **quem existe**; o histórico manda **em que ordem**. O que
/// o histórico conhece e o provedor não (flag, argumento livre) entra no fim —
/// perder isso seria trocar um buraco por outro.
/// Um candidato de argumento, com a descrição quando a base a conhece.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ArgumentSuggestion {
    value: String,
    description: Option<String>,
    /// Quantas vezes o histórico já rodou este passo; 0 = nunca.
    uses: u32,
    /// `subcommand` ou `option` quando vem da base — separa os grupos na tela.
    kind: Option<String>,
    /// A forma longa da mesma flag (`--message` para `-m`).
    alias: Option<String>,
}

/// O comando e o que já foi digitado depois dele.
///
/// `git ` → `("git", "")`; `docker container ` → `("docker", "container")`.
/// Flag é descartada pelo mesmo motivo que em `argument::provider_for`:
/// `git -c x checkout ` continua sendo um checkout.
fn command_and_scope(prefix: &str) -> (String, String) {
    let mut palavras = prefix.split_whitespace().filter(|w| !w.starts_with('-'));
    let comando = palavras.next().unwrap_or_default();
    let escopo: Vec<&str> = palavras.collect();
    (
        comando.rsplit('/').next().unwrap_or(comando).to_string(),
        escopo.join(" "),
    )
}

fn argument_candidates(
    state: &AppState,
    prefix: &str,
    token: &str,
    cwd: Option<&str>,
    repo_root: Option<&str>,
) -> Result<Vec<ArgumentSuggestion>, String> {
    let used = state
        .store
        .history_with_prefix(prefix, 400)
        .map_err(|e| e.to_string())?;
    let from_history = completion::next_tokens(&used, prefix, token);
    let uses = completion::argument::token_uses(
        &state
            .store
            .history_counts_with_prefix(prefix, 400)
            .unwrap_or_default(),
        prefix,
        token,
    );

    let mut found = completion::argument::rank(
        provider_candidates(state, prefix, cwd, repo_root)
            .into_iter()
            .filter(|c| c.starts_with(token) && c != token)
            .collect(),
        &from_history,
    );
    for extra in from_history {
        if !found.contains(&extra) {
            found.push(extra);
        }
    }

    // A base entra por ÚLTIMO na ordem e PRIMEIRO na descrição.
    //
    // Por último porque provedor e histórico são mais específicos: o provedor
    // sabe quais branches existem agora, o histórico sabe o que o dono faz. A
    // base sabe o que o comando oferece, que é o mais genérico dos três.
    //
    // Mas ela não é só uma quarta lista: quem já usou `git commit` o tem no
    // histórico, e é a base que sabe o que `commit` FAZ. Então ela enriquece o
    // que já está lá antes de acrescentar o que falta.
    let (comando, escopo) = command_and_scope(prefix);
    // 150 e não 40: `git ` tem 95 subcomandos, e cortar em ordem alfabética
    // deixava `push` e `status` de fora da lista que diz "digite para filtrar".
    let da_base = state
        .store
        .spec_completions_with_kind(&comando, &escopo, token, 150)
        .unwrap_or_default();
    let mut descricoes: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut tipos: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for (nome, descricao, tipo) in &da_base {
        if let Some(d) = descricao {
            descricoes.insert(nome.clone(), d.clone());
        }
        tipos.insert(nome.clone(), tipo.clone());
    }
    for (nome, _, _) in da_base {
        if !found.contains(&nome) && nome != token {
            found.push(nome);
        }
    }

    found.truncate(150);
    let candidates = found
        .into_iter()
        .map(|value| completion::argument::Candidate {
            description: descricoes.remove(&value),
            uses: uses.get(&value).copied().unwrap_or(0),
            kind: tipos.remove(&value),
            alias: None,
            value,
        })
        .collect();
    Ok(completion::argument::pair_flags(candidates)
        .into_iter()
        .map(|c| ArgumentSuggestion {
            value: c.value,
            description: c.description,
            uses: c.uses,
            kind: c.kind,
            alias: c.alias,
        })
        .collect())
}

/// Assíncrono **de propósito**: o provedor de Docker pode custar um `docker ps`
/// (~45 ms medidos nesta máquina), e comando síncrono do Tauri roda na main
/// thread do macOS — a mesma que desenha o webview. Síncrono aqui seria engasgo
/// visível na digitação, e o cache do cliente não cobre a primeira chamada.
#[tauri::command]
async fn complete_argument(
    state: State<'_, AppState>,
    prefix: String,
    token: String,
    cwd: Option<String>,
    repo_root: Option<String>,
) -> Result<Vec<ArgumentSuggestion>, String> {
    argument_candidates(
        &state,
        &prefix,
        &token,
        cwd.as_deref(),
        repo_root.as_deref(),
    )
}

#[tauri::command]
fn command_history_total(state: State<'_, AppState>) -> Result<i64, String> {
    state
        .store
        .command_history_total()
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn clear_command_history(app: AppHandle, repo_root: Option<String>) -> Result<(), String> {
    off_main(app, move |_app, state| {
        state
            .store
            .clear_command_history(repo_root.as_deref())
            .map_err(|e| e.to_string())
    })
    .await?
}

/// Painel de estatísticas de agente: agregação em SQL, no core (princípio #1).
///
/// `days` é a janela (`None` = tudo) e vira um corte em epoch ms AQUI, não no
/// webview: "os últimos 7 dias" contados no relógio de quem desenha renderia um
/// recorte diferente do que o banco filtrou.
///
/// Só leitura — este comando não executa, não re-roda e não apaga nada.
#[tauri::command]
async fn agent_stats(
    state: State<'_, AppState>,
    days: Option<u32>,
    repo_root: Option<String>,
) -> Result<stats::AgentStats, String> {
    let since = stats::window_start_ms(days, approvals::now_ms());
    state
        .store
        .agent_stats(since, repo_root.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn set_history_enabled(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    state
        .store
        .set_setting(HISTORY_PREF_KEY, if enabled { "on" } else { "off" })
        .map_err(|e| e.to_string())?;
    history::set_enabled(enabled);
    Ok(())
}

/// Spike da proposta 13 (flag `[experimental] codex_app_server`): o que o
/// observador do `codex app-server` sabe da sessão — tokens, rate limits,
/// modelo, tamanho do diff e contadores. `None` sem observador (flag
/// desligada, fluxo normal, outra plataforma). Sem UI por ora.
#[tauri::command]
fn codex_observer_snapshot(session_id: String) -> Result<Option<serde_json::Value>, String> {
    let _id: session::SessionId = session_id.parse().map_err(|_| "id inválido".to_string())?;
    #[cfg(unix)]
    {
        Ok(agent::codex_app_server::snapshot(_id)
            .and_then(|state| serde_json::to_value(state).ok()))
    }
    #[cfg(not(unix))]
    {
        Ok(None)
    }
}

/// Locais sempre; do repositório **só depois do consentimento** por hash — o
/// mesmo de `.tyba/config.toml`. Clonar um repo não coloca comando na paleta.
#[tauri::command]
async fn list_snippets(
    state: State<'_, AppState>,
    repo_root: Option<String>,
) -> Result<Vec<snippet::Snippet>, String> {
    snippets_for(&state, repo_root.as_deref().map(std::path::Path::new))
}

/// Os snippets que valem em `dir`: locais e, com consentimento, os do repo.
fn snippets_for(
    state: &AppState,
    dir: Option<&std::path::Path>,
) -> Result<Vec<snippet::Snippet>, String> {
    let mut snippets = state.store.list_snippets().map_err(|e| e.to_string())?;
    let Some(root) = dir else {
        return Ok(snippets);
    };
    let param = repo::canonicalize_or(root);
    let Some(top) = repo::toplevel(&param).map(|t| repo::canonicalize_or(&t)) else {
        return Ok(snippets);
    };
    let Ok(Some((config, hash))) = repo_config::load(&top) else {
        return Ok(snippets);
    };
    let consented = state
        .store
        .config_consent(&top.to_string_lossy(), &hash)
        .ok()
        .flatten()
        .unwrap_or(false);
    if consented {
        snippets.extend(config.snippets);
    }
    Ok(snippets)
}

#[tauri::command]
fn save_snippet(state: State<'_, AppState>, snippet: snippet::Snippet) -> Result<(), String> {
    if snippet.source != snippet::Source::Local {
        return Err("snippet de repositório é editado no .tyba/config.toml".into());
    }
    snippet::validate(&snippet.name, &snippet.command).map_err(|e| e.to_string())?;
    state
        .store
        .save_snippet(&snippet)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn delete_snippet(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.store.delete_snippet(&id).map_err(|e| e.to_string())
}

/// A lista já traz o texto que mudou no `.md` com o app fechado (B5), sem
/// criar arquivo: a nota ainda sem `.md` vai para o disco na primeira
/// gravação do dono ou no `orbit_get_graph`.
#[tauri::command]
fn orbit_list_graphs(
    state: State<'_, AppState>,
    notes: State<'_, orbit::note_file::SharedNoteFiles>,
) -> Result<Vec<orbit::Graph>, String> {
    let graphs = state.store.list_orbit_graphs().map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(graphs.len());
    for graph in graphs {
        let stored = state
            .store
            .get_orbit_graph(&graph.id)
            .map_err(|e| e.to_string())?;
        let Some(mut stored) = stored else { continue };
        let consented = stored.consented;
        let r = notes.refresh(&mut stored, &mut |g| {
            state
                .store
                .save_orbit_graph(g, consented, None)
                .map_err(|e| e.to_string())
        });
        if let Err(e) = r {
            eprintln!("[orbit] notas do grafo {}: {e}", graph.id);
        }
        out.push(stored.value);
    }
    Ok(out)
}

/// Abrir o grafo traz para as notas o que mudou no `.md` com o app fechado,
/// e manda para o disco a nota que ainda não tinha arquivo (B5).
#[tauri::command]
fn orbit_get_graph(
    state: State<'_, AppState>,
    notes: State<'_, orbit::note_file::SharedNoteFiles>,
    runs: State<'_, orbit::run::SharedRuns>,
    id: String,
) -> Result<Option<orbit::Graph>, String> {
    let Some(mut stored) = state
        .store
        .get_orbit_graph(&id)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let consented = stored.consented;
    let mut wrote = false;
    notes.open(&mut stored, &mut |g| {
        wrote = true;
        state
            .store
            .save_orbit_graph(g, consented, None)
            .map_err(|e| e.to_string())
    })?;
    if wrote {
        let mut stripped = stored.value.clone();
        orbit::secret::strip(&mut stripped);
        runs.graph_saved(&stripped);
    }
    Ok(Some(stored.value))
}

/// Estado de cada nota do grafo para a tela (B5): no disco, só no TYBA, sem
/// arquivo, em conflito (com as duas versões) ou recusada.
#[tauri::command]
fn orbit_note_states(
    state: State<'_, AppState>,
    notes: State<'_, orbit::note_file::SharedNoteFiles>,
    graph_id: String,
) -> Result<Vec<orbit::note_file::NoteState>, String> {
    let stored = state
        .store
        .get_orbit_graph(&graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?;
    notes.states(&stored)
}

/// Conflito da nota: `keep_mine = false` recarrega do disco, `true` grava a
/// versão do dono por cima. Devolve o texto que a nota fica tendo.
#[tauri::command]
async fn orbit_note_resolve(
    app: AppHandle,
    graph_id: String,
    node_id: String,
    keep_mine: bool,
) -> Result<String, String> {
    off_main(app, move |app, _| {
        app.state::<orbit::note_file::SharedNoteFiles>()
            .resolve(&graph_id, &node_id, keep_mine)
    })
    .await?
}

/// "Gravar de novo": recria o `.md` da nota sem arquivo. Devolve o caminho
/// relativo à pasta do grafo.
#[tauri::command]
async fn orbit_note_rewrite(
    app: AppHandle,
    graph_id: String,
    node_id: String,
) -> Result<String, String> {
    off_main(app, move |app, _| {
        app.state::<orbit::note_file::SharedNoteFiles>()
            .rewrite(&graph_id, &node_id)
    })
    .await?
}

/// "Mostrar no Finder" (no Linux e no Windows, "Mostrar na pasta") do `.md`
/// da nota: o core acha o arquivo pelo nó e recusa o que sair da pasta do
/// grafo.
#[tauri::command]
fn orbit_note_reveal(
    state: State<'_, AppState>,
    notes: State<'_, orbit::note_file::SharedNoteFiles>,
    graph_id: String,
    node_id: String,
) -> Result<(), String> {
    let stored = state
        .store
        .get_orbit_graph(&graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?;
    let path = notes.reveal_path(&graph_id, &stored.value.dir, &node_id)?;
    tauri_plugin_opener::reveal_item_in_dir(path).map_err(|e| e.to_string())
}

/// Modo diagnóstico ([`diag`]): ligado ou não.
#[tauri::command]
fn diagnostic_mode_get() -> bool {
    diag::enabled()
}

/// Liga/desliga o modo diagnóstico e guarda a escolha. `async` (como os dois
/// abaixo): grava em disco, e command síncrono roda na main thread.
#[tauri::command]
async fn diagnostic_mode_set(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    state
        .store
        .set_setting(diag::KEY_ENABLED, if enabled { "true" } else { "false" })
        .map_err(|e| e.to_string())?;
    diag::global().set_enabled(enabled);
    Ok(())
}

/// "Abrir pasta dos logs": revela o arquivo atual no gerenciador de arquivos
/// (ou abre a pasta, se ele ainda não existe).
#[tauri::command]
async fn diagnostic_reveal_logs() -> Result<(), String> {
    let target = diag::reveal_target().ok_or("pasta de logs indisponível")?;
    if target.is_file() {
        tauri_plugin_opener::reveal_item_in_dir(target).map_err(|e| e.to_string())
    } else {
        diag::create_log_dir(&target).map_err(|e| e.to_string())?;
        tauri_plugin_opener::open_path(target, None::<&str>).map_err(|e| e.to_string())
    }
}

/// Um command que o webview viu falhar, para o log de diagnóstico. O front só
/// chama com o modo ligado. Nunca o texto do erro (um stderr de hook pode
/// levar segredo sem padrão conhecido): só o `code` do [`AppError`], se tem,
/// e o tamanho do detalhe.
#[tauri::command]
async fn diagnostic_ipc_error(command: String, code: Option<String>, detail_len: usize) {
    crate::diag!(
        "ipc",
        "{command} falhou: code={} detalhe={detail_len} caracteres (não gravado)",
        code.as_deref().unwrap_or("-")
    );
}

/// "Abrir no editor" do `.md` da nota: a aba de editor de uma sessão local
/// cuja pasta contém o arquivo. Sessão SSH nunca: o caminho é desta máquina,
/// e o prefixo dele pode casar com um caminho do remoto.
#[tauri::command]
async fn orbit_note_open_editor(
    app: AppHandle,
    state: State<'_, AppState>,
    notes: State<'_, orbit::note_file::SharedNoteFiles>,
    graph_id: String,
    node_id: String,
) -> Result<EditorTabOpened, String> {
    let stored = state
        .store
        .get_orbit_graph(&graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?;
    let path = notes.reveal_path(&graph_id, &stored.value.dir, &node_id)?;
    let local: Vec<SessionId> = state
        .layout
        .active_sessions()
        .into_iter()
        .filter(|s| remote_target(&state, *s).is_none())
        .collect();
    open_in_files_screen(&app, &state, local, &path.to_string_lossy(), false).await
}

/// "Remover nó" da nota sem arquivo: devolve o grafo gravado.
#[tauri::command]
fn orbit_note_remove(
    notes: State<'_, orbit::note_file::SharedNoteFiles>,
    graph_id: String,
    node_id: String,
) -> Result<orbit::Graph, String> {
    notes.remove(&graph_id, &node_id)
}

/// Valida no core antes de gravar: o front oferece só ligação válida, mas não
/// é quem decide. Grafo salvo pelo dono é dele — fica consentido. Navegador
/// que saiu do grafo leva junto cookies, login e armazenamento.
#[tauri::command]
fn orbit_save_graph(
    app: AppHandle,
    state: State<'_, AppState>,
    views: State<'_, orbit::browser::BrowserViews>,
    runs: State<'_, orbit::run::SharedRuns>,
    notes: State<'_, orbit::note_file::SharedNoteFiles>,
    mut graph: orbit::Graph,
    note_bases: Option<std::collections::HashMap<String, String>>,
) -> Result<(), String> {
    let integrations = state
        .store
        .list_orbit_integrations()
        .map_err(|e| e.to_string())?;
    // Nó apagado sai do grupo; o grupo que fica vazio some com as ligações.
    orbit::group::prune(&mut graph);
    orbit::validate_graph(&graph, &integrations).map_err(|e| e.to_string())?;
    let before = state
        .store
        .get_orbit_graph(&graph.id)
        .map_err(|e| e.to_string())?;
    // B5: o texto das notas é acertado com o `.md` e gravado no banco sob o
    // mesmo lock (o disco vence; conflito não grava e vira evento).
    let graph = notes.owner_save(graph, &note_bases.unwrap_or_default(), &mut |g| {
        state
            .store
            .save_orbit_graph(g, true, None)
            .map_err(|e| e.to_string())
    })?;
    // O que o front manda nunca traz valor de secreta (o run segura o dele).
    let mut stripped = graph.clone();
    orbit::secret::strip(&mut stripped);
    runs.graph_saved(&stripped);
    // Nó apagado leva o rascunho do compositor junto (B2); grupo desfeito
    // passa o dele a um membro (B3).
    app.state::<orbit::compose::Drafts>()
        .retain(before.as_ref().map(|b| &b.value), &graph);
    app.state::<orbit::design::Design>().retain(&graph);
    if let Some(before) = before {
        for node in orbit::browser::removed_browsers(&before.value, &graph) {
            views.forget(&app, &browser_key(graph.id.clone(), node));
        }
        forget_secrets_off_main(before.value, Some(stripped));
    }
    Ok(())
}

/// Secreta destrancada, removida ou do grafo apagado sai do Keychain. Fora
/// da main thread: o Keychain pode abrir o diálogo de acesso do macOS.
fn forget_secrets_off_main(before: orbit::Graph, after: Option<orbit::Graph>) {
    if before.secrets.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        orbit::secret::forget_removed(&orbit::secret::Keychain, &before, after.as_ref());
    });
}

/// O Keychain existe neste sistema (só macOS por enquanto). Sem ele o cadeado
/// das variáveis fica desligado, com aviso.
#[tauri::command]
fn orbit_secrets_supported() -> bool {
    orbit::secret::SUPPORTED
}

/// Guarda o valor de uma variável secreta no Keychain. O valor só entra:
/// nunca vai ao banco nem volta ao front por aqui. O Terminal aberto do
/// grafo fica sabendo que ela mudou (só o nome chega ao front).
#[tauri::command]
async fn orbit_secret_set(
    app: AppHandle,
    graph_id: String,
    name: String,
    value: String,
) -> Result<(), String> {
    off_main(app, move |app, _state| {
        orbit::secret::set(&orbit::secret::Keychain, &graph_id, &name, &value)?;
        // O Terminal aberto compara pela impressão: "↻ variáveis" (O2).
        app.state::<orbit::run::SharedRuns>()
            .secret_changed(&graph_id, &name, &value);
        Ok(())
    })
    .await?
}

/// O valor de uma secreta para o Revelar (o olho, enquanto pressionado). O
/// front mostra e descarta; nada é guardado do lado de lá.
#[tauri::command]
async fn orbit_secret_reveal(
    app: AppHandle,
    graph_id: String,
    name: String,
) -> Result<Option<String>, String> {
    off_main(app, move |_app, _state| {
        orbit::secret::reveal(&orbit::secret::Keychain, &graph_id, &name)
    })
    .await?
}

#[tauri::command]
fn orbit_delete_graph(
    app: AppHandle,
    state: State<'_, AppState>,
    views: State<'_, orbit::browser::BrowserViews>,
    id: String,
) -> Result<(), String> {
    // Com execução aberta recusa; senão as execuções (linha e pasta) saem
    // antes do grafo.
    app.state::<orbit::run::SharedRuns>().forget_graph(&id)?;
    let before = state
        .store
        .get_orbit_graph(&id)
        .map_err(|e| e.to_string())?;
    state
        .store
        .delete_orbit_graph(&id)
        .map_err(|e| e.to_string())?;
    app.state::<orbit::compose::Drafts>().forget_graph(&id);
    app.state::<orbit::design::Design>().forget_graph(&id);
    for node in before
        .as_ref()
        .map(|g| orbit::browser::browsers(&g.value))
        .unwrap_or_default()
    {
        views.forget(&app, &browser_key(id.clone(), node));
    }
    if let Some(before) = before {
        forget_secrets_off_main(before.value, None);
    }
    Ok(())
}

#[tauri::command]
fn orbit_list_integrations(state: State<'_, AppState>) -> Result<Vec<orbit::Integration>, String> {
    state
        .store
        .list_orbit_integrations()
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn orbit_save_integration(
    state: State<'_, AppState>,
    runs: State<'_, orbit::run::SharedRuns>,
    integration: orbit::Integration,
) -> Result<(), String> {
    orbit::validate_integration(&integration).map_err(|e| e.to_string())?;
    state
        .store
        .save_orbit_integration(&integration, true, None)
        .map_err(|e| e.to_string())?;
    runs.integration_saved(&integration);
    Ok(())
}

#[tauri::command]
fn orbit_delete_integration(state: State<'_, AppState>, id: String) -> Result<(), String> {
    // Integração em uso não sai: o grafo dela deixaria de validar no ▶.
    let graphs = state.store.list_orbit_graphs().map_err(|e| e.to_string())?;
    let users = orbit::graphs_using_integration(&graphs, &id);
    if !users.is_empty() {
        return Err(format!(
            "em uso no grafo {}: tire o nó antes de apagar",
            users
                .iter()
                .map(|n| format!("\"{n}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    // O molde também: aplicado, o grafo não validaria.
    let templates = state
        .store
        .list_orbit_templates()
        .map_err(|e| e.to_string())?;
    let users: Vec<&str> = templates
        .iter()
        .filter(|t| t.uses_integration(&id))
        .map(|t| t.name.as_str())
        .collect();
    if !users.is_empty() {
        return Err(format!(
            "em uso no molde {}: apague o molde antes",
            users
                .iter()
                .map(|n| format!("\"{n}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    state
        .store
        .delete_orbit_integration(&id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn orbit_list_roles(state: State<'_, AppState>) -> Result<Vec<orbit::Role>, String> {
    state.store.list_orbit_roles().map_err(|e| e.to_string())
}

/// Grava o papel na biblioteca desta máquina (o nome é a chave). Instruções
/// que mudaram marcam "↻ para aplicar" nos agentes rodando com esse papel.
#[tauri::command]
fn orbit_save_role(
    state: State<'_, AppState>,
    runs: State<'_, orbit::run::SharedRuns>,
    role: orbit::Role,
) -> Result<(), String> {
    orbit::validate_role(&role).map_err(|e| e.to_string())?;
    let before = state
        .store
        .get_orbit_role(&role.name)
        .map_err(|e| e.to_string())?;
    state
        .store
        .save_orbit_role(&role, None)
        .map_err(|e| e.to_string())?;
    if before.as_ref() != Some(&role) {
        runs.role_saved(&role.name);
    }
    Ok(())
}

/// Apagar deixa o nome como rótulo nos nós que o usavam.
#[tauri::command]
fn orbit_delete_role(state: State<'_, AppState>, name: String) -> Result<(), String> {
    state
        .store
        .delete_orbit_role(&name)
        .map_err(|e| e.to_string())
}

/// Renomear leva junto os nós de todos os grafos desta máquina (e dos runs
/// abertos, sem marcar nada). Recusa nome que já existe.
#[tauri::command]
fn orbit_rename_role(
    app: AppHandle,
    state: State<'_, AppState>,
    runs: State<'_, orbit::run::SharedRuns>,
    from: String,
    to: String,
) -> Result<(), String> {
    let to = to.trim().to_string();
    if to == from {
        return Ok(());
    }
    orbit::validate_role(&orbit::Role {
        name: to.clone(),
        instructions: String::new(),
    })
    .map_err(|e| e.to_string())?;
    if state
        .store
        .get_orbit_role(&to)
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Err(format!("já existe um papel chamado \"{to}\""));
    }
    state
        .store
        .rename_orbit_role(&from, &to)
        .map_err(|e| e.to_string())?;
    let graphs = state.store.list_orbit_graphs().map_err(|e| e.to_string())?;
    for mut graph in graphs {
        if orbit::rename_role_in(&mut graph, &from, &to) == 0 {
            continue;
        }
        let consented = state
            .store
            .get_orbit_graph(&graph.id)
            .map_err(|e| e.to_string())?
            .is_none_or(|s| s.consented);
        state
            .store
            .save_orbit_graph(&graph, consented, None)
            .map_err(|e| e.to_string())?;
    }
    // E os moldes guardados: aplicados, os agentes seguem com o papel.
    let templates = state
        .store
        .list_orbit_templates()
        .map_err(|e| e.to_string())?;
    for mut template in templates {
        if template.rename_role(&from, &to) > 0 {
            state
                .store
                .save_orbit_template(&template)
                .map_err(|e| e.to_string())?;
            let _ = app.emit(orbit::template::EVENT_TEMPLATES_CHANGED, ());
        }
    }
    runs.role_renamed(&from, &to);
    Ok(())
}

#[tauri::command]
fn orbit_list_templates(
    state: State<'_, AppState>,
) -> Result<Vec<orbit::template::Template>, String> {
    state
        .store
        .list_orbit_templates()
        .map_err(|e| e.to_string())
}

/// Guarda os nós `node_ids` do grafo como molde, com as ligações entre eles.
/// O core lê o grafo do banco: o front grava o que está no debounce antes.
/// Pasta vira relativa à do grafo; pasta fora dela recusa.
#[tauri::command]
fn orbit_save_template(
    app: AppHandle,
    state: State<'_, AppState>,
    graph_id: String,
    node_ids: Vec<String>,
    name: String,
) -> Result<orbit::template::Template, String> {
    let stored = state
        .store
        .get_orbit_graph(&graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?;
    // Conteúdo importado sem consentimento não vira molde: aplicado, rodaria.
    if !stored.consented {
        return Err(orbit::template::TemplateError::NotConsented.to_string());
    }
    let integrations = state
        .store
        .list_orbit_integrations()
        .map_err(|e| e.to_string())?;
    let roles = state.store.list_orbit_roles().map_err(|e| e.to_string())?;
    let templates = state
        .store
        .list_orbit_templates()
        .map_err(|e| e.to_string())?;
    orbit::template::check_name_free(&templates, &name, None).map_err(|e| e.to_string())?;
    let template = orbit::template::from_selection(
        &stored.value,
        &integrations,
        &roles,
        &node_ids,
        uuid::Uuid::new_v4().to_string(),
        &name,
    )
    .map_err(|e| e.to_string())?;
    state
        .store
        .save_orbit_template(&template)
        .map_err(|e| e.to_string())?;
    let _ = app.emit(orbit::template::EVENT_TEMPLATES_CHANGED, ());
    Ok(template)
}

#[tauri::command]
fn orbit_rename_template(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    name: String,
) -> Result<(), String> {
    orbit::template::validate_name(&name).map_err(|e| e.to_string())?;
    let mut template = state
        .store
        .get_orbit_template(&id)
        .map_err(|e| e.to_string())?
        .ok_or("molde não encontrado")?;
    let templates = state
        .store
        .list_orbit_templates()
        .map_err(|e| e.to_string())?;
    orbit::template::check_name_free(&templates, &name, Some(&id)).map_err(|e| e.to_string())?;
    template.name = name.trim().to_string();
    state
        .store
        .save_orbit_template(&template)
        .map_err(|e| e.to_string())?;
    let _ = app.emit(orbit::template::EVENT_TEMPLATES_CHANGED, ());
    Ok(())
}

#[tauri::command]
fn orbit_delete_template(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    state
        .store
        .delete_orbit_template(&id)
        .map_err(|e| e.to_string())?;
    let _ = app.emit(orbit::template::EVENT_TEMPLATES_CHANGED, ());
    Ok(())
}

/// O que `orbit_apply_template` devolve: o grafo gravado (a tela o adota),
/// os ids dos nós novos (ficam selecionados) e o que mudou nas variáveis
/// (o aviso e o ⌘Z).
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct OrbitTemplateApplied {
    graph: orbit::Graph,
    node_ids: Vec<String>,
    variables: orbit::template::AppliedVariables,
}

/// Aplica o molde no grafo com o canto de cima à esquerda em `at`: nós e
/// ligações com ids novos, pasta sob a do grafo. Valida e grava; devolve o
/// grafo novo, os nós novos e as variáveis. O front grava o que está no
/// debounce antes.
#[tauri::command]
fn orbit_apply_template(
    app: AppHandle,
    state: State<'_, AppState>,
    runs: State<'_, orbit::run::SharedRuns>,
    graph_id: String,
    template_id: String,
    at: orbit::Position,
) -> Result<OrbitTemplateApplied, String> {
    let template = state
        .store
        .get_orbit_template(&template_id)
        .map_err(|e| e.to_string())?
        .ok_or("molde não encontrado")?;
    let stored = state
        .store
        .get_orbit_graph(&graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?;
    let before = stored.value.clone();
    let mut graph = stored.value;
    let applied = orbit::template::apply(&template, &mut graph, at, || {
        uuid::Uuid::new_v4().to_string()
    })
    .map_err(|e| e.to_string())?;
    let integrations = state
        .store
        .list_orbit_integrations()
        .map_err(|e| e.to_string())?;
    orbit::validate_graph(&graph, &integrations).map_err(|e| e.to_string())?;
    // A nota nova do molde grava o próprio `.md` na pasta deste grafo.
    app.state::<orbit::note_file::SharedNoteFiles>().core_save(
        Some(&before),
        &mut graph,
        stored.consented,
        &mut |g| {
            state
                .store
                .save_orbit_graph(g, stored.consented, None)
                .map_err(|e| e.to_string())
        },
    )?;
    runs.graph_saved(&graph);
    Ok(OrbitTemplateApplied {
        graph,
        node_ids: applied.node_ids,
        variables: applied.variables,
    })
}

/// O que o dono faz num grupo (B3): agrupar a seleção, renomear, pôr e
/// tirar membro, reordenar e desagrupar ([`orbit::group::GroupOp`]). O core
/// aplica no grafo gravado, valida e grava; devolve o grafo novo. O front
/// grava o que está no debounce antes e adota o grafo devolvido, como no
/// molde.
#[tauri::command]
fn orbit_group_edit(
    app: AppHandle,
    state: State<'_, AppState>,
    runs: State<'_, orbit::run::SharedRuns>,
    graph_id: String,
    op: orbit::group::GroupOp,
) -> Result<orbit::Graph, String> {
    let stored = state
        .store
        .get_orbit_graph(&graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?;
    let before = stored.value.clone();
    let mut graph = stored.value;
    orbit::group::apply(&mut graph, op, || uuid::Uuid::new_v4().to_string())
        .map_err(|e| e.to_string())?;
    let integrations = state
        .store
        .list_orbit_integrations()
        .map_err(|e| e.to_string())?;
    orbit::validate_graph(&graph, &integrations).map_err(|e| e.to_string())?;
    app.state::<orbit::note_file::SharedNoteFiles>().core_save(
        Some(&before),
        &mut graph,
        stored.consented,
        &mut |g| {
            state
                .store
                .save_orbit_graph(g, stored.consented, None)
                .map_err(|e| e.to_string())
        },
    )?;
    let mut stripped = graph.clone();
    orbit::secret::strip(&mut stripped);
    runs.graph_saved(&stripped);
    app.state::<orbit::compose::Drafts>()
        .retain(Some(&before), &graph);
    app.state::<orbit::design::Design>().retain(&graph);
    Ok(graph)
}

/// ▶ Executar. Recusa no core grafo importado e não confirmado, e revalida o
/// grafo antes de rodar — o banco não é prova de que ele ainda é válido.
/// Fora da main thread: parar o run anterior e gravar o novo não seguram a
/// tela; os nós sobem depois, em outra thread (ver `Runs::start`).
#[tauri::command]
async fn orbit_run_start(app: AppHandle, graph_id: String) -> Result<String, String> {
    // D6 fatia 3: antes do boot religar os runs do Orbit (`Runs::restore`),
    // o ▶ não via o run que ia voltar e subia um segundo agente ao lado.
    if !wait_for_boot(Arc::clone(&app.state::<AppState>().boot)).await {
        return Err(BOOT_NOT_READY.into());
    }
    off_main(app, move |app, state| {
        let stored = state
            .store
            .get_orbit_graph(&graph_id)
            .map_err(|e| e.to_string())?
            .ok_or("grafo não encontrado")?;
        let mut graph = orbit::run::startable(stored)?;
        let integrations = state
            .store
            .list_orbit_integrations()
            .map_err(|e| e.to_string())?;
        orbit::validate_graph(&graph, &integrations).map_err(|e| e.to_string())?;
        // O valor das secretas só em memória, para este run.
        orbit::secret::fill(&mut graph, &orbit::secret::Keychain)?;
        let runs = app.state::<orbit::run::SharedRuns>();
        Ok(runs.start(graph, integrations)?.id)
    })
    .await?
}

/// Abre o nó Terminal (sem ▶): uma sessão ao vivo do grafo com o shell do
/// dono na pasta do nó. Nunca no boot nem ao carregar o grafo — só por este
/// pedido do dono. Mesmas barreiras do ▶: grafo consentido e válido.
#[tauri::command]
async fn orbit_terminal_open(
    app: AppHandle,
    graph_id: String,
    node_id: String,
) -> Result<orbit::run::Run, String> {
    // Ver `orbit_run_start`: só depois do boot religar os runs.
    if !wait_for_boot(Arc::clone(&app.state::<AppState>().boot)).await {
        return Err(BOOT_NOT_READY.into());
    }
    off_main(app, move |app, state| {
        let stored = state
            .store
            .get_orbit_graph(&graph_id)
            .map_err(|e| e.to_string())?
            .ok_or("grafo não encontrado")?;
        let mut graph = orbit::run::startable(stored)?;
        let integrations = state
            .store
            .list_orbit_integrations()
            .map_err(|e| e.to_string())?;
        orbit::validate_graph(&graph, &integrations).map_err(|e| e.to_string())?;
        orbit::secret::fill(&mut graph, &orbit::secret::Keychain)?;
        app.state::<orbit::run::SharedRuns>()
            .open_terminal(graph, &node_id)
    })
    .await?
}

/// Os agentes do Orbit que rodavam quando o app fechou (A6): o aviso do
/// "Retomar". Nada retoma sem o clique do dono.
#[tauri::command]
fn orbit_interrupted(app: AppHandle) -> Vec<orbit::resume::Interrupted> {
    app.state::<orbit::run::SharedRuns>().interrupted()
}

/// O grafo de um agente do aviso, pelas mesmas barreiras do ▶ e do Abrir
/// (consentido, válido, segredos do chaveiro). `Ok(None)`: o grafo foi apagado.
fn orbit_resume_graph(state: &AppState, graph_id: &str) -> Result<Option<orbit::Graph>, String> {
    let Some(stored) = state
        .store
        .get_orbit_graph(graph_id)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let mut graph = orbit::run::startable(stored)?;
    let integrations = state
        .store
        .list_orbit_integrations()
        .map_err(|e| e.to_string())?;
    orbit::validate_graph(&graph, &integrations).map_err(|e| e.to_string())?;
    orbit::secret::fill(&mut graph, &orbit::secret::Keychain)?;
    Ok(Some(graph))
}

/// "Retomar" de um agente do aviso: `claude --resume`/`codex resume` na pasta
/// em que ele rodava, como nó do grafo.
#[tauri::command]
async fn orbit_interrupted_resume(
    app: AppHandle,
    run_id: String,
    node_id: String,
) -> Result<orbit::run::Run, String> {
    // Ver `orbit_run_start`: só depois do boot religar os runs.
    if !wait_for_boot(Arc::clone(&app.state::<AppState>().boot)).await {
        return Err(BOOT_NOT_READY.into());
    }
    off_main(app, move |app, state| {
        app.state::<orbit::run::SharedRuns>()
            .resume_interrupted(&run_id, &node_id, &|g| orbit_resume_graph(&state, g))
    })
    .await?
}

/// "Retomar todos" do aviso (um clique do dono): o core retoma cada agente
/// da lista e devolve o resultado de cada um; o que falha não segura os outros.
#[tauri::command]
async fn orbit_interrupted_resume_all(
    app: AppHandle,
) -> Result<Vec<orbit::resume::ResumeOutcome>, String> {
    // Ver `orbit_run_start`: só depois do boot religar os runs.
    if !wait_for_boot(Arc::clone(&app.state::<AppState>().boot)).await {
        return Err(BOOT_NOT_READY.into());
    }
    off_main(app, move |app, state| {
        app.state::<orbit::run::SharedRuns>()
            .resume_all_interrupted(&|g| orbit_resume_graph(&state, g))
    })
    .await
}

/// "Dispensar" o aviso do "Retomar": a lista some e nada retoma.
#[tauri::command]
fn orbit_interrupted_dismiss(app: AppHandle) {
    app.state::<orbit::run::SharedRuns>().dismiss_interrupted();
}

/// Fecha o nó Terminal (⋯ → Fechar): mata o process group do shell e fecha a
/// sessão ao vivo dele, parando os nós criados nela (salvo os mantidos).
#[tauri::command]
async fn orbit_terminal_close(
    app: AppHandle,
    graph_id: String,
    node_id: String,
) -> Result<(), String> {
    off_main(app, move |app, _state| {
        app.state::<orbit::run::SharedRuns>()
            .close_terminal(&graph_id, &node_id)
    })
    .await?
}

/// O ▶ num nó de integração manual: ele roda assim que as entradas chegarem.
#[tauri::command]
fn orbit_run_node(
    runs: State<'_, orbit::run::SharedRuns>,
    run_id: String,
    node_id: String,
) -> Result<(), String> {
    runs.run_node(&run_id, &node_id)
}

/// B2: o rascunho do compositor para o nó (vazio se não há). Só em memória.
#[tauri::command]
fn orbit_draft_get(
    drafts: State<'_, orbit::compose::Drafts>,
    graph_id: String,
    node_id: String,
) -> orbit::compose::Draft {
    drafts.get(&graph_id, &node_id)
}

/// Guarda o rascunho do nó e devolve os nós do grafo com rascunho (a pílula
/// "rascunho" no cabeçalho deles).
#[tauri::command]
fn orbit_draft_set(
    drafts: State<'_, orbit::compose::Drafts>,
    design: State<'_, orbit::design::Design>,
    graph_id: String,
    node_id: String,
    draft: orbit::compose::Draft,
) -> Result<Vec<String>, String> {
    design.set_draft(&drafts, &graph_id, &node_id, draft)
}

/// O recorte que o rascunho anexa (B7), conferido: existe em memória e é
/// deste grafo.
fn draft_clip(
    design: &orbit::design::Design,
    graph_id: &str,
    draft: &orbit::compose::Draft,
) -> Result<Option<orbit::design::Clip>, String> {
    let Some(id) = &draft.clip else {
        return Ok(None);
    };
    match design.clip(id) {
        Some(c) if c.graph == graph_id => Ok(Some(c)),
        _ => Err(orbit::design::CLIP_GONE.into()),
    }
}

#[tauri::command]
fn orbit_drafts(drafts: State<'_, orbit::compose::Drafts>, graph_id: String) -> Vec<String> {
    drafts.nodes(&graph_id)
}

/// O que o `@` do compositor lista fora dos nós: os `.md` sem nó no canvas e
/// os arquivos da pasta do grafo (a busca do input rico, sem a pasta das
/// notas). Grafo sem pasta ou fora de repositório: listas vazias.
#[tauri::command]
async fn orbit_compose_files(
    app: AppHandle,
    graph_id: String,
    query: String,
    limit: Option<usize>,
) -> Result<orbit::compose::ComposeFiles, String> {
    off_main(app, move |app, state| {
        let Some(stored) = state
            .store
            .get_orbit_graph(&graph_id)
            .map_err(|e| e.to_string())?
        else {
            return Ok(orbit::compose::ComposeFiles::default());
        };
        let notes = app.state::<orbit::note_file::SharedNoteFiles>();
        let orphans = notes.orphans(&stored);
        let dir = &stored.value.dir;
        let files = if dir.is_empty() || !stored.consented {
            Vec::new()
        } else {
            let rel = notes.rel();
            let limit = limit.unwrap_or(20).min(200);
            // Grafo numa subpasta: a busca é do repositório inteiro, e o que
            // fica fora da pasta do grafo sai no filtro — pede com folga.
            state
                .worktree_files
                .files_for(std::path::Path::new(dir), &query, limit + 400)
                .unwrap_or_default()
                .into_iter()
                .filter(|f| orbit::compose::listed_file(f, &rel))
                .take(limit)
                .collect()
        };
        Ok(orbit::compose::ComposeFiles { orphans, files })
    })
    .await?
}

/// Resolve o que cada menção leva, pelo core: caminho relativo à pasta do
/// agente (a do grafo no caso comum), o último turno do @nó Agente, a tela
/// do @Terminal, o texto da nota só no TYBA. É a mesma conta do envio e da
/// linha "chega ao…".
fn compose_resolve(
    app: &AppHandle,
    state: &AppState,
    graph: &orbit::Graph,
    node: &orbit::Node,
    mentions: Vec<orbit::compose::Mention>,
) -> Result<Vec<(orbit::compose::Mention, orbit::compose::Resolved)>, String> {
    use orbit::compose::{BlockKind, Mention, Resolved};
    let runs = app.state::<orbit::run::SharedRuns>();
    let notes = app.state::<orbit::note_file::SharedNoteFiles>();
    let graph_dir = std::path::Path::new(&graph.dir);
    let agent_dir = std::path::Path::new(graph.node_dir(node));
    let at = |rel: &str| -> Result<Resolved, String> {
        let rel = orbit::compose::safe_rel(rel)?;
        Ok(Resolved::Path(rich_input::rel_path(
            &graph_dir.join(rel),
            agent_dir,
        )))
    };
    let mut resolved = Vec::with_capacity(mentions.len());
    for m in mentions {
        let r = match &m {
            Mention::File { path, .. } => at(path)?,
            Mention::Note {
                node_id: None,
                path: Some(path),
                ..
            } => at(path)?,
            Mention::Note {
                node_id: Some(id), ..
            } => match notes.path(&graph.id, &graph.dir, id) {
                Some(abs) => Resolved::Path(rich_input::rel_path(&abs, agent_dir)),
                None => match graph.nodes.iter().find(|n| &n.id == id).map(|n| &n.kind) {
                    Some(orbit::NodeKind::Note { markdown, .. }) if !markdown.trim().is_empty() => {
                        Resolved::Block {
                            what: BlockKind::Note,
                            body: markdown.clone(),
                        }
                    }
                    _ => Resolved::Name,
                },
            },
            Mention::Note { .. } => Resolved::Name,
            Mention::Node { node_id: id, .. } => {
                match graph.nodes.iter().find(|n| &n.id == id).map(|n| &n.kind) {
                    Some(orbit::NodeKind::Agent { .. }) => {
                        runs.last_turn(&graph.id, id)
                            .map_or(Resolved::Name, |body| Resolved::Block {
                                what: BlockKind::Turn,
                                body,
                            })
                    }
                    Some(orbit::NodeKind::Terminal { .. }) => runs
                        .live_session(&graph.id, id)
                        .and_then(|s| s.parse::<SessionId>().ok())
                        .and_then(|s| state.pty_pool.screen_lines(s, orbit::compose::SCREEN_LINES))
                        .map(|lines| lines.join("\n"))
                        .filter(|t| !t.trim().is_empty())
                        .map_or(Resolved::Name, |body| Resolved::Block {
                            what: BlockKind::Screen,
                            body,
                        }),
                    _ => Resolved::Name,
                }
            }
        };
        resolved.push((m, r));
    }
    Ok(resolved)
}

/// O grafo gravado e o nó Agente destino do compositor.
fn compose_target(
    state: &AppState,
    graph_id: &str,
    node_id: &str,
) -> Result<(orbit::Graph, orbit::Node), String> {
    let graph = state
        .store
        .get_orbit_graph(graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?
        .value;
    let node = graph
        .nodes
        .iter()
        .find(|n| n.id == node_id)
        .cloned()
        .ok_or("o nó não existe mais no grafo")?;
    if !matches!(node.kind, orbit::NodeKind::Agent { .. }) {
        return Err("o compositor só escreve para nó Agente".into());
    }
    Ok((graph, node))
}

/// A linha "chega ao…" do compositor (C3): o que o core levaria agora com as
/// menções do rascunho, pela mesma resolução do envio.
#[tauri::command]
async fn orbit_compose_goes(
    app: AppHandle,
    graph_id: String,
    node_id: String,
    draft: orbit::compose::Draft,
) -> Result<orbit::compose::Goes, String> {
    off_main(app, move |app, state| {
        orbit::compose::check(&draft)?;
        let (graph, node) = compose_target(&state, &graph_id, &node_id)?;
        let clip = draft_clip(&app.state::<orbit::design::Design>(), &graph_id, &draft)?;
        let mentions = orbit::compose::live_mentions(&draft.text, &draft.mentions);
        let resolved = compose_resolve(app, &state, &graph, &node, mentions)?;
        let mut goes = orbit::compose::goes(&resolved);
        // O mesmo caminho que o envio vai usar; sem pasta, nenhum.
        goes.clip = clip.map(|c| clip_goes(&graph, &node, &c));
        Ok(goes)
    })
    .await?
}

/// ⌘↵ do compositor (B2): monta no core o texto com o que cada menção leva
/// ([`orbit::compose::assemble`]) e o escreve no terminal do agente pelo
/// caminho do input rico do dono (colagem e Enter), contando como tecla do
/// dono (`owner_keys`): a conversa do Orbit não cola por cima. Agente
/// trabalhando recebe já (a fila é a do próprio CLI); esperando o dono
/// (prompt de permissão, pergunta) ou com texto digitado no terminal dele,
/// recusa — o Enter responderia ao pedido ([`orbit::compose::send_refusal`],
/// conferido logo antes de cada escrita). Nunca no nó Terminal: o shell é do
/// dono. O rascunho enviado fica guardado até a escrita dar certo. Devolve os
/// nós do grafo que seguem com rascunho.
#[tauri::command]
async fn orbit_compose_send(
    app: AppHandle,
    graph_id: String,
    node_id: String,
    draft: orbit::compose::Draft,
) -> Result<Vec<String>, String> {
    off_main(app, move |app, state| {
        let drafts = app.state::<orbit::compose::Drafts>();
        // O que vai é o que fica guardado se o envio falhar (tetos inclusos).
        let design = app.state::<orbit::design::Design>();
        design.attach(&graph_id, draft.clip.as_deref(), || {
            drafts.set(&graph_id, &node_id, draft.clone())
        })?;
        let (graph, node) = compose_target(&state, &graph_id, &node_id)?;
        compose_send_node(app, &state, &graph, &node, &draft)?;
        drafts.wrote(&graph_id, &node_id);
        let left = drafts.clear(&graph_id, &node_id);
        design.sweep(|| drafts.clip_ids());
        Ok(left)
    })
    .await?
}

/// O envio protegido do compositor para um nó Agente (B2): monta o texto
/// com o que cada menção leva e cola com Enter, conferindo o estado do
/// agente antes da colagem e antes do Enter. Não mexe no rascunho.
fn compose_send_node(
    app: &AppHandle,
    state: &AppState,
    graph: &orbit::Graph,
    node: &orbit::Node,
    draft: &orbit::compose::Draft,
) -> Result<(), String> {
    let session = app
        .state::<orbit::run::SharedRuns>()
        .live_session(&graph.id, &node.id)
        .ok_or_else(|| format!("{} não está rodando: o rascunho fica guardado", node.title))?;
    let sid: SessionId = session
        .parse()
        .map_err(|_| format!("sessão inválida: {session}"))?;
    let multiline = rich_input_pastes(state, sid)?;
    let mentions = orbit::compose::live_mentions(&draft.text, &draft.mentions);
    let resolved = compose_resolve(app, state, graph, node, mentions)?;
    let design = app.state::<orbit::design::Design>();
    let clip = match draft_clip(&design, &graph.id, draft)? {
        Some(c) => Some(clip_part(state, &design, graph, node, &c)?),
        None => None,
    };
    let text =
        orbit::compose::assemble_with_clip(&draft.text, &resolved, clip.as_ref(), multiline)?;
    // A primeira conferência que passa libera a colagem.
    let pasted = std::cell::Cell::new(false);
    let refusal = || -> Result<(), String> {
        let status = state
            .sessions
            .get(sid)
            .map(|s| s.status)
            .ok_or("o agente não está mais rodando: o rascunho fica guardado")?;
        let pending = state.owner_input.get(&session).pending;
        if let Some(why) = orbit::compose::send_refusal(&status, pending) {
            return Err(why.to_string());
        }
        pasted.set(true);
        Ok(())
    };
    let sent = inject_rich_input_guarded(state, sid, &text, true, &refusal);
    // Colou e não enviou: o texto no terminal conta como do dono, pendente.
    if sent.is_ok() || pasted.get() {
        state
            .owner_input
            .record_rich(&session, sent.is_ok(), approvals::now_ms());
    }
    if sent.is_ok() {
        if let Some(id) = &draft.clip {
            design.mark_sent(id);
        }
    }
    sent
}

/// O que o recorte leva ao nó (a linha "chega ao…"): o caminho que o envio
/// usaria, ou por que vai só o texto (runner que não lê imagem, ou o motivo
/// de [`orbit::design::send_path`]).
fn clip_goes(
    graph: &orbit::Graph,
    node: &orbit::Node,
    clip: &orbit::design::Clip,
) -> orbit::compose::ClipGoes {
    let reads_image = clip_reads_image(node);
    let at = reads_image.then(|| orbit::design::send_path(clip.saved.as_deref(), &graph.dir));
    let (path, blocked) = match at {
        Some(Ok(at)) => (
            Some(rich_input::rel_path(
                &at,
                std::path::Path::new(graph.node_dir(node)),
            )),
            None,
        ),
        Some(Err(why)) => (None, Some(why)),
        None => (None, None),
    };
    orbit::compose::ClipGoes {
        path,
        marks: clip.marks.len(),
        reads_image,
        blocked,
    }
}

/// O runner do nó lê imagem por `@caminho` (B7, [`orbit::design::reads_image`]).
fn clip_reads_image(node: &orbit::Node) -> bool {
    matches!(&node.kind, orbit::NodeKind::Agent { runner, .. } if orbit::design::reads_image(*runner))
}

/// O recorte como vai ao agente (B7): para o runner que lê imagem, o PNG é
/// gravado agora (uma vez por recorte) em `.tyba/recortes` e vai como
/// `@caminho` relativo à pasta do agente; para o outro, só o texto. Grafo
/// importado sem consentimento não grava nem manda nada.
fn clip_part(
    state: &AppState,
    design: &orbit::design::Design,
    graph: &orbit::Graph,
    node: &orbit::Node,
    clip: &orbit::design::Clip,
) -> Result<orbit::compose::ClipPart, String> {
    graph_consented(state, &graph.id)?;
    let image = clip_reads_image(node);
    let at = if image {
        // A régua do `send_path` (a prévia "chega ao…"): já gravado e ainda
        // no disco, reaproveita; senão grava agora.
        let path = match clip.saved.as_ref().filter(|p| p.exists()) {
            Some(p) => p.clone(),
            None => {
                if graph.dir.is_empty() {
                    return Err(orbit::design::NO_GRAPH_DIR.into());
                }
                let p = orbit::design::save_clip(&graph.dir, &clip.png)?;
                design.set_saved(&clip.id, p.clone());
                p
            }
        };
        Some(rich_input::rel_path(
            &path,
            std::path::Path::new(graph.node_dir(node)),
        ))
    } else {
        None
    };
    Ok(orbit::compose::ClipPart {
        at,
        title: clip.browser_title.clone(),
        body: orbit::design::clip_body(clip, image),
    })
}

/// Grafo importado ainda sem consentimento do dono: o Design Mode não lê a
/// página, não grava recorte e não manda nada.
fn graph_consented(state: &AppState, graph_id: &str) -> Result<orbit::Graph, String> {
    let stored = state
        .store
        .get_orbit_graph(graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?;
    if !stored.consented {
        return Err(
            "grafo importado ainda não confirmado: confirme antes de marcar ou mandar".into(),
        );
    }
    Ok(stored.value)
}

/// O aviso C6 do compositor: o texto do dono cita algo sensível, ou o
/// recorte anexado tem algo que a redação pega (página ou notas).
#[tauri::command]
fn orbit_compose_sensitive(
    design: State<'_, orbit::design::Design>,
    graph_id: String,
    draft: orbit::compose::Draft,
) -> bool {
    rich_input::mentions_sensitive(&draft.text)
        || draft_clip(&design, &graph_id, &draft)
            .ok()
            .flatten()
            .is_some_and(|c| c.sensitive)
}

/// O nó Navegador do grafo (título), conferido.
fn design_browser(graph: &orbit::Graph, node_id: &str) -> Result<String, String> {
    graph
        .nodes
        .iter()
        .find(|n| n.id == node_id && matches!(n.kind, orbit::NodeKind::Browser { .. }))
        .map(|n| n.title.clone())
        .ok_or_else(|| "o nó não é um navegador deste grafo".to_string())
}

/// B7, Design Mode: o elemento no ponto (x, y em px CSS da página), lido
/// pelo mundo isolado sem a página ver.
#[tauri::command]
async fn orbit_design_element_at(
    app: AppHandle,
    graph_id: String,
    node_id: String,
    x: f64,
    y: f64,
) -> Result<orbit::design::PageElement, String> {
    off_main(app, move |app, state| {
        let graph = graph_consented(&state, &graph_id)?;
        design_browser(&graph, &node_id)?;
        app.state::<orbit::browser::BrowserViews>().element_at(
            app,
            &browser_key(graph_id, node_id),
            x,
            y,
        )
    })
    .await?
}

/// B7: congela a página para marcar. O PNG volta já com os campos
/// sensíveis cobertos (o cru nunca sai do core).
#[tauri::command]
async fn orbit_design_freeze(
    app: AppHandle,
    graph_id: String,
    node_id: String,
) -> Result<orbit::design::FrozenView, String> {
    off_main(app, move |app, state| {
        let graph = graph_consented(&state, &graph_id)?;
        let title = design_browser(&graph, &node_id)?;
        let ticket = app
            .state::<orbit::design::Design>()
            .freezing(&graph_id, &node_id);
        let (raw, url) = app
            .state::<orbit::browser::BrowserViews>()
            .freeze(app, &browser_key(graph_id.clone(), node_id.clone()))?;
        let frozen =
            orbit::design::freeze(&graph_id, &node_id, &title, &url, raw, approvals::now_ms())?;
        let view = orbit::design::FrozenView::from(&frozen);
        if !app
            .state::<orbit::design::Design>()
            .put_print(frozen, ticket)
        {
            return Err("o modo foi fechado ou congelado de novo: entre no modo de novo".into());
        }
        Ok(view)
    })
    .await?
}

/// B7: sair do modo (as marcas não ficam; o print parado sai da memória).
#[tauri::command]
fn orbit_design_discard(
    design: State<'_, orbit::design::Design>,
    graph_id: String,
    node_id: String,
) {
    design.discard_print(&graph_id, &node_id);
}

/// B7, "Mandar ao agente": desenha as marcas no print parado (coberto) e
/// guarda o recorte em memória; a tela o anexa ao rascunho do destino
/// (`clip` do `orbit_draft_set`). Acima de 8 MB volta `tooBig` (a tela
/// oferece "Só a área das marcas", `onlyMarks`). Pronto, o print sai.
#[tauri::command]
async fn orbit_design_cut(
    app: AppHandle,
    graph_id: String,
    node_id: String,
    print_id: String,
    marks: Vec<orbit::design::Mark>,
    only_marks: bool,
) -> Result<orbit::design::CutOutcome, String> {
    off_main(app, move |app, state| {
        graph_consented(&state, &graph_id)?;
        let design = app.state::<orbit::design::Design>();
        let frozen = design.print(&graph_id, &node_id, &print_id)?;
        match orbit::design::cut(&frozen, &marks, only_marks) {
            Ok(clip) => {
                let info = orbit::design::ClipInfo::from(&clip);
                let drafts = app.state::<orbit::compose::Drafts>();
                design.put_clip(clip, || drafts.clip_ids())?;
                design.discard_print(&graph_id, &node_id);
                Ok(orbit::design::CutOutcome::Ready { clip: info })
            }
            Err(orbit::design::CutError::TooBig(bytes)) => {
                Ok(orbit::design::CutOutcome::TooBig { bytes, only_marks })
            }
            Err(orbit::design::CutError::Invalid(e)) => Err(e),
        }
    })
    .await?
}

/// B7, decisão 7: o destino padrão do recorte (quem controla o navegador,
/// senão o último a quem o dono escreveu); `None`: a tela abre o Para.
#[tauri::command]
fn orbit_design_target(
    state: State<'_, AppState>,
    drafts: State<'_, orbit::compose::Drafts>,
    views: State<'_, orbit::browser::BrowserViews>,
    graph_id: String,
    node_id: String,
) -> Result<Option<String>, String> {
    let used_by = views.used_by(&browser_key(graph_id.clone(), node_id.clone()));
    let graph = state
        .store
        .get_orbit_graph(&graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?
        .value;
    Ok(orbit::design::default_target(
        &graph,
        &node_id,
        used_by.as_deref(),
        drafts.last_to(&graph_id).as_deref(),
    ))
}

/// O anexo do compositor: o recorte (coberto, com as marcas) e as notas.
#[tauri::command]
fn orbit_clip_info(
    design: State<'_, orbit::design::Design>,
    clip_id: String,
) -> Result<orbit::design::ClipInfo, String> {
    design
        .clip(&clip_id)
        .map(|c| orbit::design::ClipInfo::from(&c))
        .ok_or_else(|| "o recorte não existe mais".to_string())
}

/// O × do anexo no rascunho de `nodeId`: o anexo sai desse rascunho; o
/// recorte só sai da memória se nenhum outro rascunho o tem. Devolve os nós
/// do grafo com rascunho.
#[tauri::command]
fn orbit_clip_drop(
    design: State<'_, orbit::design::Design>,
    drafts: State<'_, orbit::compose::Drafts>,
    graph_id: String,
    node_id: String,
    clip_id: String,
) -> Result<Vec<String>, String> {
    design.drop_from_draft(&drafts, &graph_id, &node_id, &clip_id)
}

/// Enviar para o grupo (B3, G5): o mesmo texto e as mesmas menções a cada
/// membro, um por vez, pelo envio protegido do B2 (cada menção resolvida
/// para a pasta daquele membro). Quem espera o dono, tem texto pendente ou
/// não tem sessão fica de fora com o rascunho guardado; a resposta diz
/// "enviado para N de M" e o motivo de cada um que ficou.
#[tauri::command]
async fn orbit_compose_send_group(
    app: AppHandle,
    graph_id: String,
    group_id: String,
    draft: orbit::compose::Draft,
) -> Result<orbit::compose::GroupSent, String> {
    off_main(app, move |app, state| {
        let drafts = app.state::<orbit::compose::Drafts>();
        let design = app.state::<orbit::design::Design>();
        design.attach(&graph_id, draft.clip.as_deref(), || {
            drafts.set(&graph_id, &group_id, draft.clone())
        })?;
        let graph = state
            .store
            .get_orbit_graph(&graph_id)
            .map_err(|e| e.to_string())?
            .ok_or("grafo não encontrado")?
            .value;
        let group = graph
            .groups
            .iter()
            .find(|g| g.id == group_id)
            .ok_or("o grupo não existe mais no grafo")?;
        // Só nó Agente, como o `compose_target` do B2.
        let members: Vec<orbit::Node> = group
            .members
            .iter()
            .filter_map(|m| graph.nodes.iter().find(|n| &n.id == m).cloned())
            .filter(|n| matches!(n.kind, orbit::NodeKind::Agent { .. }))
            .collect();
        let sent = orbit::compose::send_to_group(
            &drafts,
            &graph_id,
            &group_id,
            &members,
            &draft,
            |node| compose_send_node(app, &state, &graph, node, &draft),
        )?;
        if !sent.sent.is_empty() {
            drafts.wrote(&graph_id, &group_id);
        }
        design.sweep(|| drafts.clip_ids());
        Ok(sent)
    })
    .await?
}

/// "Testar com a última entrada": roda só o script da integração com o `in/`
/// da última execução daquele nó. Mesmas barreiras do ▶ Executar: grafo e
/// integração consentidos e válidos.
#[tauri::command]
fn orbit_integration_test(
    state: State<'_, AppState>,
    runs: State<'_, orbit::run::SharedRuns>,
    integration_id: String,
    graph_id: String,
    node_id: String,
) -> Result<orbit::run::Run, String> {
    let stored = state
        .store
        .get_orbit_graph(&graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?;
    let graph = orbit::run::startable(stored)?;
    let integration = state
        .store
        .get_orbit_integration(&integration_id)
        .map_err(|e| e.to_string())?
        .ok_or("integração não encontrada")?;
    if !integration.consented {
        return Err(
            "integração importada ainda não confirmada: revise e confirme antes de testar".into(),
        );
    }
    let integrations = state
        .store
        .list_orbit_integrations()
        .map_err(|e| e.to_string())?;
    orbit::validate_graph(&graph, &integrations).map_err(|e| e.to_string())?;
    orbit::validate_integration(&integration.value).map_err(|e| e.to_string())?;
    runs.test_integration(graph, integration.value, &node_id)
}

/// "↻ o que falhou" do grupo (B3, G6): roda de novo só os membros que
/// falharam no run aberto (o parado com ■ fica), cada um numa tentativa
/// nova; o destino que esperava o grupo volta a aguardar. Devolve quem
/// subiu e quem não, com o motivo. Fora da main thread, como o ↻ do nó.
#[tauri::command]
async fn orbit_run_rerun_group(
    app: AppHandle,
    run_id: String,
    group_id: String,
) -> Result<orbit::run::GroupRerun, String> {
    off_main(app, move |app, _state| {
        app.state::<orbit::run::SharedRuns>()
            .rerun_failed_members(&run_id, &group_id)
    })
    .await?
}

#[tauri::command]
fn orbit_run_stop(runs: State<'_, orbit::run::SharedRuns>, run_id: String) -> Result<(), String> {
    runs.stop(&run_id)
}

/// Apagar um nó rodando: o core para só ele (e o agente vivo depois do
/// turno) antes de o front tirá-lo do grafo.
#[tauri::command]
fn orbit_run_stop_node(
    runs: State<'_, orbit::run::SharedRuns>,
    run_id: String,
    node_id: String,
) -> Result<(), String> {
    runs.stop_one(&run_id, &node_id)
}

/// Apagar no canvas um nó criado por agente: o core o marca descartado,
/// registra "você apagou" (o agente que o criou fica sabendo) e o para se
/// ainda vive.
#[tauri::command]
fn orbit_run_discard_node(
    runs: State<'_, orbit::run::SharedRuns>,
    run_id: String,
    node_id: String,
) -> Result<(), String> {
    runs.discard_created(&run_id, &node_id)
}

/// ↻ do nó: reiniciar o que roda ou rodar de novo o que terminou, falhou ou
/// parou, sem ■ Parar tudo. Só com a execução aberta (rodando ou assentada).
/// Fora da main thread: matar a sessão velha e subir a nova (git, PTY,
/// agente) não seguram a tela.
#[tauri::command]
async fn orbit_run_restart_node(
    app: AppHandle,
    run_id: String,
    node_id: String,
) -> Result<(), String> {
    off_main(app, move |app, _state| {
        app.state::<orbit::run::SharedRuns>()
            .restart_node(&run_id, &node_id)
    })
    .await?
}

/// "Manter no grafo": os nós que o orquestrador criou no run (ativo,
/// terminado, parado ou do histórico) entram no grafo salvo como nós normais —
/// só `node_id` (o "Manter" do nó) ou todos os do `orchestrator` (o "Manter
/// tudo" do ⋯ dele). O front grava o
/// que está no debounce antes; o grafo resultante passa pela mesma validação
/// do salvar e volta para a tela.
#[tauri::command]
fn orbit_keep_created(
    state: State<'_, AppState>,
    runs: State<'_, orbit::run::SharedRuns>,
    notes: State<'_, orbit::note_file::SharedNoteFiles>,
    run_id: String,
    node_id: Option<String>,
    orchestrator: Option<String>,
) -> Result<orbit::Graph, String> {
    let run = runs.get(&run_id).ok_or("execução não encontrada")?;
    let created = orbit::orchestrator::pick_to_keep(
        runs.created_to_keep(&run_id)?,
        node_id.as_deref(),
        orchestrator.as_deref(),
    )?;
    let graph_id = run.graph_id;
    let mut graph = state
        .store
        .get_orbit_graph(&graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?
        .value;
    let before = graph.clone();
    orbit::orchestrator::merge_kept(&mut graph, &created, &run.created);
    let integrations = state
        .store
        .list_orbit_integrations()
        .map_err(|e| e.to_string())?;
    orbit::validate_graph(&graph, &integrations).map_err(|e| e.to_string())?;
    notes.core_save(Some(&before), &mut graph, true, &mut |g| {
        state
            .store
            .save_orbit_graph(g, true, None)
            .map_err(|e| e.to_string())
    })?;
    let ids: Vec<String> = created.into_iter().map(|c| c.node.id).collect();
    runs.mark_kept(&run_id, &ids);
    Ok(graph)
}

#[tauri::command]
fn orbit_run_get(
    runs: State<'_, orbit::run::SharedRuns>,
    run_id: String,
) -> Result<Option<orbit::run::Run>, String> {
    Ok(runs.get(&run_id))
}

/// O fim do log de um nó do run (sem cor, redigido): o card do processo que
/// já terminou mostra isto no lugar do terminal.
#[tauri::command]
fn orbit_node_log(
    runs: State<'_, orbit::run::SharedRuns>,
    run_id: String,
    node_id: String,
    lines: usize,
) -> Result<Vec<String>, String> {
    runs.node_log(&run_id, &node_id, lines)
}

/// "Ver log inteiro" do nó: o log gravado pelo core, sem cor e redigido.
#[tauri::command]
fn orbit_node_log_whole(
    runs: State<'_, orbit::run::SharedRuns>,
    run_id: String,
    node_id: String,
) -> Result<orbit::run::WholeLog, String> {
    runs.node_log_whole(&run_id, &node_id)
}

#[tauri::command]
fn orbit_runs_list(
    runs: State<'_, orbit::run::SharedRuns>,
    graph_id: String,
) -> Vec<orbit::run::Run> {
    runs.list(&graph_id)
}

/// Log ao vivo do contêiner no nó de serviço: liga (ou reaproveita) o
/// seguidor do Orbit e devolve o que já foi lido. As linhas novas chegam em
/// lote por `orbit-logs://<id>`.
#[tauri::command]
async fn orbit_service_logs_start(
    app: AppHandle,
    container_id: String,
) -> Result<docker::logs::LogsSnapshot, String> {
    docker_blocking(move || orbit::service::start_logs(&app, &container_id)).await?
}

/// Estado vivo do serviço no card (no ar / caiu / parado) e se "Subir"
/// vale. Só lê: o card chama de tempos em tempos.
#[tauri::command]
async fn orbit_service_probe(
    app: AppHandle,
    source: orbit::ServiceSource,
) -> Result<orbit::service::ServiceLive, String> {
    docker_blocking(move || orbit::service::probe(&app, &source)).await
}

/// "Subir" do nó de serviço: o alvo sai do grafo salvo (não do front), o
/// contêiner parado sobe e fica registrado para o ⌘Q; o nó que tinha caído
/// no run aberto roda de novo.
#[tauri::command]
async fn orbit_service_start(
    app: AppHandle,
    graph_id: String,
    node_id: String,
) -> Result<orbit::service::ServiceLive, String> {
    off_main(app, move |app, state| {
        let graph = state
            .store
            .get_orbit_graph(&graph_id)
            .map_err(|e| e.to_string())?
            .ok_or("grafo não encontrado")?
            .value;
        let source = graph
            .nodes
            .iter()
            .find_map(|n| match &n.kind {
                orbit::NodeKind::Service { source } if n.id == node_id => Some(source.clone()),
                _ => None,
            })
            .ok_or("nó de serviço não encontrado")?;
        orbit::service::start(app, &source)?;
        app.state::<orbit::run::SharedRuns>()
            .rerun_service(&graph_id, &node_id);
        Ok(orbit::service::probe(app, &source))
    })
    .await?
}

/// Só sobrevive o seguidor de contêiner que algum nó de serviço do canvas
/// mostra; o canvas fechado manda a lista vazia.
#[tauri::command]
fn orbit_service_logs_retain(
    logs: State<'_, orbit::service::ServiceLogs>,
    container_ids: Vec<String>,
) {
    logs.0.retain(&container_ids.into_iter().collect());
}

/// Por que cada nome de variável do grafo não vira `$NOME` nos terminais do
/// grafo (`"invalid"`, `"reserved"`), ou `None` quando vira. A regra é a do
/// core ([`orbit::env::env_name_problem`]); o painel só mostra o aviso.
#[tauri::command]
fn orbit_var_env_problems(names: Vec<String>) -> Vec<Option<&'static str>> {
    names
        .iter()
        .map(|n| {
            orbit::env::env_name_problem(n).map(|p| match p {
                orbit::env::EnvNameProblem::Invalid => "invalid",
                orbit::env::EnvNameProblem::Reserved => "reserved",
            })
        })
        .collect()
}

/// Navegador nativo do nó (Fase 5): o nó existe neste sistema? Sem ele, o
/// front segue no iframe.
#[tauri::command]
fn orbit_browser_native() -> bool {
    orbit::browser::NATIVE
}

fn browser_key(graph_id: String, node_id: String) -> orbit::browser::ViewKey {
    orbit::browser::ViewKey {
        graph: graph_id,
        node: node_id,
    }
}

/// Abre `url` no navegador nativo do nó. A regra é a do core
/// (`orbit::browser::policy`): só local; `file://` só `.html` dentro da
/// pasta do workspace ou de um nó ligado ao navegador. `async`: a regra
/// confere o disco (`canonicalize`); a view nativa vai para a main thread
/// pelo `run_on_main_thread`.
#[tauri::command]
async fn orbit_browser_navigate(
    app: AppHandle,
    graph_id: String,
    node_id: String,
    url: String,
) -> Result<(), String> {
    off_main(app, move |app, state| {
        let roots = state
            .store
            .get_orbit_graph(&graph_id)
            .map_err(|e| e.to_string())?
            .map(|g| orbit::browser::file_roots(&g.value, &node_id))
            .unwrap_or_default();
        app.state::<orbit::browser::BrowserViews>().navigate(
            app,
            &browser_key(graph_id, node_id),
            &url,
            &roots,
        )
    })
    .await?
}

/// "Apagar dados do navegador" no ⋯ do nó: cookies, login e armazenamento
/// do nó saem, e a página carrega de novo sem eles. `async`: o apagar mexe
/// em disco (Windows e Linux) e o navegar de volta também.
#[tauri::command]
async fn orbit_browser_clear_data(app: AppHandle, graph_id: String, node_id: String) {
    let _ = off_main(app, move |app, _| {
        app.state::<orbit::browser::BrowserViews>()
            .clear_data(app, &browser_key(graph_id, node_id));
    })
    .await;
}

/// A intenção de geometria do card: `rect` com o marcador e `clip` com a
/// parte dele à vista, sem nada por cima (sem `clip`, o marcador inteiro),
/// ou `null` para esconder (o card mostra o print).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn orbit_browser_view(
    app: AppHandle,
    views: State<'_, orbit::browser::BrowserViews>,
    graph_id: String,
    node_id: String,
    rect: Option<orbit::browser::ViewRect>,
    clip: Option<orbit::browser::ViewRect>,
    zoom: f64,
    center: Option<(f64, f64)>,
) {
    views.set_view(
        &app,
        &browser_key(graph_id, node_id),
        rect,
        clip,
        zoom,
        center,
    );
}

#[tauri::command]
fn orbit_browser_back(
    app: AppHandle,
    views: State<'_, orbit::browser::BrowserViews>,
    graph_id: String,
    node_id: String,
) {
    views.back(&app, &browser_key(graph_id, node_id));
}

#[tauri::command]
fn orbit_browser_reload(
    app: AppHandle,
    views: State<'_, orbit::browser::BrowserViews>,
    graph_id: String,
    node_id: String,
) {
    views.reload(&app, &browser_key(graph_id, node_id));
}

/// O estado atual de um navegador (o card remontado não perde o que já
/// passou pelo evento).
#[tauri::command]
fn orbit_browser_state(
    views: State<'_, orbit::browser::BrowserViews>,
    graph_id: String,
    node_id: String,
) -> Option<orbit::browser::BrowserState> {
    views.state(&browser_key(graph_id, node_id))
}

/// A prévia do card: o último print da página (JPEG em base64).
#[tauri::command]
fn orbit_browser_preview(
    views: State<'_, orbit::browser::BrowserViews>,
    graph_id: String,
    node_id: String,
) -> Option<String> {
    views.preview(&browser_key(graph_id, node_id))
}

/// Só sobrevivem os navegadores que o canvas mostra; o Orbit fechado manda
/// a lista vazia e toda view nativa é destruída.
#[tauri::command]
fn orbit_browser_retain(
    app: AppHandle,
    views: State<'_, orbit::browser::BrowserViews>,
    graph_id: String,
    node_ids: Vec<String>,
) {
    views.retain(&app, &graph_id, &node_ids);
}

/// Grava o `.tyba-orbit.toml` com o grafo e as integrações que ele usa.
/// Devolve as variáveis zeradas e os campos com segredo literal, para avisar.
#[tauri::command]
fn orbit_export(
    state: State<'_, AppState>,
    graph_id: String,
    path: String,
) -> Result<orbit::export::ExportReport, String> {
    let graph = state
        .store
        .get_orbit_graph(&graph_id)
        .map_err(|e| e.to_string())?
        .ok_or("grafo não encontrado")?
        .value;
    let integrations = state
        .store
        .list_orbit_integrations()
        .map_err(|e| e.to_string())?;
    let roles = state.store.list_orbit_roles().map_err(|e| e.to_string())?;
    orbit::export::export_to(std::path::Path::new(&path), &graph, &integrations, &roles)
        .map_err(|e| e.to_string())
}

/// Prévia da importação: lê e valida, devolve tudo que vai rodar e o hash.
/// Não grava nada.
#[tauri::command]
fn orbit_import_preview(
    state: State<'_, AppState>,
    path: String,
) -> Result<orbit::export::ImportPreview, String> {
    let imported =
        orbit::export::read_import(std::path::Path::new(&path)).map_err(|e| e.to_string())?;
    let replaces_graph = state
        .store
        .get_orbit_graph(&imported.graph.id)
        .map_err(|e| e.to_string())?
        .is_some();
    // Mesma regra do Confirmar, numa cópia: a prévia mostra o arquivo como veio.
    let renamed_integrations = orbit::export::resolve_integration_ids(
        &mut imported.clone(),
        |id| local_orbit_integration(&state, id),
        String::new,
    )?
    .renamed;
    let dirs = orbit::export::import_dirs(&imported.graph);
    let role_statuses =
        orbit::export::role_statuses(&imported.roles, |name| local_orbit_role(&state, name))?;
    Ok(orbit::export::ImportPreview {
        imported,
        replaces_graph,
        renamed_integrations,
        dirs,
        role_statuses,
    })
}

fn local_orbit_role(state: &AppState, name: &str) -> Result<Option<orbit::Role>, String> {
    state.store.get_orbit_role(name).map_err(|e| e.to_string())
}

fn local_orbit_integration(
    state: &AppState,
    id: &str,
) -> Result<Option<orbit::Integration>, String> {
    Ok(state
        .store
        .get_orbit_integration(id)
        .map_err(|e| e.to_string())?
        .map(|stored| stored.value))
}

/// Confirmar da importação: relê o arquivo e só grava se o hash for o mesmo
/// que o dono viu na prévia. Grava consentido e com a origem (`imported_hash`).
/// Cada nó roda na pasta que o dono escolheu em `dirs` (id do nó → pasta) ou
/// na do arquivo, se ela existe aqui; pasta inexistente sem escolha recusa.
/// `dir` vira a pasta padrão do grafo. Integração local de mesmo id e outro
/// conteúdo nunca é sobrescrita — a do arquivo entra com id novo. Papel do
/// arquivo diferente do daqui segue a escolha do dono em `roles` (nome →
/// escolha; sem escolha, entra como cópia).
#[tauri::command]
fn orbit_import_confirm(
    state: State<'_, AppState>,
    notes: State<'_, orbit::note_file::SharedNoteFiles>,
    path: String,
    hash: String,
    dir: String,
    dirs: std::collections::HashMap<String, String>,
    roles: std::collections::HashMap<String, orbit::export::RoleChoice>,
) -> Result<String, String> {
    let mut imported = orbit::export::read_confirmed(std::path::Path::new(&path), &hash)
        .map_err(|e| e.to_string())?;
    orbit::export::place_dirs(&mut imported, &dir, &dirs).map_err(|e| e.to_string())?;
    let resolved = orbit::export::resolve_integration_ids(
        &mut imported,
        |id| local_orbit_integration(&state, id),
        || uuid::Uuid::new_v4().to_string(),
    )?;
    let roles =
        orbit::export::resolve_roles(&mut imported, |name| local_orbit_role(&state, name), &roles)?;
    orbit::validate_graph(&imported.graph, &imported.integrations).map_err(|e| e.to_string())?;
    for integration in &resolved.to_save {
        state
            .store
            .save_orbit_integration(integration, true, Some(&imported.hash))
            .map_err(|e| e.to_string())?;
    }
    for role in &roles.to_save {
        state
            .store
            .save_orbit_role(role, Some(&imported.hash))
            .map_err(|e| e.to_string())?;
    }
    // Confirmado: a nota importada grava o próprio `.md` no destino.
    let before = state
        .store
        .get_orbit_graph(&imported.graph.id)
        .map_err(|e| e.to_string())?
        .map(|s| s.value);
    let hash = imported.hash.clone();
    notes.core_save(before.as_ref(), &mut imported.graph, true, &mut |g| {
        state
            .store
            .save_orbit_graph(g, true, Some(&hash))
            .map_err(|e| e.to_string())
    })?;
    Ok(imported.graph.id)
}

/// Histórico de notificações: mais nova primeiro, até 500, dos últimos 7 dias.
#[tauri::command]
async fn notifications_list(
    app: AppHandle,
) -> Result<Vec<notifications::NotificationEntry>, String> {
    off_main(app, |app, _| {
        app.state::<notifications::Notifications>()
            .list()
            .map_err(|e| e.to_string())
    })
    .await?
}

/// `ids` = essas; `None` = todas. Avisa `notifications://changed` se mudou algo.
#[tauri::command]
async fn notifications_mark_read(app: AppHandle, ids: Option<Vec<u64>>) -> Result<(), String> {
    off_main(app, move |app, _| {
        let changed = app
            .state::<notifications::Notifications>()
            .mark_read(ids.as_deref())
            .map_err(|e| e.to_string())?;
        if changed {
            notifications::emit_changed(app);
        }
        Ok(())
    })
    .await?
}

#[tauri::command]
fn snippet_placeholders(command: String) -> Vec<snippet::Placeholder> {
    snippet::placeholders(&command)
}

/// Renderiza no core: o parser de placeholder é testado num lugar só, e o front
/// não reimplementa substituição em cima de texto que vai virar linha de comando.
#[tauri::command]
fn render_snippet(
    state: State<'_, AppState>,
    id: String,
    command: String,
    values: Vec<(String, String)>,
) -> Result<String, String> {
    let rendered = snippet::render(&command, &values);
    let _ = state.store.touch_snippet(&id);
    Ok(rendered)
}

#[tauri::command]
async fn list_themes(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<theme::Theme>, String> {
    let themes = state.themes.list();
    // Arquivo posto à mão que a leitura acabou de renomear para o id: avisa.
    let renamed = state.themes.take_unannounced_renames();
    if !renamed.is_empty() {
        let _ = app.emit(config::EVENT_WARNINGS, renamed);
    }
    Ok(themes)
}

#[tauri::command]
fn get_theme_state(state: State<'_, AppState>) -> theme::ThemeState {
    state.themes.state()
}

#[tauri::command]
fn set_theme_mode(
    app: AppHandle,
    state: State<'_, AppState>,
    mode: theme::ThemeMode,
) -> Result<(), String> {
    let result = state.themes.set_mode(&app, mode);
    finish_theme_set(&app, &state, result)
}

#[tauri::command]
fn set_theme_slot(
    app: AppHandle,
    state: State<'_, AppState>,
    base: theme::ThemeBase,
    id: String,
) -> Result<(), String> {
    let result = state.themes.set_slot(&app, base, &id);
    finish_theme_set(&app, &state, result)
}

#[tauri::command]
async fn import_theme(app: AppHandle, path: String) -> Result<theme::Theme, String> {
    off_main(app, move |app, state| {
        state.themes.import(app, &path).map_err(|e| e.to_string())
    })
    .await?
}

/// Abre o banco de sessões — e devolve, junto, o que se perdeu no caminho.
///
/// O segundo membro é a mensagem de degradação, `None` quando abriu inteiro.
/// Ela existe porque **as duas quedas daqui são silenciosas por natureza**: um
/// banco em memória responde a tudo, e um schema com degrau pendente também. O
/// sintoma, nos dois casos, é o app abrir sem sessão, sem layout e sem
/// histórico — indistinguível de uma instalação nova. E isto roda na primeira
/// abertura de todo usuário depois de atualizar.
///
/// Os dois níveis, do mais grave para o menos:
///
/// - **O arquivo do disco não abriu.** Não é um banco legível: corrompido,
///   permissão, meio backup. Cair para memória é a única saída que ainda
///   entrega um app, mas o que o usuário tinha continua no disco e **não** está
///   ali — daí a mensagem.
/// - **Abriu, com degrau de migração pendente.** O banco é o do disco e os
///   dados estão lá; o schema é que ficou atrás do que este binário espera. Ver
///   [`session::store::Store::degraded`].
///
/// O `expect` que sobrou é de outra natureza: `open_in_memory` falhando
/// significa que o SQLite embutido não subiu, e nesse ponto não existe app para
/// degradar.
fn open_store(app: &AppHandle) -> (session::store::Store, Option<String>) {
    let db_path = std::env::var_os("TYBA_DATA_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| app.path().app_data_dir().ok())
        .map(|dir| {
            let _ = std::fs::create_dir_all(&dir);
            // Antes de qualquer replay gravar: o segredo de snippet de um
            // comando que acabou com o app fechado sai redigido.
            session::prints::load(&dir);
            dir.join("tyba.db")
        });

    let cause = match &db_path {
        Some(path) => match session::store::Store::open(path) {
            Ok(store) => {
                let degraded = store.degraded().map(str::to_owned);
                return (store, degraded);
            }
            Err(e) => e.to_string(),
        },
        None => "não há diretório de dados para o app".to_string(),
    };

    let store = session::store::Store::open_in_memory()
        .expect("nem o banco em memória abriu: o SQLite embutido não subiu");
    (
        store,
        Some(format!(
            "o banco de sessões não abriu e esta janela está usando um banco temporário: \
             sessões, layout e histórico não foram carregados, e nada do que você fizer agora \
             será salvo ({cause})"
        )),
    )
}

/// Tudo que o arranque faz e que não precisa da main thread.
///
/// Isto morava no closure `.setup()`, que roda na main thread com o event loop
/// parado e a janela já visível — ver [`boot`]. Fora dali, o webview carrega em
/// paralelo: a UI aparece "carregando" em vez de congelada, e ao receber
/// [`boot::EVENT_READY`] reconsulta o estado.
///
/// A ordem interna não é livre. `restore` precede `resume_startup`, que precisa
/// saber quais sessões morreram; o layout entra depois, porque é ele que reaponta
/// os panes para as sessões recém-nascidas; e `drain_checkpoints` fica antes de
/// `blocks::install` porque o dreno grava blocos e o contador de ids vivos parte
/// do maior id gravado.
/// S2b: com `[experimental] sessions_in_daemon`, o layout passa a viver no
/// registro do daemon local. Devolve o layout de lá para o boot (`None`: lê o
/// SQLite — flag desligada, sem daemon, ou o registro vazio, que a primeira
/// gravação migra). Qualquer falha fica no SQLite e vai ao log sem conteúdo
/// (as mensagens do daemon só têm ids e números).
///
/// A instância com `TYBA_DATA_DIR` próprio fica no SQLite: o registro do
/// daemon é um só por perfil, e misturaria o layout dela com o do dono.
///
/// O boot só grava no registro quando confia no que leu (`trust`, a régua do
/// [`kill_orphan_ptys`]): com o banco em memória ou as sessões não lidas, a
/// migração levaria um layout vazio e a poda apagaria as abas do registro.
/// Aí a execução fica no SQLite e o registro não é tocado.
///
/// O `bool` diz se a flag pediu o registro (para o aviso da execução que
/// ficou na cópia antiga, depois do `load`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn attach_sessions_registry(
    app: &AppHandle,
    layout: &layout::LayoutManager,
    pty_pool: &SharedPtyPool,
    trust: OrphanTrust,
) -> (bool, Option<tyba_registry::Layout>) {
    let flag = app
        .state::<AppState>()
        .config
        .get(config::schema::KEY_EXPERIMENTAL_SESSIONS_IN_DAEMON);
    if !layout::sessions_in_daemon_enabled(flag.as_deref()) {
        return (false, None);
    }
    if !trust.default_data_dir {
        eprintln!("[tyba] sessions_in_daemon: instância com TYBA_DATA_DIR; layout no SQLite");
        return (false, None);
    }
    let Some(client) = pty_pool.daemon_client() else {
        eprintln!("[tyba] sessions_in_daemon: sem daemon; layout no SQLite");
        return (true, None);
    };
    let from = match layout.attach_daemon_registry(client, trust.holds()) {
        Ok(from) => {
            if from.is_none() {
                eprintln!("[tyba] sessions_in_daemon: registro vazio; o layout do SQLite migra");
            }
            from
        }
        Err(e) => {
            eprintln!("[tyba] sessions_in_daemon: registro do daemon indisponível ({e}); layout no SQLite");
            None
        }
    };
    (true, from)
}

/// O aviso da execução com a flag ligada que ficou na cópia antiga do SQLite
/// depois de o layout já ter ido para o registro do daemon.
const LAYOUT_OFF_REGISTRY_NOTE: &str = "o layout salvo no daemon não pôde ser lido; mostrando \
     uma cópia antiga; o que você mudar agora não substitui o do daemon";

fn run_boot(
    app: AppHandle,
    store: Arc<Store>,
    sessions: SharedSessionManager,
    layout: layout::SharedLayout,
    pty_pool: SharedPtyPool,
    reconcile: std::sync::mpsc::Sender<()>,
    boot: Arc<boot::BootGate>,
) {
    let total = boot::Span::start("boot.thread");

    // O tyba.conf é derivado do banco, então se regenera no boot: quem
    // cadastrou host numa versão antiga recebe o que mudou no formato
    // (multiplexing, p.ex.) sem ter que reeditar host por host.
    let span = boot::Span::start("ssh.materialize");
    if let Ok(hosts) = store.load_hosts() {
        if !hosts.is_empty() {
            if let Err(e) = install_hosts(ssh::home_dir().as_deref(), &hosts) {
                eprintln!("tyba: ssh config não materializou: {e}");
            }
        }
    }
    span.end();

    let span = boot::Span::start("sessions.restore");
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos")),
        allow(unused_variables)
    )]
    let sessions_read = sessions.restore().is_ok();
    span.end();
    end_parked_left_behind(&store, &sessions, &pty_pool);

    // D4: o que seguiu vivo no daemon com o app fechado, das sessões que o
    // banco conhece. D5: o do Orbit (nunca no banco) vai ao run. D6: o da
    // grade sem sessão aqui nem ninguém ligado morre ([`kill_orphan_ptys`]).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let listed = pty_pool.daemon_list();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let BootPtys {
        grid: alive,
        grid_alive: alive_ids,
        grid_attached,
        orbit: orbit_alive,
        grid_gone,
        grid_orphans,
    } = sort_boot_ptys(listed.clone().unwrap_or_default(), |id| {
        local_grid_knows(sessions.get(id).map(|s| s.kind).as_ref())
    });
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    forget_gone_tabs(&pty_pool, &grid_gone);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    kill_orphan_ptys(
        &pty_pool,
        &store,
        &grid_orphans,
        listed
            .as_ref()
            .map(|all| all.iter().map(|info| info.id).collect()),
        sessions_read,
    );
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let alive_ids = std::collections::HashSet::new();
    // D6: o que segue vivo num daemon de versão anterior (o app foi
    // atualizado com sessões abertas). Não volta nesta versão; o dono decide
    // depois do `ready` ([`offer_to_end_previous`]).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let previous = daemon::previous::find(&daemon::resolve_daemon_socket_path());

    // D6: a aba da grade cuja sessão ficou no daemon antigo não reabre como
    // shell novo: fica marcada "rodando numa versão anterior", com o
    // Encerrar dela ([`end_previous_session`]).
    // D7 (c): a `held` de outro daemon (ligada a outro app, de versão mais
    // nova) também não é aba morta.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let BootKeep {
        previous_tabs,
        kept_tabs,
        spared_checkpoints,
        elsewhere_tabs,
    } = boot_keep(&alive_ids, &grid_attached, &previous, |id| {
        local_grid_knows(sessions.get(id).map(|s| s.kind).as_ref())
    });
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    sessions.set_elsewhere(elsewhere_tabs);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let (kept_tabs, spared_checkpoints) = (alive_ids.clone(), alive_ids.clone());
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(left) = app.try_state::<daemon::previous::Left>() {
        left.set(previous.clone(), previous_tabs);
    }

    let span = boot::Span::start("resume_startup");
    let remap = resume_startup(&app, &store, &sessions, &pty_pool, &kept_tabs);
    let valid: std::collections::HashSet<SessionId> =
        sessions.list().iter().map(|s| s.id).collect();
    span.end_with(format!(
        "{} sessões, {} reabertas",
        valid.len(),
        remap.len()
    ));

    let span = boot::Span::start("layout.load");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let (wants_registry, from_daemon) = attach_sessions_registry(
        &app,
        &layout,
        &pty_pool,
        OrphanTrust::of_boot(&store, sessions_read),
    );
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let (wants_registry, from_daemon) = (false, None);
    layout.load_remapped_from(&valid, &remap, from_daemon);
    // Item 21: as janelas salvas e o dono de cada sessão (o upgrade põe
    // tudo na Janela 1); com a janela separada, as outras janelas reabrem.
    let reopen = layout.restore_windows();
    layout.window_opened(layout::FIRST_WINDOW);
    for label in reopen {
        if let Err(e) = build_layout_window(&app, &label, false) {
            eprintln!("[tyba] janela {label} não reabriu: {e}");
        }
    }
    if wants_registry && !layout.in_daemon_registry() && layout.migrated_to_daemon() {
        eprintln!("[tyba] {LAYOUT_OFF_REGISTRY_NOTE}");
        boot.note_failure(LAYOUT_OFF_REGISTRY_NOTE);
    }
    // S2b-2: o que outro cliente muda no registro chega à tela (as regras em
    // `LayoutManager::apply_registry`; `known` = as sessões deste app, somadas
    // lá aos PTYs que o daemon segura).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if layout.in_daemon_registry() {
        // S2b-2b: o daemon que cai e volta — a gravação avisa o dono, e a
        // volta reconecta ao daemon que serve agora (o mesmo caminho do boot).
        let socket = daemon::resolve_daemon_socket_path();
        layout.reconnect_daemon_registry_with(Box::new(move || {
            daemon::client::connect_or_start(&socket)
        }));
        let to = app.clone();
        layout.on_registry_notice(move |message| {
            let _ = to.emit(layout::EVENT_REGISTRY_NOTICE, message.to_string());
        });
        // S3b: a volta do daemon também troca o daemon dos PTYs seguintes.
        let pool = Arc::clone(&pty_pool);
        layout.on_daemon_reconnected(move |client| pool.set_daemon(Arc::clone(client)));
        // S3b: o clique não espera o daemon — a gravação sai em segundo
        // plano, e o que ela muda na tela (recusa desfeita, rebase) emite.
        let to = app.clone();
        layout.write_in_background(move || {
            if let Some(state) = to.try_state::<AppState>() {
                emit_layout(&to, &state);
            }
        });
        let known = Arc::clone(&sessions);
        let to = app.clone();
        layout.watch_daemon_registry(
            move || known.list().iter().map(|s| s.id).collect(),
            move || {
                if let Some(state) = to.try_state::<AppState>() {
                    emit_layout(&to, &state);
                }
            },
        );
    }
    span.end();

    let enabled = history_enabled(&store);
    history::install(Arc::clone(&store), enabled);

    // Checkpoint órfão = o app morreu com um comando rodando. Vira bloco sem
    // exit code, que é exatamente o "não terminou".
    // O de uma sessão viva no daemon (D4) fica: ele dá a hora do bloco que o
    // replay refaz, e quem decide o destino dele é o `reattach_alive`. O da
    // que segue noutro daemon com outro app (D7 (c)) é daquele app.
    let span = boot::Span::start("checkpoints.drain");
    let _ = store.drain_checkpoints_where(|id| {
        !spared_checkpoints
            .iter()
            .any(|alive| alive.to_string() == id)
    });
    span.end();

    // Uma vez por banco: o que versões antigas gravaram sem a redação de hoje.
    // Depois do dreno (que já redige o que monta) e antes do `ready`: depois
    // dele a tela leria o bloco antigo antes da passada, e um comando síncrono
    // esperaria o lock do store na main thread. O WAL que o `VACUUM` deixa sai
    // no `checkpoint_truncate` da manutenção.
    let span = boot::Span::start("store.redact_legacy");
    match store.redact_legacy_once() {
        Ok(Some(n)) => span.end_with(format!("{n} alterações")),
        Ok(None) => span.end(),
        Err(e) => {
            span.end();
            eprintln!("tyba: redação do legado falhou, repete no próximo boot: {e}");
        }
    }
    blocks::install(app.clone(), Arc::clone(&store));

    // Depois do `blocks::install`: o replay do anel grava os blocos que
    // acabaram com o app fechado, e antes dele o finalizador os descartaria.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    reattach_alive(&app, &store, &sessions, &pty_pool, &alive);
    // R2 bloco 6: as abas de host que o ⌘Q desanexou. Pelo mesmo motivo,
    // depois do `blocks::install` (a volta refaz a tela pelo anel).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    boot_remote(&app, &store, &sessions, &pty_pool);
    // D5 fatia 3: os runs do Orbit com sessão viva no daemon voltam ativos.
    // Sem resposta do daemon, nada religa nem morre: o run aberto fecha sem
    // ir ao "Retomar" e o próximo boot decide (D6 fatia 3). O run aberto sem
    // sessão aqui, com outro TYBA no mesmo banco, pode ser dele: fica.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let (Some(runs), Some(state)) = (
        app.try_state::<orbit::run::SharedRuns>(),
        app.try_state::<AppState>(),
    ) {
        let others = daemon::previous::another_instance;
        if listed.is_some() {
            let span = boot::Span::start("orbit.restore");
            runs.restore_on_boot(
                &orbit_boot_alive(orbit_alive.clone(), &daemon::previous::held_ids(&previous)),
                &daemon::previous::alive_ids(&previous),
                &others,
                &|g| orbit_resume_graph(&state, g),
            );
            span.end_with(format!("{} sessões do Orbit no daemon", orbit_alive.len()));
        } else if pty_pool.has_daemon() {
            runs.close_unlisted(&others);
        }
    }

    // Abrir o portão antes de avisar: quem for reconsultar por causa do evento
    // precisa achar `ready: true`, não uma corrida.
    //
    // O portão chega por parâmetro, e não por `try_state::<AppState>()`, porque
    // ali um `None` — estado não gerenciado ainda — deixava o portão fechado
    // para sempre sem nenhum sinal. Como parâmetro, não há caminho em que a
    // thread chegue até aqui sem ter o que abrir.
    //
    // `completed` só aqui, no caminho normal, depois do `restore_on_boot`
    // (o `secret::fill` dos runs do Orbit que voltaram): é o que o portão do
    // tailnet exige para servir o registro (S6). O pânico abre o `ready`,
    // nunca o `completed`.
    boot.mark_completed();
    boot.mark_ready();
    // Falha registrada ANTES da thread — banco degradado, ver `open_store` — só
    // pode virar aviso aqui: o `.setup()` roda antes de o webview existir, e um
    // `emit` de lá não teria ninguém do outro lado. A ordem é a mesma do caminho
    // de pânico (falha antes do `ready`), para o front não tratar como final o
    // vazio que já dá para explicar. Pânico não passa por aqui — quem o reporta
    // é o `spawn_boot`, que é onde o unwind chega.
    if let Some(failure) = boot.failure() {
        let _ = app.emit(boot::EVENT_FAILED, failure);
    }
    emit_layout_to_windows(&app, &layout);
    let _ = app.emit(boot::EVENT_READY, ());
    let _ = reconcile.send(());
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    offer_to_end_previous(&app, previous);

    total.end();

    // Depois do `ready`: a reserva disputa CPU com os shells que reabrem.
    #[cfg(unix)]
    session::warm::sweep_leftovers();
    #[cfg(unix)]
    if let Some(state) = app.try_state::<AppState>() {
        sessions.set_warm_shell(&pty_pool, warm_shell_on(&state.config));
    }

    // Daqui para baixo é manutenção, fora do tempo de arranque — e depois do
    // `ready` de propósito, para não empurrá-lo.

    // O GC só pode rodar DEPOIS do restore: ele decide o que é órfão a partir de
    // `sessions.list()`, e antes do restore essa lista está vazia — todo worktree
    // gerenciado pareceria abandonado.
    let report = worktree::gc_orphans(&known_worktree_paths(&sessions));
    for removed in &report.removed {
        eprintln!("[tyba] worktree órfão removido: {}", removed.display());
    }

    store.checkpoint_truncate();
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&'static str>() {
        return (*text).to_string();
    }
    if let Some(text) = payload.downcast_ref::<String>() {
        return text.clone();
    }
    "pânico sem mensagem".into()
}

/// Roda o corpo do boot e garante que o portão abre mesmo se ele explodir.
///
/// A thread de boot é a única que chama `mark_ready`. Se ela morrer antes
/// disso, o portão fica fechado PARA SEMPRE, e o sintoma não é um crash: o
/// splash desiste em [`splash::CEILING`] e entrega um app sem sessões e sem
/// layout, enquanto todo `create_session`/`apply_launch_config` paga
/// [`BOOT_WAIT`] antes de fazer qualquer coisa. Falha disfarçada de lentidão.
/// Enquanto o boot morava no `.setup()`, o mesmo erro matava o app na hora, com
/// stack trace — a regressão foi trocar barulho por silêncio.
///
/// `catch_unwind` é o único jeito de reagir DEPOIS do pânico e ainda abrir o
/// portão, e `AssertUnwindSafe` é honesto aqui porque nada do estado capturado
/// é lido no caminho de unwind: ele abre o portão e avisa, não continua o
/// arranque em cima de estado meio escrito. O que sobrar quebrado (mutex
/// envenenado, sessão sem PTY) quebra alto no primeiro uso, que é melhor do que
/// uma janela que nunca responde.
///
/// Devolve a mensagem do pânico só quando ele aconteceu ANTES do `mark_ready`.
/// Depois dele o arranque já cumpriu o contrato — o que roda ali é manutenção
/// (GC de worktree órfão, truncate do WAL), e derrubar um banner de "o app não
/// carregou" por causa dela seria mentira.
///
/// A mesma mensagem fica retida no portão, e não só no valor de retorno: o
/// retorno vira um evento, que pode não ser entregue — ver
/// [`boot::EVENT_FAILED`].
fn guard_boot(gate: &boot::BootGate, body: impl FnOnce()) -> Option<String> {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
    let Err(payload) = outcome else {
        return None;
    };
    let message = panic_message(&*payload);
    eprintln!("[tyba] a thread de boot morreu: {message}");
    if gate.is_ready() {
        return None;
    }
    gate.mark_failed(&message);
    Some(message)
}

/// O fim da thread de boot quando ela morreu antes de abrir o portão.
///
/// Separado do [`spawn_boot`] porque é a parte com contrato: o caminho de
/// pânico tem de deixar o app no mesmo estado observável do caminho feliz, e
/// isso são três avisos, nesta ordem — e não dois, que era o buraco.
///
/// O `reconcile.send` é o terceiro. Ele mora no fim do [`run_boot`], que o
/// pânico nunca alcança: sem ele a thread `repo-reconcile` fica parada no
/// `recv()`, o `repo://reconciled` nunca sai, e os chips de branch e de diff
/// ficam vazios em cima de um app que já perdeu as sessões — até que um
/// `pty::EVENT_CWD_CHANGED` qualquer cutuque o canal por acaso, o que exige o
/// usuário abrir um terminal e trocar de pasta.
///
/// **Cutucar antes do `guard_boot` cobriria os dois caminhos com uma linha só,
/// e é por isso que não está lá.** A thread de reconcile dorme 300 ms e drena
/// antes de agir, então o pontapé antecipado só se funde com o do fim do boot
/// quando o boot inteiro cabe nesses 300 ms — e ele não cabe: SQLite, `ssh -G`,
/// restore de sessão e layout. Fora dessa janela, o `reconcile_repo_watchers`
/// roda com `layout.state()` e `sessions.list()` ainda vazios, emite um
/// `repo://reconciled` sem nenhum repo — exatamente o vazio-que-parece-final
/// que o `BootGate` existe para não produzir — e ainda paga um `set_roots` com
/// os `git` que ele dispara, competindo por IO com o boot que se está
/// esperando. O ramo de falha custa uma linha a mais e não tem nada disso.
///
/// Enviar duas vezes não é risco: `guard_boot` só devolve `Some` quando o
/// pânico precedeu o `mark_ready`, que precede o `send` do [`run_boot`]. Um
/// pânico na manutenção pós-`ready` já teve o seu pontapé e não chega aqui.
fn finish_failed_boot<R: tauri::Runtime>(
    app: &AppHandle<R>,
    reconcile: &std::sync::mpsc::Sender<()>,
    failure: boot::Failure,
) {
    // Mesma ordem do caminho de sucesso: portão (já aberto pelo `guard_boot`),
    // depois aviso. O `ready` vai junto para o splash não ficar esperando os 4 s
    // de teto por um boot que já morreu.
    let _ = app.emit(boot::EVENT_FAILED, failure);
    let _ = app.emit(boot::EVENT_READY, ());
    let _ = reconcile.send(());
}

fn spawn_boot(
    app: AppHandle,
    store: Arc<Store>,
    sessions: SharedSessionManager,
    layout: layout::SharedLayout,
    pty_pool: SharedPtyPool,
    reconcile: std::sync::mpsc::Sender<()>,
    boot: Arc<boot::BootGate>,
) {
    let failure_app = app.clone();
    let failure_reconcile = reconcile.clone();
    let gate = Arc::clone(&boot);
    std::thread::Builder::new()
        .name("boot".into())
        .spawn(move || {
            let failed = guard_boot(&gate, || {
                run_boot(app, store, sessions, layout, pty_pool, reconcile, boot);
            });
            // O `guard_boot` diz SE reportar; o portão diz O QUÊ. Quando uma
            // falha anterior já estava anotada — banco degradado, ver
            // `open_store` —, é a mensagem DELA que o `boot_snapshot` devolve, e
            // o evento tem de dizer o mesmo: duas vias com mensagens diferentes
            // viram dois avisos para uma falha só, e o front dedupe pela
            // primeira. O `kind`, esse, já veio escalado pelo `mark_failed` —
            // ver a ressalva lá.
            if failed.is_some() {
                if let Some(failure) = gate.failure() {
                    finish_failed_boot(&failure_app, &failure_reconcile, failure);
                }
            }
        })
        .expect("failed to spawn boot thread");
}

/// D6: o boot do Orbit trata a sessão viva num daemon de outra versão que
/// não é deste app oferecer ([`daemon::previous::held_ids`]: ligada a outra
/// instância, de daemon mais novo, ou "não sei") como a ligada a outro app:
/// nada religa, fecha nem vai ao "Retomar".
// Só o boot com daemon (macOS e Linux) a chama; o teste do Orbit roda em todo SO.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub(crate) fn orbit_boot_alive(
    mut alive: std::collections::HashMap<String, bool>,
    held: &std::collections::HashSet<String>,
) -> std::collections::HashMap<String, bool> {
    for session in held {
        alive.insert(session.clone(), true);
    }
    alive
}

/// D6: o app foi atualizado com sessões vivas no daemon da versão de antes.
/// Elas não voltam nesta (o daemon de antes fala outra versão), mas seguem
/// rodando: o dono vê quantas e escolhe encerrá-las — cada uma pelo próprio
/// daemon, com a varredura de lá — ou deixá-las. O botão padrão (Return) é
/// "Deixar rodando": só o clique em "Encerrar" encerra.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn offer_to_end_previous(app: &AppHandle, found: Vec<daemon::previous::Previous>) {
    use tauri_plugin_dialog::{
        DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
    };

    let alive = found.iter().map(|p| p.alive.len()).sum();
    let Some(message) = daemon::previous::prompt(alive) else {
        return;
    };
    let handle = app.clone();
    app.dialog()
        .message(message)
        .title(daemon::previous::PROMPT_TITLE)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            daemon::previous::KEEP_LABEL.into(),
            daemon::previous::END_LABEL.into(),
        ))
        .show_with_result(move |result| {
            let clicked = match &result {
                MessageDialogResult::Custom(label) => Some(label.as_str()),
                _ => None,
            };
            if daemon::previous::ends(clicked) {
                std::thread::spawn(move || {
                    let killed = daemon::previous::kill(&found);
                    previous_killed(&handle, &killed, true);
                });
            }
        });
}

/// Um "Encerrar todas as sessões" por vez.
#[cfg(any(target_os = "linux", target_os = "macos"))]
static KILL_ALL_ASKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// "Encerrar todas as sessões" pelo menu (D6), o `kill_all` de antes do
/// daemon como ação explícita: pergunta (diálogo nativo, como o do ⌘Q) e
/// encerra as sessões deste TYBA — os runs do Orbit param pelo ■ de cada um,
/// sem ir ao "Retomar", e cada processo morre com a varredura dele — e as
/// que seguem num daemon de versão anterior. Fora da main thread: contar
/// pergunta aos daemons.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ask_kill_all(app: &tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    use tauri_plugin_dialog::{
        DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
    };

    if KILL_ALL_ASKING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("kill-all-ask".into())
        .spawn(move || {
            let Some(state) = app.try_state::<AppState>() else {
                KILL_ALL_ASKING.store(false, Ordering::SeqCst);
                return;
            };
            // Como no ⌘Q: a sessão do pool que não saiu (grade e Orbit). As
            // SSH ficam de fora: o tmux segue no host (decisão do dono).
            let open: Vec<session::Session> = state
                .sessions
                .list()
                .into_iter()
                .filter(|s| {
                    !matches!(
                        s.status,
                        session::SessionStatus::Exited { .. }
                            | session::SessionStatus::Failed { .. }
                    ) && state.pty_pool.is_alive(s.id)
                        && !parked::holds(s.id)
                })
                .collect();
            let ssh = open
                .iter()
                .filter(|s| matches!(s.kind, SessionKind::Ssh { .. }))
                .count();
            let own = open.iter().filter(|s| !s.kind.stays_on_host()).count();
            // As de host contam vivas ou desligadas (a queda, o boot): o
            // processo segue lá do mesmo jeito (decisão 7).
            let on_host = state
                .sessions
                .list()
                .iter()
                .filter(|s| {
                    matches!(s.kind, SessionKind::Remote { .. })
                        && !matches!(
                            s.status,
                            session::SessionStatus::Exited { .. }
                                | session::SessionStatus::Failed { .. }
                        )
                })
                .count();
            // O que a confirmação conta é o que o "Encerrar" encerra: a sessão
            // ou o run que começa com ela na tela fica (D6 fatia 3). O pool
            // antes dos runs: o run que começa entre as duas leituras para
            // pelo ■ dele, que mata as sessões dele.
            let counted = KillAllCount::read(&app, &state);
            let previous = daemon::previous::find(&daemon::resolve_daemon_socket_path());
            let older = previous.iter().map(|p| p.alive.len()).sum();
            let Some(prompt) = quit::kill_all_prompt(own, older, ssh, on_host) else {
                KILL_ALL_ASKING.store(false, Ordering::SeqCst);
                return;
            };
            let handle = app.clone();
            app.dialog()
                .message(prompt.message)
                .title(prompt.title)
                .kind(MessageDialogKind::Warning)
                // O padrão (Return) é "Cancelar": só o clique em "Encerrar"
                // encerra.
                .buttons(MessageDialogButtons::OkCancelCustom(
                    quit::KILL_ALL_CANCEL.into(),
                    quit::KILL_ALL_END.into(),
                ))
                .show_with_result(move |result| {
                    KILL_ALL_ASKING.store(false, Ordering::SeqCst);
                    let clicked = match &result {
                        MessageDialogResult::Custom(label) => Some(label.as_str()),
                        _ => None,
                    };
                    if quit::kill_all_confirmed(clicked) {
                        std::thread::spawn(move || kill_all_sessions(&handle, &counted, &previous));
                    }
                });
        });
    if spawned.is_err() {
        KILL_ALL_ASKING.store(false, Ordering::SeqCst);
    }
}

/// O que o "Encerrar todas" encerra, lido quando a confirmação abre.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct KillAllCount {
    /// Sessões do pool, sem as SSH (o tmux segue no host).
    ptys: std::collections::HashSet<SessionId>,
    runs: Vec<String>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl KillAllCount {
    fn read(app: &tauri::AppHandle, state: &AppState) -> Self {
        let ssh: std::collections::HashSet<SessionId> = state
            .sessions
            .list()
            .iter()
            .filter(|s| s.kind.stays_on_host())
            .map(|s| s.id)
            .collect();
        let ptys = state
            .pty_pool
            .ids()
            .into_iter()
            // O guardado para o "Desfazer" fecha no fim do prazo dele.
            .filter(|id| !ssh.contains(id) && !parked::holds(*id))
            // O shell reserva não é sessão de ninguém.
            .filter(|id| state.sessions.warm_id() != Some(*id))
            .collect();
        let runs = app
            .try_state::<orbit::run::SharedRuns>()
            .map(|runs| runs.open_runs())
            .unwrap_or_default();
        Self { ptys, runs }
    }
}

/// O Orbit antes do pool: o run fecha parado pelo ■, e a saída dos
/// processos que morrem depois não vira "falhou".
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn kill_all_sessions(
    app: &tauri::AppHandle,
    counted: &KillAllCount,
    previous: &[daemon::previous::Previous],
) {
    if let Some(runs) = app.try_state::<orbit::run::SharedRuns>() {
        runs.stop_these(&counted.runs);
    }
    if let Some(state) = app.try_state::<AppState>() {
        // Antes do kill: o fim de cada uma deixa a aba como está.
        if let Some(ending) = app.try_state::<EndingAll>() {
            ending.mark(
                state
                    .sessions
                    .list()
                    .iter()
                    .filter(|s| {
                        matches!(s.kind, SessionKind::Shell) && counted.ptys.contains(&s.id)
                    })
                    .map(|s| s.id),
            );
        }
        state.pty_pool.terminate_these(&counted.ptys);
    }
    let killed = daemon::previous::kill(previous);
    // A aba que seguia numa versão anterior também fica mostrando o fim.
    previous_killed(app, &killed, false);
}

/// Sessões que o dono encerrou num daemon de versão anterior (aviso, aba ou
/// menu): vale como o ■ — o agente do Orbit delas não vai ao "Retomar" — e
/// a aba de cada uma deixa de estar marcada. Com `reopen` (o aviso da
/// volta), reabre como shell novo; sem (o "Encerrar todas"), fica mostrando
/// o fim, como as outras.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn previous_killed(app: &AppHandle, killed: &[uuid::Uuid], reopen: bool) {
    if let Some(runs) = app.try_state::<orbit::run::SharedRuns>() {
        let sessions: Vec<String> = killed.iter().map(uuid::Uuid::to_string).collect();
        runs.previous_ended(&sessions);
    }
    let Some(left) = app.try_state::<daemon::previous::Left>() else {
        return;
    };
    for tab in left.ended(killed) {
        if reopen {
            reopen_tab_shell(app, tab);
        }
    }
    let _ = app.emit(PREVIOUS_CHANGED_EVENT, left.tabs());
}

/// As abas marcadas "rodando numa versão anterior" mudaram.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const PREVIOUS_CHANGED_EVENT: &str = "daemon://previous-changed";

/// Um shell novo na aba da sessão de shell que acabou (a do daemon antigo
/// que morreu, a que o "Encerrar todas" derrubou): na mesma pasta, no mesmo
/// pane (como o boot faria). Aba de agente fica como as mortas de sempre
/// (o "Retomar conversa" dela já não abre um segundo). Devolve se reabriu.
fn reopen_tab_shell(app: &AppHandle, old: SessionId) -> bool {
    reopen_tab_shell_in(app, old, None)
}

/// A primeira pasta que existe: a dada e depois a da sessão.
fn first_dir(
    candidates: impl IntoIterator<Item = Option<std::path::PathBuf>>,
) -> Option<std::path::PathBuf> {
    candidates.into_iter().flatten().find(|p| p.is_dir())
}

/// Troca o pane para a sessão nova; sem troca, a nova sai (`dispose_fresh`)
/// e a velha fica onde estava. Devolve se trocou.
fn swap_or_discard<E: std::fmt::Display>(
    replace: impl FnOnce() -> Result<(), E>,
    dispose_old: impl FnOnce(),
    dispose_fresh: impl FnOnce(),
) -> bool {
    match replace() {
        Ok(()) => {
            dispose_old();
            true
        }
        Err(e) => {
            eprintln!("tyba: a aba não trocou de sessão ({e})");
            dispose_fresh();
            false
        }
    }
}

/// [`reopen_tab_shell`] numa pasta dada (a do processo do pane); sem ela,
/// ou se não existe mais, a da sessão.
fn reopen_tab_shell_in(app: &AppHandle, old: SessionId, cwd: Option<std::path::PathBuf>) -> bool {
    reopen_tab_shell_as(app, old, cwd, None).is_some()
}

/// O pedido do shell novo que toma a aba de `session`: mesma pasta (a dada,
/// senão a da sessão) e o modo de perfil `mode`; sem ele, o da aba
/// ([`session::inherited_mode`]: Manual mantém a escolha, Automático resolve
/// pela pasta).
fn reopen_opts(
    session: &Session,
    cwd: Option<std::path::PathBuf>,
    mode: Option<session::ProfileMode>,
) -> CreateSessionOpts {
    CreateSessionOpts {
        kind: SessionKind::Shell,
        title: Some(session.title.clone()),
        cwd: first_dir([cwd, session.cwd.clone()]),
        cols: 100,
        rows: 30,
        worktree_task: None,
        attach_existing: false,
        shell: None,
        inherit_cwd_from: None,
        initial_prompt: None,
        agent_model: None,
        agent_command: None,
        prepared_worktree: None,
        account_profile: None,
        profile_mode: Some(mode.unwrap_or_else(|| session::inherited_mode(Some(session)))),
    }
}

/// [`reopen_tab_shell_in`] com o modo de perfil do shell novo (`None`: o da
/// aba). Devolve a sessão nova, se ela tomou o pane.
fn reopen_tab_shell_as(
    app: &AppHandle,
    old: SessionId,
    cwd: Option<std::path::PathBuf>,
    mode: Option<session::ProfileMode>,
) -> Option<SessionId> {
    let state = app.state::<AppState>();
    let session = state.sessions.get(old)?;
    if !matches!(session.kind, SessionKind::Shell) {
        return None;
    }
    let handle = app.clone();
    let opts = reopen_opts(&session, cwd, mode);
    match state
        .sessions
        .create_shell_session(app.clone(), &state.pty_pool, opts, move |id| {
            session_exited(&handle, id)
        }) {
        Ok(fresh) => {
            let swapped = swap_or_discard(
                || state.layout.replace_session(old, fresh.id).map(|_| ()),
                // O handle morto (se houver) sai do pool junto com a sessão.
                || state.sessions.dispose(&state.pty_pool, old),
                // Sem pane, o shell novo ficaria vivo e órfão.
                || state.sessions.dispose(&state.pty_pool, fresh.id),
            );
            emit_layout(app, &state);
            swapped.then_some(fresh.id)
        }
        Err(e) => {
            eprintln!("tyba: shell novo na aba {old} não abriu: {e}");
            None
        }
    }
}

/// O que o [`set_session_profile`] devolve ao webview.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum SetProfileOutcome {
    /// A aba ganhou um shell novo, no modo novo.
    Reopened { session_id: SessionId },
    /// Há algo rodando no pane: reabrir o mataria. `running` é o comando,
    /// redigido. O webview pergunta e chama de novo com `force`.
    NeedsConfirm { running: String },
    /// O perfil efetivo não muda: só o modo foi gravado, sem reabrir.
    Unchanged,
}

/// A decisão do [`set_session_profile`], antes de mexer em qualquer coisa.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProfileSwitch {
    Unchanged,
    NeedsConfirm { running: String },
    Reopen,
}

/// Decide a troca de modo de perfil da aba `id` para `mode`. Só aba de
/// shell; o perfil fixo tem de existir. `cwd`: a pasta real do processo do
/// pane, que decide o Automático (sem ela, a da sessão).
fn plan_profile_switch(
    sessions: &session::SessionManager,
    pool: &pty::PtyPool,
    id: SessionId,
    mode: &session::ProfileMode,
    force: bool,
    cwd: Option<&std::path::Path>,
) -> Result<ProfileSwitch, crate::error::AppError> {
    let s = sessions
        .get(id)
        .ok_or_else(|| crate::error::AppError::new("session.not_found"))?;
    match s.kind {
        SessionKind::Shell => {}
        SessionKind::Agent { .. } => {
            return Err(crate::error::AppError::new("session.profile_agent"))
        }
        _ => return Err(crate::error::AppError::new("session.kind_unsupported")),
    }
    sessions.check_profile_mode(mode)?;
    let here = cwd
        .map(std::path::Path::to_path_buf)
        .or_else(|| s.cwd.clone())
        .unwrap_or_else(|| session::resolve_cwd(None));
    let folder = account_profile::resolve::folder_for(&here, None);
    let target = sessions.account_profile_for(mode, &folder).map(|p| p.id);
    // Manual → Automático reabre mesmo com o mesmo perfil efetivo: o shell
    // fixado não tem o gancho que segue o `cd` (nunca teve, ou recebeu o
    // `stop`), e sem reabrir ele não volta.
    let gains_auto = *mode == session::ProfileMode::Auto && s.profile_mode != *mode;
    if !gains_auto && target.as_deref() == s.profile.as_ref().map(|p| p.id.as_str()) {
        return Ok(ProfileSwitch::Unchanged);
    }
    if !force {
        if let Some(running) = running_in_pane(pool, &s) {
            return Ok(ProfileSwitch::NeedsConfirm { running });
        }
    }
    Ok(ProfileSwitch::Reopen)
}

/// O que reabrir o pane mataria: o comando em curso (redigido), ou vazio
/// quando se sabe que há algo e não o quê. `None`: o shell está sozinho.
/// Conta o grupo da frente diferente do líder (um `vim`, um job), um filho
/// do líder (o job em segundo plano, `npm run dev &`), um agente na frente e
/// o OSC 133 com `C` sem `D`. Filho que o próprio prompt sobe (o `gitstatusd`
/// do powerlevel10k) também conta: na dúvida, pergunta.
fn running_in_pane(pool: &pty::PtyPool, s: &Session) -> Option<String> {
    let command = pool.command_state(s.id).unwrap_or_default();
    #[cfg(unix)]
    let job_in_front = {
        let leader = pool.leader_pid(s.id);
        matches!(
            (pool.foreground_group(s.id), leader),
            (Some(front), Some(leader)) if front != leader
        ) || leader.is_some_and(has_children)
    };
    #[cfg(not(unix))]
    let job_in_front = false;
    (job_in_front || command.running || s.has_foreground_agent()).then(|| {
        session::redact::redact(command.command.as_deref().unwrap_or_default()).into_owned()
    })
}

/// O processo tem algum filho vivo.
#[cfg(unix)]
fn has_children(pid: u32) -> bool {
    agent::process_probe::snapshot()
        .iter()
        .any(|row| row.ppid == pid)
}

/// Troca o modo de perfil de uma aba de shell (Automático ou um perfil
/// fixo). O perfil efetivo que não muda só grava o modo; o que muda reabre
/// o shell da aba na mesma pasta ([`reopen_tab_shell_as`]), o que perde o
/// scrollback — com algo rodando, só com `force`.
#[tauri::command]
async fn set_session_profile(
    app: AppHandle,
    id: SessionId,
    mode: session::ProfileMode,
    force: bool,
) -> Result<SetProfileOutcome, String> {
    off_main(app, move |app, state| {
        // As guardas do `reopen_shell_tab`: a sessão que vive noutro TYBA
        // ou numa versão anterior não troca daqui, nem grava o modo.
        reopen_refusal(app, &state.sessions, id).map_err(str::to_string)?;
        // A pasta real do processo (kernel), nunca o OSC 7.
        let cwd = state.pty_pool.leader_pid(id).and_then(repo::process_cwd);
        let plan = plan_profile_switch(
            &state.sessions,
            &state.pty_pool,
            id,
            &mode,
            force,
            cwd.as_deref(),
        )
        .map_err(|e| e.json())?;
        match plan {
            ProfileSwitch::Unchanged => {
                state.sessions.set_profile_mode(app, id, mode);
                Ok(SetProfileOutcome::Unchanged)
            }
            ProfileSwitch::NeedsConfirm { running } => {
                Ok(SetProfileOutcome::NeedsConfirm { running })
            }
            ProfileSwitch::Reopen => reopen_tab_shell_as(app, id, cwd, Some(mode))
                .map(|session_id| SetProfileOutcome::Reopened { session_id })
                .ok_or_else(|| crate::error::AppError::new("session.reopen_failed").json()),
        }
    })
    .await?
}

/// A aba cuja sessão segue viva numa versão anterior do TYBA.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const PREVIOUS_VERSION_REFUSAL: &str =
    "a sessão desta aba segue numa versão anterior: encerre-a antes";

/// O que impede reabrir o shell da aba daqui: a sessão segue aberta em outro
/// TYBA, ou viva num daemon de versão anterior. Vale para o "Abrir shell" e
/// para a troca de perfil, que também reabre.
fn reopen_refusal<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    sessions: &session::SessionManager,
    id: SessionId,
) -> Result<(), &'static str> {
    if sessions.is_elsewhere(id) {
        return Err(ELSEWHERE_REFUSAL);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if app
        .try_state::<daemon::previous::Left>()
        .is_some_and(|left| left.tabs().contains(&id))
    {
        return Err(PREVIOUS_VERSION_REFUSAL);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = app;
    Ok(())
}

/// "Abrir shell" na aba de shell que acabou sem fechar (D6: o "Encerrar
/// todas as sessões" a deixa mostrando o fim). A aba marcada "rodando numa
/// versão anterior" não: a sessão dela pode estar viva lá.
#[tauri::command]
async fn reopen_shell_tab(app: AppHandle, id: SessionId) -> Result<(), String> {
    let state = app.state::<AppState>();
    let session = state.sessions.get(id).ok_or("a sessão não existe")?;
    if !matches!(session.kind, SessionKind::Shell)
        || !matches!(
            session.status,
            session::SessionStatus::Exited { .. } | session::SessionStatus::Failed { .. }
        )
    {
        return Err("só a aba de shell que acabou reabre".into());
    }
    reopen_refusal(&app, &state.sessions, id)?;
    let reopened = tauri::async_runtime::spawn_blocking(move || reopen_tab_shell(&app, id))
        .await
        .map_err(|e| e.to_string())?;
    if reopened {
        Ok(())
    } else {
        Err("o shell novo não abriu".into())
    }
}

/// A recusa de mexer na aba aberta em outro TYBA (D7 (c)).
const ELSEWHERE_REFUSAL: &str = "esta sessão segue aberta em outro TYBA: feche-a lá";

/// Recusa fechar o que tem sessão aberta em outro TYBA: o layout é do banco
/// que os dois dividem, e a aba sumiria também do app dono dela.
fn refuse_closing_elsewhere(
    state: &AppState,
    closes: impl Fn(SessionId) -> bool,
) -> Result<(), String> {
    if state.sessions.elsewhere().into_iter().any(closes) {
        return Err(ELSEWHERE_REFUSAL.into());
    }
    Ok(())
}

/// As abas abertas em outro TYBA (D7 (c)): mortas aqui, marcadas, sem
/// reabrir nem retomar.
#[tauri::command]
async fn other_instance_sessions(state: State<'_, AppState>) -> Result<Vec<SessionId>, String> {
    let _ = wait_for_boot(Arc::clone(&state.boot)).await;
    Ok(state.sessions.elsewhere())
}

/// As abas marcadas "rodando numa versão anterior" (D6).
#[tauri::command]
async fn previous_version_sessions(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<SessionId>, String> {
    let _ = wait_for_boot(Arc::clone(&state.boot)).await;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return Ok(app
        .try_state::<daemon::previous::Left>()
        .map(|left| left.tabs())
        .unwrap_or_default());
    // Sem daemon no Windows: nenhuma aba fica numa versão anterior.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = app;
        Ok(Vec::new())
    }
}

/// O "Encerrar" da aba marcada (D6): mata a sessão dela no daemon antigo
/// (o kill e a varredura de lá) e reabre um shell novo no pane. Se não deu
/// para matar (o daemon não respondeu, um app daquela versão está ligado a
/// ela, o kill foi recusado), nada muda — a marca e a aba ficam, o Orbit
/// não dá o ■ — e o erro volta à faixa.
#[tauri::command]
async fn end_previous_session(app: AppHandle, id: SessionId) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let found = app
            .try_state::<daemon::previous::Left>()
            .and_then(|left| left.found_for(id))
            .ok_or("esta aba não está numa versão anterior")?;
        tauri::async_runtime::spawn_blocking(move || {
            daemon::previous::kill_one(&found, id)?;
            // Morta agora ou já antes: a aba deixa a marca e reabre.
            if let Some(left) = app.try_state::<daemon::previous::Left>() {
                left.ended(&[id]);
            }
            reopen_tab_shell(&app, id);
            if let Some(runs) = app.try_state::<orbit::run::SharedRuns>() {
                runs.previous_ended(&[id.to_string()]);
            }
            if let Some(left) = app.try_state::<daemon::previous::Left>() {
                let _ = app.emit(PREVIOUS_CHANGED_EVENT, left.tabs());
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (app, id);
        Err("sem daemon nesta plataforma".into())
    }
}

/// Um diálogo de saída por vez: ⌘Q de novo com ele aberto não empilha outro.
#[cfg(target_os = "macos")]
static QUIT_ASKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// ⌘Q pelo menu (ver [`quit`]): pergunta só com agente ou comando rodando.
/// "Sair" chama `app.exit(0)`, que segue o caminho de sempre até o
/// `RunEvent::Exit` (detach do daemon + `kill_all`) e não passa por aqui de
/// novo. Quit do Dock e logout/reinício do sistema vêm pelo `terminate:` do
/// AppKit, não por este item, e saem sem perguntar.
#[cfg(target_os = "macos")]
fn ask_quit(app: &tauri::AppHandle) {
    use std::sync::atomic::Ordering;

    if QUIT_ASKING.swap(true, Ordering::SeqCst) {
        return;
    }
    // A coleta pergunta ao daemon (grupo da frente de cada shell remoto, até
    // 1 s cada com ele travado): fora da main thread, senão o ⌘Q vira
    // beachball. O `show` do diálogo já é assíncrono.
    let handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("quit-ask".into())
        .spawn(move || ask_quit_off_main(&handle));
    if spawned.is_err() {
        QUIT_ASKING.store(false, Ordering::SeqCst);
        app.exit(0);
    }
}

#[cfg(target_os = "macos")]
fn ask_quit_off_main(app: &tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

    let prompt = app
        .try_state::<AppState>()
        .and_then(|state| quit_prompt(app, &state));
    let Some(prompt) = prompt else {
        QUIT_ASKING.store(false, Ordering::SeqCst);
        app.exit(0);
        return;
    };
    let handle = app.clone();
    app.dialog()
        .message(prompt.message)
        .title(prompt.title)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Sair".into(),
            "Cancelar".into(),
        ))
        .show(move |quit| {
            QUIT_ASKING.store(false, Ordering::SeqCst);
            if quit {
                handle.exit(0);
            }
        });
}

/// O que o core sabe de cada sessão viva, passado pela régua de [`quit`].
#[cfg(target_os = "macos")]
fn quit_prompt(app: &tauri::AppHandle, state: &AppState) -> Option<quit::QuitPrompt> {
    let runs = app.try_state::<orbit::run::SharedRuns>();
    let mut remote = Vec::new();
    let mut on_host = 0;
    for session in state.sessions.list() {
        let id = session.id;
        // O guardado para o "Desfazer" está parado e fecha no ⌘Q.
        if !state.pty_pool.is_alive(id) || parked::holds(id) {
            continue;
        }
        let command_in_front = match (
            state.pty_pool.foreground_group(id),
            state.pty_pool.leader_pid(id),
        ) {
            (Some(front), Some(leader)) => Some(front != leader),
            _ => None,
        };
        let snapshot = quit::Snapshot {
            kind: &session.kind,
            status: &session.status,
            observed: session.observed.as_ref().and_then(|o| o.state),
            turn_open: session.turn_open,
            subagents_working: session.subagents_working,
            agent_in_front: agent_in_front(state, id, &session.kind),
            command_in_front,
            orbit_process: runs
                .as_ref()
                .is_some_and(|runs| runs.is_process_session(&id.to_string())),
        };
        if !quit::is_busy(&snapshot) {
            continue;
        }
        // R2 bloco 6: a sessão de host só é desanexada e continua lá.
        if matches!(session.kind, SessionKind::Remote { .. }) {
            on_host += 1;
            continue;
        }
        // A sessão do Orbit no daemon (agente, Terminal, Processo)
        // continua: o run fica aberto e o boot a religa ao nó.
        remote.push(state.pty_pool.survives_quit(id));
    }
    let (kept, killed) = quit::split(&remote);
    quit::prompt(kept, killed, on_host)
}

/// Padrões do WebKitGTK que o app liga no Linux antes de abrir a janela: só os
/// que a pessoa não definiu. O renderer DMABUF aborta o processo da página
/// com `EGL_BAD_PARAMETER` em várias combinações de Wayland e driver (a
/// janela fica preta); sem ele o WebKit desenha pelo caminho antigo, um
/// pouco mais lento e estável. Quem quiser o DMABUF de volta exporta
/// `WEBKIT_DISABLE_DMABUF_RENDERER=0`.
const LINUX_WEBKIT_DEFAULTS: &[(&str, &str)] = &[("WEBKIT_DISABLE_DMABUF_RENDERER", "1")];

fn missing_webkit_defaults(is_set: impl Fn(&str) -> bool) -> Vec<(&'static str, &'static str)> {
    LINUX_WEBKIT_DEFAULTS
        .iter()
        .copied()
        .filter(|(key, _)| !is_set(key))
        .collect()
}

/// Chamada do `main`, antes de qualquer thread: o WebKit lê o env ao criar o
/// processo da página.
pub fn apply_linux_webkit_defaults() {
    if !cfg!(target_os = "linux") {
        return;
    }
    for (key, value) in missing_webkit_defaults(|k| std::env::var_os(k).is_some()) {
        std::env::set_var(key, value);
    }
}

#[cfg(test)]
mod linux_webkit_defaults_tests {
    use super::*;

    #[test]
    fn the_dmabuf_renderer_goes_off_unless_the_person_chose() {
        assert_eq!(
            missing_webkit_defaults(|_| false),
            vec![("WEBKIT_DISABLE_DMABUF_RENDERER", "1")]
        );
        assert!(missing_webkit_defaults(|k| k == "WEBKIT_DISABLE_DMABUF_RENDERER").is_empty());
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Sem isto o Tauri instala o `Menu::default` dele (Ajuda → tauri.app).
        // O menu do produto é montado pelo front via `set_app_menu`.
        .enable_macos_default_menu(false)
        // O menu do macOS é do app inteiro: sem escolher a janela em foco, um
        // clique em "Nova aba" abriria uma aba em cada janela aberta.
        .on_menu_event(|app, event| {
            let action = event.id().0.clone();
            #[cfg(target_os = "macos")]
            if action == quit::QUIT_MENU_ID {
                ask_quit(app);
                return;
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if action == quit::KILL_ALL_MENU_ID {
                ask_kill_all(app);
                return;
            }
            let focused = app
                .webview_windows()
                .into_values()
                .find(|window| window.is_focused().unwrap_or(false));
            match focused {
                // `emit_to`, não `window.emit`: no Tauri 2 o `emit` de uma
                // janela vai a todas (o ⌘W no Orbit de uma fechava os panes
                // da outra). O front ouve só o da janela dele.
                Some(window) => {
                    let _ = app.emit_to(
                        tauri::EventTarget::webview_window(window.label()),
                        menu::MENU_EVENT,
                        action,
                    );
                }
                None => {
                    let _ = app.emit(menu::MENU_EVENT, action);
                }
            }
        })
        .plugin(tauri_plugin_dialog::init())
        // O splash não tem estado a lembrar, e a visibilidade da `main` é do
        // `splash::finish`: restaurada pelo plugin, ela apareceria antes de o
        // app estar pronto, por baixo do splash.
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_denylist(&[splash::SPLASH_LABEL, permissions::helper::LABEL])
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::all()
                        - tauri_plugin_window_state::StateFlags::VISIBLE,
                )
                .build(),
        )
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        // Sem permissão no webview: só `update::install` (core) o usa.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .on_window_event(|window, event| {
            // Clicar no aviso do sistema traz a janela: a primeira volta de
            // foco depois dele vai ao nó do Orbit que ainda espera o dono.
            // Item 21 (Q7): com a janela separada vale qualquer janela, e a
            // janela dona da sessão do aviso ganha foco.
            let separate = window
                .try_state::<AppState>()
                .is_some_and(|state| state.layout.separate_windows());
            let clicked = if matches!(event, tauri::WindowEvent::Focused(true))
                && (window.label() == "main" || (separate && is_layout_window(window.label())))
            {
                agent::notify::click_target().take(std::time::Instant::now())
            } else {
                None
            };
            if let Some(id) = clicked {
                let waits = window
                    .try_state::<orbit::run::SharedRuns>()
                    .is_some_and(|runs| runs.waits_for_you(&id.to_string()));
                if waits {
                    let _ = window.emit(orbit::run::EVENT_FOCUS_SESSION, id);
                }
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                on_close_requested(window, api);
            }
            // A janelinha das permissões não é janela de layout.
            if matches!(event, tauri::WindowEvent::Focused(true))
                && window.label() != permissions::helper::LABEL
                && window.try_state::<AppState>().is_some()
            {
                follow_window(
                    window.app_handle(),
                    WindowSignal::Focused(window.label().to_string()),
                );
                if let Some(id) = clicked.filter(|_| separate) {
                    follow_window(
                        window.app_handle(),
                        WindowSignal::Clicked(window.label().to_string(), id),
                    );
                }
            }
            if matches!(event, tauri::WindowEvent::Destroyed) {
                if let Some(state) = window.try_state::<AppState>() {
                    state.pty_pool.drop_window_attachers(window.label());
                    follow_window(
                        window.app_handle(),
                        WindowSignal::Destroyed(window.label().to_string()),
                    );
                }
            }
        })
        .on_page_load(|webview, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
                if let Some(state) = webview.try_state::<AppState>() {
                    state.pty_pool.drop_window_attachers(webview.label());
                }
            }
        })
        .setup(|app| {
            let setup_span = boot::Span::start("setup.total");
            // Antes de abrir qualquer banco: build de dev com o identificador
            // de release abriria os dados do app instalado.
            profile::check_identifier(&app.config().identifier)?;
            // O título da `main` no tauri.conf.json é o de release; o nome
            // vem do `productName` da config com que o app subiu.
            if let Some(main) = app.get_webview_window("main") {
                let _ = main.set_title(&profile::product_name(app.config()));
            }
            app.manage(splash::SplashLatch::default());
            #[cfg(target_os = "macos")]
            notifications::deny_macos::register(app.handle().clone(), deny_from_notification);
            // `docker logs -f` órfãos de uma execução que não saiu direito
            // (crash, kill, reinício do dev): sem isto se acumulavam.
            std::thread::spawn(docker::logs::reap_orphan_followers);
            // PNGs colados com mais de 7 dias (ver `clipboard_paste`).
            if let Ok(dir) = clipboard_paste::paste_dir(app.handle()) {
                std::thread::spawn(move || {
                    clipboard_paste::sweep_old(
                        &dir,
                        std::time::SystemTime::now(),
                        clipboard_paste::MAX_AGE,
                    )
                });
            }
            splash::arm_ceiling(app.handle().clone());
            let (opened_store, store_degraded) = open_store(app.handle());
            let store = Arc::new(opened_store);

            // O portão nasce aqui, e não dentro do `AppState`, porque a notícia
            // do banco degradado é mais velha que ele: `note_failure` registra
            // sem abrir o portão — o estado ainda vai carregar —, e assim o
            // `mark_ready` do fim do boot publica `ready` com a mensagem já
            // gravada, que é o que o `boot_snapshot` conta como contrato.
            let boot_gate = Arc::new(boot::BootGate::new());
            if let Some(message) = store_degraded {
                eprintln!("[tyba] {message}");
                boot_gate.note_failure(message);
            }
            // Modo diagnóstico: a pasta de logs do app e o estado salvo.
            if let Ok(dir) = app.path().app_log_dir() {
                let on = store.get_setting(diag::KEY_ENABLED).ok().flatten();
                diag::init(dir, on.as_deref() == Some("true"));
            }

            let pty_pool: SharedPtyPool = Arc::new(pty::PtyPool::new());
            // Os PTYs moram no daemon (macOS e Linux). Sem ele (não subiu,
            // não respondeu) e no Windows, nascem no app como antes.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            match daemon::client::connect_or_start(&daemon::resolve_daemon_socket_path()) {
                Ok(client) => pty_pool.set_daemon(client),
                Err(e) => {
                    eprintln!("[tyba] daemon indisponível, PTYs no app: {e}");
                    crate::diag!("pty", "daemon indisponível, PTYs no app: {e}");
                }
            }
            // Sobra de um processo que morreu: nenhum turno atravessa o boot.
            agent::turn::sweep(&agent::turn::private_root());
            let sessions: SharedSessionManager =
                Arc::new(session::SessionManager::new(Arc::clone(&store)));
            // Antes de qualquer spawn: sem o contador, nenhum shell ganha o
            // gancho que segue o `cd`.
            match account_profile::follow::gen_file() {
                Ok(file) => sessions.set_gen_file(file),
                Err(e) => eprintln!("[tyba] perfil que segue o cd desligado ({e})"),
            }
            #[cfg(unix)]
            {
                let handle = app.handle().clone();
                sessions.on_warm_refill(move |after| {
                    let app = handle.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(after);
                        if let Some(state) = app.try_state::<AppState>() {
                            state.sessions.fill_warm(&app, &state.pty_pool);
                            state.sessions.settle_warm(&state.pty_pool);
                            let _ = app.emit("warm-shell://gave-up", state.sessions.warm_gave_up());
                        }
                    });
                });
            }
            let host_queries: crate::ssh::query::SharedHostQueries =
                Arc::new(crate::ssh::query::HostQueries::new());
            // Quem morre é a sessão, e quem sabe disso é o `SessionManager`: o
            // canal por Host precisa ser avisado de lá, não de cada um dos
            // pontos que fecham sessão.
            sessions.attach_host_queries(Arc::clone(&host_queries));
            let remote_files: files::remote::SharedRemoteFiles =
                Arc::new(files::remote::RemoteFilesManager::new());
            sessions.attach_remote_files(Arc::clone(&remote_files));
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                app.manage(DroppedOnHost::default());
                let handle = app.handle().clone();
                sessions.on_orphaned(move |session| kill_dropped_on_host(&handle, session));
            }
            // Antes de qualquer sessão ou pedido poder gravar no histórico; o
            // `new` encerra os pedidos pendentes do processo anterior.
            app.manage(notifications::Notifications::new(
                Arc::clone(&store),
                Arc::clone(&sessions),
            ));
            let layout: layout::SharedLayout =
                Arc::new(layout::LayoutManager::new(Arc::clone(&store)));

            let config_dir = app
                .path()
                .app_config_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("tyba"));
            // `~/.tyba/` antes do splash: o tema que ele pinta vem do arquivo.
            // A primeira abertura gera o arquivo a partir do SQLite e traz os
            // temas importados da pasta antiga.
            let user_config: config::SharedConfig = Arc::new(config::ConfigManager::open(
                config::root_dir(ssh::home_dir().as_deref())
                    .unwrap_or_else(|| config_dir.join("user")),
                &store,
            ));
            // Raiz recusada: nada se grava nela, e não há o que vigiar.
            if user_config.usable() {
                config::migrate_themes(&config_dir.join("themes"), &user_config.themes_dir());
            }
            let themes: theme::SharedThemes = Arc::new(theme::ThemeManager::new(
                Arc::clone(&user_config),
                user_config.themes_dir(),
            ));
            // O splash nasce aqui, e não no `tauri.conf.json`: precisa do tema
            // salvo, que só existe depois de o banco abrir.
            splash::open(app.handle(), &theme::splash_boot_json(&themes.state()));
            if user_config.usable() {
                let app = app.handle().clone();
                let cfg = Arc::clone(&user_config);
                let themes = Arc::clone(&themes);
                config::watch::spawn(user_config.watch_files(), move || {
                    let changes = cfg.load();
                    emit_config_changes(&app, &cfg, &themes, changes);
                });
            }

            let agent_prober: agent::process_probe::SharedAgentProber =
                Arc::new(agent::process_probe::AgentProber::default());
            let subagents: agent::subagents::SharedSubagents =
                Arc::new(agent::subagents::SubagentTracker::new());
            let observed_hold = Arc::new(status::observed_hold::ObservedHold::new(Arc::clone(
                &subagents,
            )));
            install_screen_observers(
                app.handle(),
                &pty_pool,
                &sessions,
                &store,
                &agent_prober,
                &observed_hold,
                &config_dir.join("manifests"),
            );
            install_auth_watchers(app.handle(), &pty_pool, &sessions);
            install_typed_ssh(app.handle(), &pty_pool);
            install_prompt_mode_recorder(app.handle(), &pty_pool);

            let repos: repo::SharedRepoWatcher = Arc::new(repo::RepoWatcher::new());
            let (reconcile_tx, reconcile_rx) = std::sync::mpsc::channel::<()>();

            let lsp: lsp::SharedLsp = Arc::new(lsp::LspManager::new());
            lsp::spawn_reaper(Arc::clone(&lsp));

            let managed_data_dir = lsp::resolve_data_dir()
                .unwrap_or_else(|| std::env::temp_dir().join(profile::IDENTIFIER));
            let managed_lsp: lsp::managed::SharedManaged = Arc::new(
                lsp::managed::ManagedManager::new(Arc::clone(&store), managed_data_dir),
            );
            lsp.attach_managed(Arc::clone(&managed_lsp));

            app.manage(AppState {
                store: Arc::clone(&store),
                pty_pool: Arc::clone(&pty_pool),
                sessions: Arc::clone(&sessions),
                approvals: Arc::new(approvals::ApprovalsManager::new()),
                themes,
                config: user_config,
                layout: Arc::clone(&layout),
                docker: Arc::new(docker::DockerManager::new()),
                docker_logs: Arc::new(docker::logs::LogsManager::new()),
                repos,
                files: Arc::new(files::FilesManager::new()),
                remote_files,
                lsp,
                managed_lsp,
                repo_reconcile: reconcile_tx.clone(),
                rich_input_submit: parking_lot::Mutex::new(()),
                owner_input: orbit::talk::OwnerInput::default(),
                worktree_files: rich_input::FilesCache::default(),
                hook_servers: Arc::new(agent::session::HookServerRegistry::default()),
                subagents,
                observed_hold,
                agent_prober: Arc::clone(&agent_prober),
                disk_observer: Arc::new(agent::disk_observer::DiskObserver::with_coordinator({
                    let coordinate_app = app.handle().clone();
                    Arc::new(move |session, coordination| {
                        coordinate_subagent_viewer(&coordinate_app, session, coordination);
                    })
                })),
                tunnel_states: Arc::new(crate::ssh::tunnel::TunnelStates::default()),
                host_queries,
                connect_gate: Arc::default(),
                typed_seen: Default::default(),
                boot: Arc::clone(&boot_gate),
                services: Arc::default(),
            });
            // Com o daemon, o run aberto no banco pode ter sessão viva lá: o
            // boot decide ([`orbit::run::Runs::restore`]). Sem ele, fecha já.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let restoring = pty_pool.has_daemon();
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let restoring = false;
            let orbit_host = orbit::run::TauriHost::new(app.handle().clone());
            let orbit_runs: orbit::run::SharedRuns = if restoring {
                orbit::run::Runs::new_restoring(
                    orbit_host,
                    Arc::clone(&store),
                    orbit::run::default_root(),
                )
            } else {
                orbit::run::Runs::new(orbit_host, Arc::clone(&store), orbit::run::default_root())
            };
            // Notas como `.md` (B5): a pasta vem do `config.toml` a cada uso.
            let note_files = {
                let cfg = Arc::clone(&app.state::<AppState>().config);
                let emitter = app.handle().clone();
                let saved = app.handle().clone();
                orbit::note_file::NoteFiles::new(
                    Arc::clone(&store),
                    move || {
                        cfg.get(config::schema::KEY_ORBIT_NOTES_DIR)
                            .unwrap_or_else(|| config::schema::DEFAULT_ORBIT_NOTES_DIR.into())
                    },
                    move |event| {
                        let _ = emitter.emit(event.name(), &event);
                    },
                    move |graph| {
                        let mut stripped = graph.clone();
                        orbit::secret::strip(&mut stripped);
                        saved
                            .state::<orbit::run::SharedRuns>()
                            .graph_saved(&stripped);
                    },
                )
            };
            note_files.start_watcher();
            orbit_runs.set_note_files(Arc::clone(&note_files));
            app.manage(note_files);
            app.manage(orbit_runs);
            app.manage(orbit::compose::Drafts::default());
            app.manage(orbit::design::Design::default());
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            app.manage(daemon::previous::Left::default());
            // Os links com o daemon de cada host SSH (R2, bloco 2). Sem
            // chamador de `connect` até o bloco 3; o `forget` já vale.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            match remote::link::LinkEnv::real() {
                Ok(env) => {
                    let handle = app.handle().clone();
                    app.manage(remote::link::Links::new(env, move |event| {
                        let _ = handle.emit(remote::link::EVENT_LINK, event);
                    }));
                }
                Err(e) => eprintln!("[tyba] links remotos desligados: {e}"),
            }
            // O tailnet (T6b): com a flag ligada, o nó sobe numa thread;
            // desligada, nada toca em disco nem em processo.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                let flag = app
                    .state::<AppState>()
                    .config
                    .get(config::schema::KEY_EXPERIMENTAL_TAILNET);
                tailnet::commands::install(app.handle(), tailnet::enabled(flag.as_deref()));
            }
            app.manage(EndingAll::default());
            app.manage(orbit::service::ServiceLogs::default());
            app.manage(orbit::service::StartedContainers::default());
            app.manage(orbit::browser::BrowserViews::default());

            // O canal shim↔core (shim v2, passo 2, tech-spec §3/§4): socket por
            // usuário, ligado uma vez no boot, depois do `app.manage` acima —
            // `channel_app` fecha só o `AppHandle`, e cada conexão relê
            // `app.state::<AppState>()` na hora (o mesmo padrão de
            // `resume_agent_session`), porque `sessions`/`pty_pool`/... só
            // existem a partir daqui. Liga no Linux e no macOS, onde há peer
            // cred do kernel (ver `hook_ipc::peercred`); falha em bind NÃO é
            // fatal — o cliente (`tyba _jail`) já é fail-open por construção
            // (§6): sem socket, roda o binário de verdade e sai do caminho.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                let channel_app = app.handle().clone();
                let channel_handler: hook_ipc::channel::ChannelHandler =
                    Arc::new(move |peer_pid, request| {
                        if request.op == hook_ipc::channel::PLUGIN_EVENT_OP {
                            return handle_plugin_event(&channel_app, peer_pid, &request);
                        }
                        let state = channel_app.state::<AppState>();
                        let ctx = agent::session::AgentSessionCtx {
                            app: channel_app.clone(),
                            sessions: Arc::clone(&state.sessions),
                            pty_pool: Arc::clone(&state.pty_pool),
                            approvals: Arc::clone(&state.approvals),
                            store: Arc::clone(&state.store),
                            servers: Arc::clone(&state.hook_servers),
                            subagents: Arc::clone(&state.subagents),
                        };
                        // O `claude` digitado no shell de um nó Terminal
                        // aberto do Orbit ganha as ferramentas dele.
                        let runs = channel_app.try_state::<orbit::run::SharedRuns>();
                        let orbit_tools = |id: SessionId| {
                            runs.as_ref()
                                .and_then(|r| r.terminal_tools(&id.to_string()))
                        };
                        let on_hosted = |id: SessionId, agent: &'static str| {
                            if let Some(runs) = runs.as_ref() {
                                runs.hosted_agent_started(
                                    &id.to_string(),
                                    agent,
                                    approvals::now_ms(),
                                );
                            }
                        };
                        agent::channel_host::handle(
                            &ctx,
                            peer_pid,
                            request,
                            &orbit_tools,
                            &on_hosted,
                        )
                    });
                let channel_socket_path = hook_ipc::channel::resolve_channel_socket_path();
                let follow_state = app.state::<AppState>();
                let profile_env: Option<hook_ipc::channel::ProfileEnvHandler> =
                    follow_state.sessions.gen_file().map(|file| {
                        let follow = Arc::new(account_profile::follow::ProfileFollow::new(
                            Box::new(CoreFollowHost {
                                sessions: Arc::clone(&follow_state.sessions),
                                pool: Arc::clone(&follow_state.pty_pool),
                                store: Arc::clone(&follow_state.store),
                            }),
                            file.to_path_buf(),
                        ));
                        // Aquece as pastas dos perfis fora do pedido.
                        app.manage(Arc::clone(&follow));
                        let warm = Arc::clone(&follow);
                        std::thread::spawn(move || warm.warm());
                        let handler: hook_ipc::channel::ProfileEnvHandler =
                            Arc::new(move |pid, token, gen, admit| {
                                follow.handle_profile_env(token, pid, gen, admit)
                            });
                        handler
                    });
                match hook_ipc::channel::ChannelServer::bind_with(
                    &channel_socket_path,
                    channel_handler,
                    profile_env,
                ) {
                    Ok(server) => {
                        app.manage(server);
                    }
                    Err(e) => {
                        eprintln!(
                            "[tyba] canal shim↔core não ligou ({e}) — `claude` digitado no shell \
                             segue sem jaula/gate automático; o shim é fail-open por construção"
                        );
                    }
                }
            }

            // O socket de controle da CLI (`tyba ls`), irmão do canal acima.
            // Cada pedido relê o estado na hora. Falha em bind não é fatal:
            // a CLI sai com 4 (TYBA não está aberto) e o app segue.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                let control_app = app.handle().clone();
                let control_handler: cli::server::ControlHandler =
                    Arc::new(move |request, connected| {
                        control_dispatch(
                            &control_app,
                            &request,
                            connected,
                            cli::idempotency::Origin::Local,
                        )
                    });
                let events_app = app.handle().clone();
                let remote_app = app.handle().clone();
                let events = cli::server::EventsFeed {
                    // `tyba events -S` (S6b): os eventos de um aparelho
                    // pareado, relidos pelo tailnet.
                    remote: Some(Arc::new(move |server, emit, alive| {
                        tailnet::cli::events(&remote_app, server, emit, alive)
                    })),
                    hub: cli::events::hub().clone(),
                    state: Arc::new(move || {
                        let state = events_app.state::<AppState>();
                        let (generation, layout) = state.layout.versioned_state();
                        (generation, layout, state.sessions.list())
                    }),
                };
                match cli::server::ControlServer::bind_with_events(
                    &cli::resolve_control_socket_path(),
                    control_handler,
                    Some(events),
                ) {
                    Ok(server) => {
                        app.manage(server);
                    }
                    Err(e) => eprintln!("[tyba] socket de controle da CLI não ligou ({e})"),
                }
            }

            spawn_agents_panel_closer(app.handle().clone());
            spawn_parked_expiry(app.handle().clone());

            // Fim de subagente async detectado por arquivo desce a sessão a Idle
            // — mas só se ela ainda estiver segurada em Running (não pisa em
            // AwaitingInput/Exited nem em turno novo já iniciado).
            {
                let state = app.state::<AppState>();
                let coord_sessions = Arc::clone(&state.sessions);
                let coord_store = Arc::clone(&state.store);
                let coord_app = app.handle().clone();
                state
                    .subagents
                    .set_idle_coordinator(Arc::new(move |session, summary| {
                        if coord_sessions
                            .get(session)
                            .is_some_and(|s| matches!(s.status, SessionStatus::Running))
                        {
                            // É aqui que o turno de quem soltou subagentes em
                            // segundo plano fecha de verdade: o `Stop` do
                            // orquestrador veio antes, segurado. Sem o aviso
                            // aqui, "6 subagentes terminaram" passava calado.
                            let body = summary
                                .clone()
                                .unwrap_or_else(|| "Terminou o que tinha pra rodar".into());
                            coord_sessions.set_status(
                                &coord_app,
                                session,
                                SessionStatus::Idle { summary },
                            );
                            agent::prompt_queue::on_signal(
                                &coord_app,
                                session,
                                agent::prompt_queue::Signal::TurnEnded,
                            );
                            agent::session::close_stopped_turn(
                                &coord_app,
                                &coord_sessions,
                                session,
                            );
                            agent::session::notify_native(
                                &coord_app,
                                &coord_sessions,
                                &coord_store,
                                agent::notify::NotifyKind::Done,
                                session,
                                &body,
                            );
                        }
                    }));
            }

            let cwd_tx = reconcile_tx.clone();
            let chips_handle = app.handle().clone();
            app.listen_any(pty::EVENT_CWD_CHANGED, move |event| {
                let _ = cwd_tx.send(());
                // A pasta mudou — numa sessão SSH os chips do servidor mudaram
                // junto (regra 23). O teto de 2 s por sessão mora no canal, não
                // aqui: aqui o evento é barato e a recusa é dele.
                let Ok(id) = serde_json::from_str::<SessionId>(event.payload()) else {
                    return;
                };
                // A checagem de tipo vem ANTES da thread: cwd de sessão local
                // muda a cada prompt, e uma thread por prompt só para descobrir
                // que não há nada a fazer é custo no caminho quente.
                let state = chips_handle.state::<AppState>();
                let kind = state.sessions.get(id).map(|s| s.kind);
                // Shell local: o perfil pela cwd do kernel, a do líder (o OSC
                // é só gatilho e nunca vale como pasta).
                if matches!(kind, Some(SessionKind::Shell)) {
                    if let Some(cwd) = state.pty_pool.leader_pid(id).and_then(repo::process_cwd) {
                        state.sessions.set_cwd_profile(&chips_handle, id, &cwd);
                    }
                }
                if !matches!(kind, Some(SessionKind::Ssh { .. })) {
                    return;
                }
                let app = chips_handle.clone();
                std::thread::spawn(move || {
                    // A leitura do login falhou? Tenta de novo aqui; lida,
                    // `load_remote_command_names` volta sem tocar no servidor.
                    load_remote_command_names(&app, id);
                    emit_remote_chips(&app, id);
                });
            });

            let reconcile_handle = app.handle().clone();
            std::thread::Builder::new()
                .name("repo-reconcile".into())
                .spawn(move || {
                    while reconcile_rx.recv().is_ok() {
                        std::thread::sleep(Duration::from_millis(300));
                        while reconcile_rx.try_recv().is_ok() {}
                        reconcile_repo_watchers(&reconcile_handle);
                    }
                })
                .expect("failed to spawn repo reconcile thread");

            let probe_handle = app.handle().clone();
            std::thread::Builder::new()
                .name("agent-probe".into())
                .spawn(move || loop {
                    std::thread::sleep(agent::process_probe::POLL_INTERVAL);
                    poll_agent_probers(&probe_handle);
                })
                .expect("failed to spawn agent probe thread");

            let ports_handle = app.handle().clone();
            std::thread::Builder::new()
                .name("session-ports".into())
                .spawn(move || loop {
                    std::thread::sleep(services::CHIP_POLL);
                    poll_session_ports(&ports_handle);
                })
                .expect("failed to spawn session ports thread");

            #[cfg(target_os = "macos")]
            if let Some(window) = app.get_webview_window("main") {
                let hidden = window.clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        // Item 21 (Q5): com sessões e outra janela aberta,
                        // ela fica à vista com a pergunta; o diálogo decide.
                        if !window_close_asks(hidden.app_handle(), hidden.label()) {
                            let _ = hidden.hide();
                        }
                    }
                });
            }

            // O ícone do Dock trocado em tempo de execução morre com o processo:
            // a escolha salva volta a cada abertura (no `RunEvent::Ready`).
            app_icon::follow_config(app.handle(), Arc::clone(&app.state::<AppState>().config));

            // Único passo caro que fica: montar o NSMenu é operação de main
            // thread, não há para onde mover.
            let span = boot::Span::start("menu.install");
            let _ = menu::install_fallback(app.handle());
            span.end();

            spawn_boot(
                app.handle().clone(),
                Arc::clone(&store),
                Arc::clone(&sessions),
                Arc::clone(&layout),
                Arc::clone(&pty_pool),
                reconcile_tx,
                boot_gate,
            );

            setup_span.end();
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            boot_snapshot,
            read_clipboard_paste,
            get_app_icon,
            set_app_icon,
            config_warnings,
            warm_shell_gave_up,
            boot_gate,
            agent_binary_available,
            handoff_targets,
            session_handoff_preview,
            session_handoff_open,
            detected_agent,
            create_session,
            session_set_label,
            broadcast_write,
            broadcast_submit,
            connect_host,
            connect_host_group,
            reconnect_ssh,
            list_agent_keys,
            test_host_connection,
            list_hosts,
            ssh_typed_host,
            remote_daemon_hello_list,
            remote_session_create,
            remote_session_open,
            remote_session_detach,
            remote_elsewhere_sessions,
            remote_daemon_states,
            remote_daemon_check,
            remote_daemon_install,
            remote_daemon_remove,
            remote_daemon_end_previous,
            remote_daemon_consent,
            remote_daemon_quiet,
            ssh_typed_prefs,
            ssh_typed_set,
            ssh_typed_deny,
            ssh_typed_allow,
            list_host_groups,
            create_host,
            update_host,
            delete_host,
            list_session_tunnels,
            open_session_tunnel,
            close_session_tunnel,
            create_host_group,
            update_host_group,
            delete_host_group,
            list_account_profiles,
            save_account_profile,
            delete_account_profile,
            account_profile_status,
            account_profile_login,
            account_profile_logout,
            account_profile_public_key,
            resolve_account_profiles,
            write_to_session,
            submit_rich_input,
            set_agent_match_pattern,
            prompt_mentions_sensitive,
            session_bracketed_paste,
            session_remote_chips,
            session_integration,
            remote_agent_without_jail,
            session_rel_path,
            list_worktree_files,
            attach_session,
            detach_session,
            worktree_list,
            worktree_setup_script,
            worktree_set_setup_consent,
            worktree_remove,
            worktree_gc,
            session_diff,
            session_diff_hunks,
            session_conflicts,
            session_conflict_choose,
            session_conflict_mark_resolved,
            session_branches,
            session_fetch,
            session_checkout,
            suggest_commit_message,
            session_branch_diff,
            session_branch_hunks,
            session_turn_diff,
            session_turn_hunks,
            repo_log,
            repo_commit_detail,
            repo_commit_hunks,
            repo_commit_action,
            repo_branch_create,
            repo_log_stats,
            repo_commit_graph_write,
            open_git_log_tab,
            open_pr_list_tab,
            open_pr_tab,
            open_diff_tab,
            open_tunnels_panel,
            open_services_panel,
            services_list,
            services_detail,
            services_processes,
            services_kill,
            services_force_kill,
            services_session_ports,
            services_bring_here,
            services_screen_section,
            services_screen_only_mine,
            services_screen_select,
            open_git_panel,
            open_docker_panel,
            open_history_panel,
            history_runs,
            open_files_panel,
            files_panel_info,
            files_list_dir,
            files_read,
            files_watch_dir,
            files_unwatch_dir,
            files_refresh,
            files_reanchor,
            files_decorations,
            files_open_external,
            files_close,
            files_write,
            files_create,
            files_rename,
            files_delete,
            files_search,
            files_gutter,
            files_edit_begin,
            files_edit_end,
            lsp_status,
            lsp_open,
            lsp_retry,
            lsp_managed_registry,
            lsp_managed_consent,
            lsp_managed_download,
            lsp_managed_use_mine,
            lsp_managed_download_status,
            lsp_change,
            lsp_did_save,
            lsp_close_doc,
            lsp_completion,
            lsp_hover,
            lsp_definition,
            lsp_signature,
            lsp_open_external,
            terminal_open_path_external,
            close_side_view,
            files_screen_activate,
            files_screen_pin,
            files_screen_close,
            files_screen_section,
            files_grep,
            docker_screen_section,
            docker_screen_project,
            docker_screen_hide_stopped,
            docker_screen_show,
            docker_screen_select,
            docker_screen_pane,
            docker_screen_shell,
            docker_list_images,
            docker_list_volumes,
            set_side_view_expanded,
            set_side_view_ratio,
            worktree_stage,
            worktree_unstage,
            worktree_discard,
            worktree_commit,
            worktree_commit_amend,
            worktree_pull,
            worktree_hunk_action,
            worktree_push,
            worktree_merge_preview,
            worktree_merge_materialize,
            worktree_merge_into_base,
            forge_status,
            forge_pr_for_session,
            forge_pr_comments,
            forge_create_pr,
            forge_pr_list,
            forge_workflow_runs,
            forge_pr_page,
            forge_pr_detail,
            forge_pr_review,
            forge_pr_merge,
            forge_pr_checkout,
            forge_pr_open_session,
            forge_workflow_jobs,
            forge_run_log,
            forge_run_rerun,
            session_git_status,
            open_worktree_file,
            repo_snapshots,
            session_cwd,
            resize_session,
            list_sessions,
            session_mark_seen,
            dispose_session,
            request_approval,
            list_approvals,
            resolve_approval,
            list_subagents,
            focus_subagent,
            subagent_transcript,
            subagent_context,
            open_agents_panel,
            toggle_agent_queue,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_status,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_start,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_stop,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_devices,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_revoke,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_drop_device,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_here,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_pair_open,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_pair_dial,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_pair_confirm,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_pair_cancel,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_device_sessions,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_logout,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_reset_pairings,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_label,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            tailnet::commands::tailnet_set_label,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            claude_plugin_status,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            install_claude_plugin,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            uninstall_claude_plugin,
            can_resume_agent_session,
            resume_agent_session,
            resume_shell_conversation,
            dismiss_shell_resume_offer,
            previous_version_sessions,
            other_instance_sessions,
            end_previous_session,
            reopen_shell_tab,
            set_session_profile,
            agents_drawer_list,
            agents_drawer_open,
            agents_drawer_collapse,
            agents_drawer_tab,
            agents_drawer_presence,
            agents_detail_presence,
            agent_repo_config,
            set_agent_config_consent,
            set_app_menu,
            submit_shell_line,
            write_control,
            agent_pause,
            agent_stop_turn,
            toggle_prompt_mode,
            session_prompt_mode,
            session_command,
            session_hook_expected,
            session_shell_boot,
            session_line_echo,
            session_blocks,
            wipe_blocks,
            session_screen_lines,
            focus_session,
            agent_asks,
            dismiss_ask,
            prompt_queue_list,
            prompt_queue_enqueue,
            prompt_queue_remove,
            prompt_queue_reorder,
            prompt_queue_pause,
            prompt_queue_resume,
            prompt_queue_clear,
            search_command_history,
            scan_shell_history_sources,
            import_shell_history,
            suggest_commands,
            complete_path,
            complete_argument,
            suggest_line,
            clear_command_history,
            command_history_total,
            set_history_enabled,
            codex_observer_snapshot,
            agent_stats,
            list_snippets,
            list_recent_folders,
            save_snippet,
            delete_snippet,
            orbit_list_graphs,
            orbit_get_graph,
            orbit_save_graph,
            orbit_delete_graph,
            orbit_list_integrations,
            orbit_save_integration,
            orbit_delete_integration,
            orbit_list_roles,
            orbit_save_role,
            orbit_delete_role,
            orbit_rename_role,
            orbit_list_templates,
            orbit_save_template,
            orbit_rename_template,
            orbit_delete_template,
            orbit_apply_template,
            orbit_group_edit,
            orbit_note_states,
            orbit_note_resolve,
            orbit_note_rewrite,
            orbit_note_reveal,
            diagnostic_mode_get,
            diagnostic_mode_set,
            diagnostic_reveal_logs,
            diagnostic_ipc_error,
            orbit_note_open_editor,
            orbit_note_remove,
            orbit_run_start,
            orbit_run_node,
            orbit_draft_get,
            orbit_draft_set,
            orbit_drafts,
            orbit_compose_files,
            orbit_compose_send,
            orbit_compose_send_group,
            orbit_compose_sensitive,
            orbit_design_element_at,
            orbit_design_freeze,
            orbit_design_discard,
            orbit_design_cut,
            orbit_design_target,
            orbit_clip_info,
            orbit_clip_drop,
            orbit_compose_goes,
            orbit_integration_test,
            orbit_run_stop,
            orbit_run_stop_node,
            orbit_run_discard_node,
            orbit_run_restart_node,
            orbit_run_rerun_group,
            orbit_run_get,
            orbit_node_log,
            orbit_node_log_whole,
            orbit_keep_created,
            orbit_runs_list,
            orbit_terminal_open,
            orbit_interrupted,
            orbit_interrupted_resume,
            orbit_interrupted_resume_all,
            orbit_interrupted_dismiss,
            orbit_terminal_close,
            orbit_service_logs_start,
            orbit_browser_native,
            orbit_var_env_problems,
            orbit_secrets_supported,
            orbit_secret_set,
            orbit_secret_reveal,
            orbit_browser_navigate,
            orbit_browser_view,
            orbit_browser_back,
            orbit_browser_reload,
            orbit_browser_state,
            orbit_browser_preview,
            orbit_browser_retain,
            orbit_browser_clear_data,
            orbit_service_logs_retain,
            orbit_service_probe,
            orbit_service_start,
            orbit_export,
            orbit_import_preview,
            orbit_import_confirm,
            snippet_placeholders,
            notifications_list,
            notifications_mark_read,
            render_snippet,
            run_snippet,
            snippet_ask_preview,
            snippet_suggest,
            snippet_suggest_preview,
            snippet_alias_status,
            snippet_save_suggested,
            snippet_invite_refuse,
            snippet_invite_refusals,
            snippet_invite_unrefuse,
            list_themes,
            get_theme_state,
            set_theme_mode,
            set_theme_slot,
            import_theme,
            layout_state,
            create_workspace,
            list_launch_configs,
            apply_launch_config,
            save_launch_config,
            delete_launch_config,
            launch_config_seed,
            close_workspace,
            activate_workspace,
            rename_workspace,
            set_workspace_color,
            set_workspace_group,
            new_window,
            windows_state,
            window_of_workspace,
            rename_window,
            move_workspace_to_window,
            close_window_plan,
            close_window,
            create_tab,
            close_tab,
            activate_tab,
            move_tab,
            move_workspace,
            open_session_in_tab,
            split_pane,
            close_pane,
            undo_close,
            focus_pane,
            toggle_pane_zoom,
            swap_panes,
            swap_pane_with_neighbor,
            move_pane,
            move_pane_to_tab,
            focus_direction,
            focus_back,
            set_split_ratio,
            get_pref,
            ack_drift_warning,
            app_version,
            app_build_info,
            update_check,
            update_dismiss,
            update_install_and_restart,
            set_pref,
            list_editors,
            list_shells,
            docker_available,
            docker_list_containers,
            open_editor_tab,
            open_diff_content_tab,
            back_tab,
            container_open_tab,
            docker_logs_start,
            docker_container_detail,
            docker_container_stats,
            docker_container_action,
            docker_fs_list,
            docker_fs_read,
            export_redacted,
            export_download,
            lsp_code_actions,
            lsp_symbol_path,
            docker_remove_container,
            docker_container_op,
            docker_panel_usage,
            docker_open_desktop,
            docker_compose_op,
            docker_compose_runs,
            docker_compose_file,
            docker_open_project,
            docker_open_compose_file,
            open_view_tab,
            user_config_path,
            preview_notify_sound,
            open_notification_settings,
            test_notification,
            set_notification_deny_label,
            notification_permission,
            permissions_status,
            cli_install_status,
            cli_install_command,
            cli_uninstall_command,
            cli_install_skill,
            permissions_open,
            permissions_request,
            permissions_reopen_stale,
            permission_helper_view,
            permission_helper_act,
            permission_helper_fit,
            permission_helper_drag,
            permissions_invite,
            list_approved_configs,
            splash::splash_done,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tyba")
        .run(|app_handle, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen {
                has_visible_windows,
                ..
            } = event
            {
                reopen_main_window(app_handle, has_visible_windows);
            }
            if matches!(event, tauri::RunEvent::Ready) {
                if let Some(state) = app_handle.try_state::<AppState>() {
                    app_icon::apply_at_startup(app_handle, &state.config);
                }
            }
            if matches!(event, tauri::RunEvent::Exit) {
                shutdown_for_exit(app_handle);
            }
        });
}

/// O fim do app (`RunEvent::Exit`). Também roda antes do setup NSIS do
/// auto-update no Windows, que sai com `process::exit` sem esse evento
/// ([`update::install`]).
fn shutdown_for_exit(app_handle: &AppHandle) {
    // Antes do `kill_all`: o run fecha como "o TYBA fechou", e a
    // saída dos processos mortos aqui não vira "falhou". O run com
    // agente que segue no daemon fica aberto: o boot o religa.
    // D6: o contêiner que o Orbit subiu só fica de pé se alguma
    // sessão do Orbit segue viva no daemon (sem ele, nenhuma).
    let orbit_survives = app_handle
        .try_state::<orbit::run::SharedRuns>()
        .is_some_and(|runs| runs.close_for_quit());
    // O que esperava o "Desfazer" fecha de vez (killpg), antes do detach.
    parked::end_all(&parked::BOOK, &ParkHands(app_handle));
    if let Some(state) = app_handle.try_state::<AppState>() {
        // S3b: a gravação do layout em segundo plano não
        // sobrevive ao processo — o que está à espera vai agora.
        state.layout.flush_now();
        // O shell reserva não é sessão: não pode seguir vivo no daemon.
        #[cfg(unix)]
        state.sessions.close_warm(&state.pty_pool);
        // D4: o que mora no daemon só desliga — o processo segue
        // lá e o próximo boot o religa (as do Orbit também, ao
        // nó delas: D5).
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        state
            .pty_pool
            .detach_daemon(std::time::Duration::from_millis(500));
        state.pty_pool.kill_all();
        state.docker_logs.stop_all();
    }
    // Spike da proposta 13: nenhum `codex app-server` fica órfão.
    #[cfg(unix)]
    agent::codex_app_server::stop_all();
    if let Some(logs) = app_handle.try_state::<orbit::service::ServiceLogs>() {
        logs.0.stop_all();
    }
    // ⌘Q com nada do Orbit vivo: o contêiner que o Orbit subiu
    // nesta execução do TYBA para; o que já rodava antes não é
    // tocado.
    if let (Some(started), Some(state)) = (
        app_handle.try_state::<orbit::service::StartedContainers>(),
        app_handle.try_state::<AppState>(),
    ) {
        let ids = started.take_for_quit(orbit_survives);
        if !ids.is_empty() {
            if let Err(e) = state.docker.stop_many(&ids) {
                eprintln!("[orbit] parar contêineres do Orbit na saída: {e}");
            }
        }
    }
}

/// Todo `git` que a suíte dispara — helper de teste ou builder de produção
/// (`worktree::git_in*`) — lê só a config do repositório temporário. Sem isto
/// a config global do dono vaza para os testes: `commit.gpgsign=true` com
/// assinatura pelo 1Password faz o commit depender de um agente externo
/// (falha com "agent returned an error" e pode abrir prompt no meio do
/// `cargo test`). Roda antes do `main` do harness, sem thread nenhuma ainda,
/// e só existe no binário de teste: o app real segue com a config do usuário.
#[cfg(test)]
#[ctor::ctor]
fn hermetic_git_config() {
    #[cfg(windows)]
    const NULL: &str = "NUL";
    #[cfg(not(windows))]
    const NULL: &str = "/dev/null";
    std::env::set_var("GIT_CONFIG_GLOBAL", NULL);
    std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
}

#[cfg(test)]
mod hermetic_git_tests {
    #[test]
    fn git_of_the_suite_sees_no_global_or_system_config() {
        let dir = tempfile::tempdir().unwrap();
        let out = crate::worktree::git_in(dir.path())
            .args(["config", "--list", "--show-scope"])
            .output()
            .expect("git config");
        let listed = String::from_utf8_lossy(&out.stdout);
        let leaked: Vec<&str> = listed
            .lines()
            .filter(|l| l.starts_with("global") || l.starts_with("system"))
            .collect();
        assert!(leaked.is_empty(), "config do dono vazou: {leaked:?}");
    }
}

#[cfg(test)]
mod pref_key_tests {
    use super::{config, is_webview_pref_key, read_pref, Store};
    use config::schema::{
        KEY_EXPERIMENTAL_REMOTE_CLI_FULL, KEY_EXPERIMENTAL_TAILNET, KEY_SECURITY_GIT_JAIL,
    };

    /// A chave da jaula do git mora no arquivo sem o prefixo `pref.`: o
    /// interruptor de Configurações lia e gravava por `get_pref`/`set_pref`, e
    /// os dois a recusavam antes de olhar o arquivo.
    #[test]
    fn git_jail_reads_back_what_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let cfg = config::ConfigManager::open(dir.path().join(".tyba"), &store);
        assert_eq!(read_pref(&cfg, &store, KEY_SECURITY_GIT_JAIL), Ok(None));
        // `true`, não `false`: gravar desliga a jaula do processo inteiro, e os
        // outros testes rodam git ao mesmo tempo.
        assert!(is_webview_pref_key(KEY_SECURITY_GIT_JAIL));
        cfg.set(KEY_SECURITY_GIT_JAIL, "true").unwrap();
        assert_eq!(
            read_pref(&cfg, &store, KEY_SECURITY_GIT_JAIL),
            Ok(Some("true".into()))
        );
    }

    /// A chave do shell reserva em Configurações grava no `config.toml`, e é
    /// dele que se lê: uma linha velha no SQLite não liga nada.
    #[test]
    fn warm_shell_is_read_from_and_written_to_the_file() {
        use config::schema::KEY_WARM_SHELL;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".tyba");
        let store = Store::open_in_memory().unwrap();
        let cfg = config::ConfigManager::open(root.clone(), &store);
        store.set_setting(KEY_WARM_SHELL, "true").unwrap();
        assert_eq!(read_pref(&cfg, &store, KEY_WARM_SHELL), Ok(None));
        for (value, line) in [
            ("true", "warm_shell = true"),
            ("false", "warm_shell = false"),
        ] {
            assert!(cfg.set(KEY_WARM_SHELL, value).unwrap().warm_shell);
            assert_eq!(
                read_pref(&cfg, &store, KEY_WARM_SHELL),
                Ok(Some(value.into()))
            );
            let text = std::fs::read_to_string(root.join(config::FILE_NAME)).unwrap();
            assert!(
                text.contains("[experimental]") && text.contains(line),
                "{text}"
            );
        }
    }

    #[test]
    fn generic_pref_commands_reach_nothing_else_outside_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let cfg = config::ConfigManager::open(dir.path().join(".tyba"), &store);
        store.set_setting("remote.consent", "x").unwrap();
        for key in [
            KEY_EXPERIMENTAL_TAILNET,
            KEY_EXPERIMENTAL_REMOTE_CLI_FULL,
            "remote.consent",
        ] {
            assert!(!is_webview_pref_key(key), "{key}");
            assert!(read_pref(&cfg, &store, key).is_err(), "{key}");
        }
    }
}

#[cfg(test)]
mod terminal_path_external_tests {
    use super::local_file_outside_root;

    #[test]
    fn accepts_an_existing_absolute_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.md");
        std::fs::write(&file, "x").unwrap();
        let real = local_file_outside_root(file.to_str().unwrap()).unwrap();
        assert_eq!(real, file.canonicalize().unwrap());
    }

    #[test]
    fn refuses_relative_missing_and_directory_paths() {
        let dir = tempfile::tempdir().unwrap();
        assert!(local_file_outside_root("src/app.ts").is_err());
        assert!(local_file_outside_root(dir.path().join("nope.md").to_str().unwrap()).is_err());
        assert!(local_file_outside_root(dir.path().to_str().unwrap()).is_err());
    }

    #[test]
    fn opens_a_home_relative_path_once_expanded_and_refuses_it_raw() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("notes.md"), "x").unwrap();
        assert!(local_file_outside_root("~/notes.md").is_err());
        let expanded = crate::files::expand_local_home("~/notes.md", Some(home.path()));
        assert_eq!(
            local_file_outside_root(&expanded).unwrap(),
            home.path().join("notes.md").canonicalize().unwrap()
        );
        // Home de outro usuário não expande: continua relativo, recusado.
        let other = crate::files::expand_local_home("~outro/notes.md", Some(home.path()));
        assert!(local_file_outside_root(&other).is_err());
    }
}

#[cfg(test)]
mod tests {

    /// Revisão do ede81d94 (B6): o `send` de um host remoto não trava o
    /// daqui nem o de outro host; no mesmo pane, um por vez, venha de onde
    /// vier.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn send_slots_are_per_origin_and_per_pane() {
        use cli::idempotency::Origin;
        let slots = SendSlots::default();
        let h1 = Origin::Relay { host_id: "h1" };
        let remote = slots.claim(h1, "pane-a").expect("vaga do h1");
        assert!(slots.claim(h1, "pane-b").is_none(), "um por host");
        let local = slots.claim(Origin::Local, "pane-b").expect("o daqui segue");
        assert!(
            slots
                .claim(Origin::Relay { host_id: "h2" }, "pane-c")
                .is_some(),
            "outro host segue"
        );
        assert!(
            slots
                .claim(Origin::Relay { host_id: "h2" }, "pane-a")
                .is_none(),
            "o mesmo pane, de outra origem"
        );
        drop(local);
        drop(remote);
        assert!(
            slots.claim(Origin::Local, "pane-a").is_some(),
            "as vagas voltam"
        );
    }
    use super::*;

    /// O boot depois de uma queda: encerra o que a instância morta guardou,
    /// deixa o da viva (e a linha dela no banco), e sem saber de quem é, com
    /// outra instância aberta, não mata nada.
    #[test]
    fn end_parked_left_behind_ends_only_a_dead_instance() {
        let store = session::store::Store::open_in_memory().unwrap();
        let owner = |pid: u32| parked::Owner {
            pid,
            start: Some(7),
        };
        let (dead, alive) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let entries = parked::with_own(Vec::new(), &owner(1), &[dead]);
        let entries = parked::with_own(entries, &owner(2), &[alive]);
        let unknown = uuid::Uuid::new_v4();
        let mut all = entries.clone();
        all.push(parked::Entry {
            owner: None,
            sessions: vec![unknown],
        });
        store
            .set_setting(parked::KEY_PARKED, &serde_json::to_string(&all).unwrap())
            .unwrap();
        let liveness = |o: &parked::Owner| {
            if o.pid == 2 {
                parked::Alive::Yes
            } else {
                parked::Alive::No
            }
        };

        let mut ended = Vec::new();
        end_parked_left_behind_with(&store, liveness, || true, |id| ended.push(id));
        assert_eq!(ended, [dead], "nem a viva nem a de dono desconhecido");
        let left = parked::parse_entries(&store.get_setting(parked::KEY_PARKED).unwrap().unwrap());
        assert_eq!(left.len(), 2);
        assert!(left.iter().any(|e| e.sessions == [alive]));

        // Sem outra instância aberta: o de dono desconhecido também vai.
        let mut ended = Vec::new();
        end_parked_left_behind_with(&store, liveness, || false, |id| ended.push(id));
        assert_eq!(ended, [unknown]);
        let left = parked::parse_entries(&store.get_setting(parked::KEY_PARKED).unwrap().unwrap());
        assert_eq!(left, [entries[1].clone()]);
    }

    /// A tela trata o "último pane da sessão" pelo código, nunca pelo texto.
    #[test]
    fn layout_ui_error_gives_the_screen_stable_codes() {
        let pane = uuid::Uuid::new_v4();
        assert_eq!(
            layout_ui_error(layout::LayoutError::LastPaneOfWorkspace(pane)).code,
            "layout.last_pane_of_workspace"
        );
        assert_eq!(
            layout_ui_error(layout::LayoutError::NotASplit(pane)).code,
            "layout.not_a_split"
        );
        let other = layout_ui_error(layout::LayoutError::SamePane(pane));
        assert_eq!(other.code, "layout.failed");
        assert!(other.params["detail"].contains(&pane.to_string()));
    }

    /// Gate do R2 (C1, marca velha): as marcas de "outro TYBA" e de
    /// "desanexada" seguem a aba, e abrir de novo limpa as duas.
    #[test]
    fn marcas_da_aba_de_host_seguem_abrir_desanexar_e_fechar() {
        let id = uuid::Uuid::new_v4();
        let mut marks = RemoteMarks::default();
        marks.opened(id, true);
        assert!(marks.elsewhere.contains(&id));
        marks.detaching(id);
        assert!(marks.is_detached(id), "a sonda tardia só solta");
        assert!(!marks.elsewhere.contains(&id));
        marks.opened(id, false);
        assert!(!marks.is_detached(id), "de volta aqui: fechar encerra lá");
        assert!(!marks.elsewhere.contains(&id), "sozinha não tem faixa");
        marks.opened(id, true);
        marks.closed(id);
        assert!(
            !marks.elsewhere.contains(&id),
            "fechada não deixa marca velha"
        );
        assert!(!marks.is_detached(id));
    }

    /// "Reconectar" numa aba do boot aberta em outro TYBA: a volta anexa
    /// e a aba ganha a faixa e a confirmação de fechar (decisão 5), sem
    /// perder a marca de desanexada.
    #[test]
    fn a_volta_com_outro_cliente_la_poe_a_marca_de_outro_tyba() {
        let id = uuid::Uuid::new_v4();
        let mut marks = RemoteMarks::default();
        marks.came_back(id, false);
        assert!(!marks.elsewhere.contains(&id), "sozinha não tem faixa");
        marks.came_back(id, true);
        assert!(marks.elsewhere.contains(&id), "outro TYBA anexado lá");

        let gone = uuid::Uuid::new_v4();
        marks.detaching(gone);
        marks.came_back(gone, true);
        assert!(marks.is_detached(gone), "a sonda tardia segue só soltando");
    }

    /// Gate do #490 (dono, 2026-12-01): o shell da grade que o "Encerrar
    /// todas as sessões" derrubou fica na aba mostrando o fim — layout igual,
    /// sessão no banco. O que saiu sozinho (`exit`) fecha a aba, como antes.
    /// Conta o layout, não só o pool.
    #[test]
    fn a_shell_ended_by_the_owner_keeps_its_tab_and_one_that_exits_closes_it() {
        let store = Arc::new(session::store::Store::open_in_memory().unwrap());
        let sessions = session::SessionManager::new(Arc::clone(&store));
        let layout = layout::LayoutManager::new(Arc::clone(&store));
        let pool: SharedPtyPool = Arc::new(pty::PtyPool::new());
        let (ended, exited) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        layout.create_workspace("ws", None, ended).unwrap();
        let pane = layout.pane_of_session(ended).unwrap();
        layout
            .split_pane(pane, layout::SplitKind::H, exited)
            .unwrap();

        let ending = EndingAll::default();
        ending.mark([ended]);
        let changed = retire_exited_shell(
            &sessions,
            &pool,
            &layout,
            ended,
            &SessionKind::Shell,
            ending.take(ended),
        );
        assert!(!changed);
        assert!(
            layout.pane_of_session(ended).is_some(),
            "a aba do encerrado ficou"
        );

        let changed = retire_exited_shell(
            &sessions,
            &pool,
            &layout,
            exited,
            &SessionKind::Shell,
            ending.take(exited),
        );
        assert!(changed);
        assert!(
            layout.pane_of_session(exited).is_none(),
            "a do `exit` fechou"
        );
        assert!(layout.pane_of_session(ended).is_some());
        assert!(!ending.take(ended), "a marca vale uma vez");
    }

    /// Gate do #499: a aba da grade viva noutro daemon que não é deste app
    /// oferecer (`held`: ligada a outro app, ou de versão mais nova) não é
    /// aba morta — não reabre (o que a esquecia do banco, e o app dono a
    /// mataria depois como órfã) e o checkpoint dela fica.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_tab_held_by_another_daemon_is_not_treated_as_dead() {
        let [here, offered, held, unknown] = std::array::from_fn(|_| uuid::Uuid::new_v4());
        let grid_alive = std::collections::HashSet::from([here]);
        let previous = [daemon::previous::Previous::for_test(
            vec![offered],
            vec![held, unknown],
        )];
        let attached = uuid::Uuid::new_v4();
        let grid_alive = grid_alive.into_iter().chain([attached]).collect();
        let keep = boot_keep(&grid_alive, &[attached].into(), &previous, |id| {
            id != unknown
        });
        assert_eq!(keep.previous_tabs, [offered].into());
        assert_eq!(keep.kept_tabs, [here, attached, offered, held].into());
        assert_eq!(keep.spared_checkpoints, [here, attached, held].into());
        assert_eq!(
            keep.elsewhere_tabs,
            [attached, held].into(),
            "abertas em outro TYBA"
        );
    }

    /// v6 + D5: o boot separa o que o daemon tem. Aba da grade ligada a outro
    /// app (outra instância da mesma versão, no mesmo daemon e banco) não
    /// religa, mas também não conta como morta; a que saiu é aba morta, como
    /// antes. A do Orbit vai ao run com a marca, viva ou não; o da grade que
    /// não é de ninguém aqui (sem sessão, sem varredura, sem app ligado) é
    /// órfão (D6).
    /// Gate da D6 fatia 2: o órfão só morre com o banco do disco, lido, da
    /// pasta padrão do perfil, sem outra instância, e nunca a sessão que
    /// alguma execução não conseguiu gravar.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn orphans_die_only_when_the_database_can_vouch_for_it() {
        let (a, b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let orphans = [a, b];
        let trust = OrphanTrust {
            sessions_read: true,
            on_disk: true,
            default_data_dir: true,
        };
        let none = std::collections::HashSet::new();
        let unsaved_b = std::collections::HashSet::from([b]);
        assert_eq!(
            orphans_to_kill(&orphans, trust, Some(&none), || false),
            vec![a, b]
        );
        assert_eq!(
            orphans_to_kill(&orphans, trust, Some(&unsaved_b), || false),
            vec![a]
        );
        for broken in [
            OrphanTrust {
                sessions_read: false,
                ..trust
            },
            // Banco de memória (o do disco não abriu): nada morre.
            OrphanTrust {
                on_disk: false,
                ..trust
            },
            // `TYBA_DATA_DIR` próprio: outra pasta, o mesmo daemon.
            OrphanTrust {
                default_data_dir: false,
                ..trust
            },
        ] {
            assert!(orphans_to_kill(&orphans, broken, Some(&none), || false).is_empty());
        }
        assert!(orphans_to_kill(&orphans, trust, None, || false).is_empty());
        assert!(orphans_to_kill(&orphans, trust, Some(&none), || true).is_empty());
    }

    /// Gate da S2b-1: a régua do boot para gravar no registro do daemon é a
    /// dos órfãos. Banco em memória ou sessões não lidas: não confia.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_boot_trusts_the_registry_only_with_the_database_read_from_disk() {
        let memory = session::store::Store::open_in_memory().unwrap();
        assert!(!OrphanTrust::of_boot(&memory, true).holds());
        let dir = tempfile::tempdir().unwrap();
        let disk = session::store::Store::open(&dir.path().join("tyba.db")).unwrap();
        assert!(!OrphanTrust::of_boot(&disk, false).holds());
        assert_eq!(
            OrphanTrust::of_boot(&disk, true).holds(),
            std::env::var_os("TYBA_DATA_DIR").is_none()
        );
    }

    /// R2 bloco 6 (decisões 6 e 8): a aba de host religa sozinha só com o
    /// "Retomar" do arranque e host que não pede senha.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_host_tab_comes_back_alone_only_with_resume_and_no_password() {
        use session::StartupMode::{Fresh, KeepLayout, Resume};
        let (a1, a2, b, gone) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let detached = vec![
            (a1, "senha".to_string()),
            (a2, "senha".to_string()),
            (b, "chave".to_string()),
            (gone, "apagado".to_string()),
        ];
        let alias_of = |h: &str| (h != "apagado").then(|| format!("{h}-alias"));
        let checks = std::cell::Cell::new(0);
        let plan = remote_boot_plan(Resume, &detached, alias_of, |alias| {
            checks.set(checks.get() + 1);
            alias == "senha-alias"
        });
        assert_eq!(
            plan,
            vec![(a1, false), (a2, false), (b, true), (gone, true)]
        );
        assert_eq!(checks.get(), 2, "um `ssh -O check` por host, não por aba");
        for mode in [KeepLayout, Fresh] {
            let plan = remote_boot_plan(mode, &detached, alias_of, |_| {
                checks.set(checks.get() + 1);
                false
            });
            assert!(plan.iter().all(|(_, alone)| !alone));
        }
        assert_eq!(checks.get(), 2, "sem \"Retomar\", nenhum `ssh -O check`");
    }

    /// Aba de um aparelho do tailnet (T7): nunca procura alias nem pergunta
    /// senha; volta sozinha no "Retomar".
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_tailnet_tab_comes_back_alone_without_an_ssh_check() {
        use session::StartupMode::{Fresh, Resume};
        let t = uuid::Uuid::new_v4();
        let detached = vec![(t, format!("tailnet:{}", "ab".repeat(32)))];
        let asked = std::cell::Cell::new(0);
        let alias_of = |_: &str| Some("would-ask".to_string());
        let plan = remote_boot_plan(Resume, &detached, alias_of, |_| {
            asked.set(asked.get() + 1);
            true
        });
        assert_eq!(plan, vec![(t, true)]);
        assert_eq!(asked.get(), 0);
        let plan = remote_boot_plan(Fresh, &detached, alias_of, |_| true);
        assert_eq!(plan, vec![(t, false)]);
    }

    /// O painel de arquivos nunca resolve pelo disco daqui uma sessão que
    /// vive no daemon de outro computador (SSH R2 ou tailnet; regra 25).
    #[test]
    fn the_files_panel_refuses_a_session_on_another_computer() {
        let tailnet = SessionKind::Remote {
            host_id: format!("tailnet:{}", "ab".repeat(32)),
        };
        let ssh = SessionKind::Remote {
            host_id: "host-1".into(),
        };
        assert!(files_root_refused(&tailnet).is_some());
        assert!(files_root_refused(&ssh).is_some());
        assert!(files_root_refused(&SessionKind::Shell).is_none());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_boot_sorts_the_daemon_ptys_and_skips_another_instances() {
        use daemon::protocol::{PtyInfo, Sweep};
        let info = |sweep: Sweep, attached: bool| PtyInfo {
            label: None,
            id: uuid::Uuid::new_v4(),
            pid: Some(1),
            cols: 80,
            rows: 24,
            exited: None,
            // Todo pane desta máquina nasce com o token (sintético aqui).
            meta: Some(daemon::protocol::Opaque("token-sintetico".into())),
            sweep,
            attached,
        };
        let grid_free = info(Sweep::Never, false);
        let grid_other = info(Sweep::Never, true);
        let orbit_free = info(Sweep::OnKill, false);
        let orbit_other = info(Sweep::OnKillAndExit, true);
        let stranger = info(Sweep::Never, false);
        let stranger_held = info(Sweep::Never, true);
        let stranger_gone = PtyInfo {
            exited: Some(None),
            ..info(Sweep::Never, false)
        };
        let grid_gone = PtyInfo {
            exited: Some(Some(0)),
            ..info(Sweep::Never, false)
        };
        let grid_gone_other = PtyInfo {
            exited: Some(Some(0)),
            ..info(Sweep::Never, true)
        };
        let orbit_gone = PtyInfo {
            exited: Some(Some(1)),
            ..info(Sweep::OnKill, false)
        };
        // R2 bloco 6: aberta aqui por um TYBA de outra máquina (sem `meta`),
        // desanexada (o ⌘Q de lá) — viva ou já encerrada.
        let foreign = PtyInfo {
            meta: None,
            ..info(Sweep::Never, false)
        };
        let foreign_gone = PtyInfo {
            meta: None,
            exited: Some(Some(0)),
            ..info(Sweep::Never, false)
        };
        let known = [
            grid_free.id,
            grid_other.id,
            grid_gone.id,
            grid_gone_other.id,
        ];
        let sorted = sort_boot_ptys(
            vec![
                grid_free.clone(),
                grid_other.clone(),
                orbit_free.clone(),
                orbit_other.clone(),
                stranger.clone(),
                stranger_held,
                stranger_gone.clone(),
                grid_gone.clone(),
                grid_gone_other,
                orbit_gone.clone(),
                foreign.clone(),
                foreign_gone.clone(),
            ],
            |id| known.contains(&id),
        );
        assert_eq!(sorted.grid, vec![grid_free.clone()]);
        assert_eq!(
            sorted.grid_alive,
            std::collections::HashSet::from([grid_free.id, grid_other.id])
        );
        assert_eq!(
            sorted.orbit,
            std::collections::HashMap::from([
                (orbit_free.id.to_string(), false),
                (orbit_other.id.to_string(), true),
                // Saiu com o app fechado: religa para o nó fechar pela saída.
                (orbit_gone.id.to_string(), false),
            ])
        );
        // A aba que saiu sai da tabela do daemon (D6); a de outro app, não.
        assert_eq!(sorted.grid_gone, vec![grid_gone.id]);
        // Sem sessão e sem app ligado, vivo ou não: órfão. O ligado a outro
        // app é da outra instância (a sessão dela pode não estar no banco
        // que este boot leu).
        let mut orphans = sorted.grid_orphans.clone();
        orphans.sort();
        let mut want = vec![stranger.id, stranger_gone.id];
        want.sort();
        assert_eq!(orphans, want);
        // A sessão de outra máquina não é órfã daqui, nem aba desta grade.
        for theirs in [foreign.id, foreign_gone.id] {
            assert!(!sorted.grid_orphans.contains(&theirs));
            assert!(!sorted.grid_alive.contains(&theirs));
            assert!(!sorted.grid_gone.contains(&theirs));
        }
    }

    /// Gate do bloco 6: host = esta máquina. A aba de host deste banco
    /// aparece na lista do daemon local (mesmo socket), viva ou encerrada:
    /// o boot da grade não a religa, não a esquece nem a mata.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_boot_of_the_local_grid_never_takes_a_host_session() {
        use daemon::protocol::{PtyInfo, Sweep};
        let info = |exited| PtyInfo {
            label: None,
            id: uuid::Uuid::new_v4(),
            pid: None,
            cols: 80,
            rows: 24,
            exited,
            meta: None,
            sweep: Sweep::Never,
            attached: false,
        };
        let (alive, ended) = (info(None), info(Some(Some(0))));
        let remote = SessionKind::Remote {
            host_id: "h1".into(),
        };
        let kinds =
            std::collections::HashMap::from([(alive.id, remote.clone()), (ended.id, remote)]);
        let known = |id| local_grid_knows(kinds.get(&id));
        let sorted = sort_boot_ptys(vec![alive.clone(), ended.clone()], known);
        assert_eq!(sorted, BootPtys::default());
        assert!(local_grid_knows(Some(&SessionKind::Shell)));
        assert!(!local_grid_knows(None));
    }

    /// Gate do bloco 6: no ⌘Q a saída da aba de host é `Quit` (o
    /// `session_exited` para e não grava `Exited`); fora dele, saída. A aba
    /// local nunca passa por aqui.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_host_exit_during_quit_is_not_written_as_ended() {
        let remote = SessionKind::Remote {
            host_id: "h1".into(),
        };
        let pool = pty::PtyPool::new();
        let id = uuid::Uuid::new_v4();
        assert_eq!(
            host_exit_of(&pool, &remote, id),
            Some(pty::HostExit::Exited)
        );
        pool.detach_daemon(std::time::Duration::from_millis(10));
        assert_eq!(host_exit_of(&pool, &remote, id), Some(pty::HostExit::Quit));
        assert_eq!(host_exit_of(&pool, &SessionKind::Shell, id), None);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn at_boot_a_host_session_open_in_another_tyba_stays_with_it() {
        assert!(boot_leaves_it(true, true));
        assert!(!boot_leaves_it(true, false));
        assert!(!boot_leaves_it(false, true), "o Reconectar anexa");
    }

    /// Fechar a aba de uma sessão de host caída: pelo link de pé só se o
    /// daemon dele é o da queda (ou a queda não o soube); senão, `kill_one`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn closing_a_dropped_host_tab_kills_through_the_live_link_only_on_the_same_daemon() {
        use daemon::client::DaemonId;
        let (a, b) = (DaemonId::of_hello(1), DaemonId::of_hello(2));
        assert!(kills_through_link(Some(a), Some(a)));
        assert!(kills_through_link(Some(a), None), "queda sem daemon");
        assert!(
            !kills_through_link(Some(a), Some(b)),
            "outro daemon: kill_one"
        );
        assert!(!kills_through_link(None, Some(a)), "sem link: kill_one");
        assert!(!kills_through_link(None, None), "sem link: kill_one");
    }

    /// Nó Terminal (sessão efêmera): o histórico dele responde, o mais
    /// recente primeiro — o item que o ↑ escolhe. Sessão que não é efêmera:
    /// `None`, e quem responde é só o banco.
    #[test]
    fn own_history_hits_answer_for_the_ephemeral_session_most_recent_first() {
        let id = uuid::Uuid::new_v4().to_string();
        assert!(own_history_hits(
            Some(&id),
            "",
            None,
            None,
            &history::HistoryFilter::default(),
            8,
            history::Ordem::Recencia,
        )
        .is_none());
        assert!(own_history_hits(
            None,
            "",
            None,
            None,
            &history::HistoryFilter::default(),
            8,
            history::Ordem::Recencia,
        )
        .is_none());

        history::LIVE.open(&id);
        let own = |query: &str| {
            own_history_hits(
                Some(&id),
                query,
                None,
                None,
                &history::HistoryFilter::default(),
                8,
                history::Ordem::Recencia,
            )
            .unwrap()
            .into_iter()
            .map(|hit| hit.command)
            .collect::<Vec<_>>()
        };
        assert!(own("").is_empty(), "nó sem comando: nada a escolher");
        for (at, command) in [(1, "cargo build"), (2, "ls"), (3, "cargo test")] {
            history::LIVE.remember(history::CommandRecord {
                session_id: id.clone(),
                cwd: None,
                command: command.into(),
                exit_code: Some(0),
                started_at_ms: at,
                duration_ms: Some(1),
                host_id: None,
            });
        }
        assert_eq!(own(""), ["cargo test", "ls", "cargo build"]);
        assert_eq!(own("cargo"), ["cargo test", "cargo build"]);
        history::LIVE.close(&id);
    }

    /// Subshell `(cd ../web && claude)`: o agente roda noutra pasta que o
    /// shell. A pasta da sessão é a do agente; agente morto, a do shell;
    /// nenhum dos dois, nenhuma.
    #[cfg(unix)]
    #[test]
    fn foreground_cwd_prefers_the_agent_over_the_shell() {
        use std::process::{Command, Stdio};

        let base = std::env::temp_dir().join(format!("tyba-fg-cwd-{}", uuid::Uuid::new_v4()));
        let (shell_dir, agent_dir) = (base.join("api"), base.join("web"));
        std::fs::create_dir_all(&shell_dir).unwrap();
        std::fs::create_dir_all(&agent_dir).unwrap();
        let spawn_in = |dir: &std::path::Path| {
            Command::new("sh")
                .arg("-c")
                .arg("read _ || sleep 5")
                .current_dir(dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .expect("spawn")
        };
        let mut shell = spawn_in(&shell_dir);
        let mut agent = spawn_in(&agent_dir);
        let canon = |p: Option<std::path::PathBuf>| p.map(|p| std::fs::canonicalize(p).unwrap());

        let with_agent = canon(foreground_cwd(Some(agent.id()), Some(shell.id())));
        let _ = agent.kill();
        let _ = agent.wait();
        let agent_gone = canon(foreground_cwd(Some(agent.id()), Some(shell.id())));
        let _ = shell.kill();
        let _ = shell.wait();
        let none = foreground_cwd(Some(agent.id()), Some(shell.id()));

        assert_eq!(with_agent, Some(std::fs::canonicalize(&agent_dir).unwrap()));
        assert_eq!(agent_gone, Some(std::fs::canonicalize(&shell_dir).unwrap()));
        assert_eq!(none, None);
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn split_without_live_source_keeps_the_requested_cwd() {
        let requested = Some(std::path::PathBuf::from("/repo/root"));
        let source = Some(std::path::PathBuf::from("/repo/web"));
        assert_eq!(inherited_shell_cwd(requested.clone(), None), requested);
        assert_eq!(inherited_shell_cwd(None, None), None);
        assert_eq!(inherited_shell_cwd(requested, source.clone()), source);
    }

    /// A régua do pane em `session_foreground_cwd`: o agente na frente e
    /// rodando dá a pasta dele; suspenso, em segundo plano ou sem como
    /// conferir, a do shell.
    #[cfg(unix)]
    #[test]
    fn session_cwd_follows_the_agent_only_in_front_and_running() {
        use std::process::{Command, Stdio};

        let base = std::env::temp_dir().join(format!("tyba-front-{}", uuid::Uuid::new_v4()));
        let (shell_dir, agent_dir) = (base.join("api"), base.join("web"));
        std::fs::create_dir_all(&shell_dir).unwrap();
        std::fs::create_dir_all(&agent_dir).unwrap();
        let spawn_in = |dir: &std::path::Path| {
            Command::new("sh")
                .arg("-c")
                .arg("read _ || sleep 5")
                .current_dir(dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .expect("spawn")
        };
        let mut shell = spawn_in(&shell_dir);
        let mut agent = spawn_in(&agent_dir);
        let (s, a) = (shell.id(), agent.id());
        let cwd = |in_front: Option<bool>| {
            foreground_cwd(front_agent(Some(a), |_| in_front), Some(s))
                .map(|p| std::fs::canonicalize(p).unwrap())
        };
        let wait_stopped = |want: bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while repo::process_stopped(a) != Some(want) {
                assert!(std::time::Instant::now() < deadline, "estado do agente");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };

        let in_front = cwd(Some(true));
        let background = cwd(Some(false));
        let unknown = cwd(None);
        unsafe { libc::kill(a as libc::pid_t, libc::SIGSTOP) };
        wait_stopped(true);
        let suspended = cwd(Some(true));
        unsafe { libc::kill(a as libc::pid_t, libc::SIGCONT) };
        wait_stopped(false);
        let resumed = cwd(Some(true));

        for child in [&mut agent, &mut shell] {
            let _ = child.kill();
            let _ = child.wait();
        }
        let (web, api) = (
            Some(std::fs::canonicalize(&agent_dir).unwrap()),
            Some(std::fs::canonicalize(&shell_dir).unwrap()),
        );
        std::fs::remove_dir_all(&base).ok();
        assert_eq!(in_front, web, "na frente e rodando");
        assert_eq!(background, api, "em segundo plano");
        assert_eq!(unknown, api, "sem como conferir");
        assert_eq!(suspended, api, "suspenso");
        assert_eq!(resumed, web, "retomado");
    }

    /// Reabrir (Permissões do Mac): a pasta do processo, se existe; senão a
    /// da sessão, se existe; senão nenhuma ($HOME). Cada uma conferida sozinha.
    #[test]
    fn reopen_cwd_falls_back_one_existing_dir_at_a_time() {
        let live = tempfile::tempdir().unwrap();
        let saved = tempfile::tempdir().unwrap();
        let gone = live.path().join("gone");
        let p = |d: &std::path::Path| Some(d.to_path_buf());
        assert_eq!(first_dir([p(live.path()), p(saved.path())]), p(live.path()));
        assert_eq!(first_dir([p(&gone), p(saved.path())]), p(saved.path()));
        assert_eq!(first_dir([None, p(saved.path())]), p(saved.path()));
        assert_eq!(first_dir([p(&gone), None]), None);
        assert_eq!(first_dir([None, p(&gone)]), None);
    }

    /// Sem troca no layout, a sessão nova sai e a velha fica.
    #[test]
    fn failed_swap_discards_the_fresh_session_not_the_old() {
        let disposed = std::cell::RefCell::new(Vec::new());
        let ok = swap_or_discard(
            || Err::<(), _>("sem pane"),
            || disposed.borrow_mut().push("old"),
            || disposed.borrow_mut().push("fresh"),
        );
        assert!(!ok);
        assert_eq!(*disposed.borrow(), vec!["fresh"]);

        disposed.borrow_mut().clear();
        let ok = swap_or_discard(
            || Ok::<(), &str>(()),
            || disposed.borrow_mut().push("old"),
            || disposed.borrow_mut().push("fresh"),
        );
        assert!(ok);
        assert_eq!(*disposed.borrow(), vec!["old"]);
    }

    fn host_form(alias: &str) -> crate::ssh::HostInput {
        crate::ssh::HostInput {
            integration_enabled: true,
            alias: alias.into(),
            hostname: format!("{alias}.example.test"),
            port: None,
            username: Some("root".into()),
            identity_file: None,
            proxy_jump: None,
            group_id: None,
            color: None,
            notes: None,
            tunnels: Vec::new(),
            auth_method: crate::ssh::AuthMethod::Auto,
            agent_key: None,
        }
    }

    #[test]
    fn host_que_o_ssh_recusa_nao_chega_ao_banco_nem_ao_tyba_conf() {
        let store = Store::open_in_memory().unwrap();
        let home = tempfile::tempdir().unwrap();
        let conf = home.path().join(".ssh/config.d/tyba.conf");
        save_new_host(&store, Some(home.path()), host_form("bom"), None, &|| {}).unwrap();
        let before = std::fs::read_to_string(&conf).unwrap();

        let mut ruim = host_form("ruim");
        ruim.port = Some(0);
        let err = save_new_host(&store, Some(home.path()), ruim, None, &|| {}).unwrap_err();
        assert_eq!(err.code, "ssh.config_invalid");
        assert_eq!(
            store.load_hosts().unwrap().len(),
            1,
            "a linha não pode entrar"
        );
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), before);

        let mut editado = store.load_hosts().unwrap().remove(0);
        editado.port = Some(0);
        let err = save_host(&store, Some(home.path()), editado, None, &|| {}).unwrap_err();
        assert_eq!(err.code, "ssh.config_invalid");
        assert_eq!(store.load_hosts().unwrap()[0].port, None);
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), before);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn forget_daemon_in(store: &Store) -> impl Fn(&str) -> Result<(), crate::error::AppError> + '_ {
        move |id| crate::remote::flow::forget_with(store, &|_, _, _| {}, id)
    }

    /// Re-gate do #512 (1): destino mudado esquece o consentimento antes de
    /// gravar, mesmo quando a gravação falha; outra edição não esquece.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn editar_destino_do_host_esquece_o_daemon_antes_de_gravar() {
        use crate::remote::state::{self, Consent};
        let store = Store::open_in_memory().unwrap();
        let home = tempfile::tempdir().unwrap();
        let host = save_new_host(&store, Some(home.path()), host_form("d"), None, &|| {}).unwrap();
        let forget = forget_daemon_in(&store);
        let always = || state::update(&store, &host.id, |h| h.consent = Consent::Always).unwrap();
        let kept = || state::load(&store).contains_key(&host.id);

        always();
        let mut notes = host.clone();
        notes.notes = Some("só nota".into());
        edit_host(&store, Some(home.path()), notes, None, &|| {}, &forget).unwrap();
        assert!(kept(), "nota não muda o servidor");

        // Destino novo com porta inválida: a gravação falha, e "Sempre" já
        // não vale.
        let mut moved = host.clone();
        moved.hostname = "outro.exemplo".into();
        moved.port = Some(0);
        let err = edit_host(&store, Some(home.path()), moved, None, &|| {}, &forget).unwrap_err();
        assert_eq!(err.code, "ssh.config_invalid");
        assert!(!kept());

        always();
        let mut user = host.clone();
        user.username = Some("outro".into());
        edit_host(&store, Some(home.path()), user, None, &|| {}, &forget).unwrap();
        assert!(!kept());
    }

    /// Gate do R2 (S3): "Não avisar em <host>" era para aquele servidor;
    /// destino mudado ou host apagado volta a avisar. Nota não muda nada.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn destino_mudado_volta_a_avisar_do_guarda_corpo() {
        let store = Store::open_in_memory().unwrap();
        let home = tempfile::tempdir().unwrap();
        let host = save_new_host(&store, Some(home.path()), host_form("g"), None, &|| {}).unwrap();
        let forget = |_: &str| Ok(());
        let key = guard_quiet_key(&host.id);
        let seen_key = guard_hooked_seen_key(&host.id);
        let quiet = || store.get_setting(&key).unwrap().is_some_and(|v| v == "1");
        let seen = || {
            store
                .get_setting(&seen_key)
                .unwrap()
                .is_some_and(|v| v == "1")
        };
        store.set_setting(&key, "1").unwrap();
        store.set_setting(&seen_key, "1").unwrap();

        let mut notes = host.clone();
        notes.notes = Some("só nota".into());
        edit_host(&store, Some(home.path()), notes, None, &|| {}, &forget).unwrap();
        assert!(quiet(), "nota não muda o servidor");
        assert!(seen());

        let mut moved = host.clone();
        moved.hostname = "outro.exemplo".into();
        edit_host(&store, Some(home.path()), moved, None, &|| {}, &forget).unwrap();
        assert!(!quiet(), "servidor novo, aviso de volta");
        assert!(!seen(), "servidor novo, faixa verde de volta");

        store.set_setting(&key, "1").unwrap();
        store.set_setting(&seen_key, "1").unwrap();
        remove_host_and_daemon(&store, &host.id, &forget).unwrap();
        assert!(!quiet(), "host apagado não deixa a chave");
        assert!(!seen());
    }

    /// Re-gate do #518 (2): destino mudado esquece antes E depois de gravar
    /// (o que ligou no meio, pelo destino antigo, também sai).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn editar_destino_esquece_de_novo_depois_de_gravar() {
        let store = Store::open_in_memory().unwrap();
        let home = tempfile::tempdir().unwrap();
        let host = save_new_host(&store, Some(home.path()), host_form("e"), None, &|| {}).unwrap();
        let seen = std::cell::RefCell::new(Vec::new());
        let forget = |id: &str| {
            let saved = store
                .load_hosts()
                .unwrap()
                .into_iter()
                .find(|h| h.id == id)
                .unwrap()
                .hostname;
            seen.borrow_mut().push(saved);
            Ok(())
        };
        let mut moved = host.clone();
        moved.hostname = "novo.exemplo".into();
        edit_host(&store, Some(home.path()), moved, None, &|| {}, &forget).unwrap();
        assert_eq!(
            *seen.borrow(),
            [host.hostname.clone(), "novo.exemplo".to_string()]
        );

        seen.borrow_mut().clear();
        let mut notes = store.load_hosts().unwrap().remove(0);
        notes.notes = Some("só nota".into());
        edit_host(&store, Some(home.path()), notes, None, &|| {}, &forget).unwrap();
        assert!(seen.borrow().is_empty());
    }

    /// Re-gate do #512 (3): apagar esquece o daemon antes de tirar o host
    /// do banco; se esquecer falha, o host fica.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn apagar_host_esquece_o_daemon_antes() {
        use crate::remote::state::{self, Consent};
        let store = Store::open_in_memory().unwrap();
        let home = tempfile::tempdir().unwrap();
        let host = save_new_host(&store, Some(home.path()), host_form("x"), None, &|| {}).unwrap();
        state::update(&store, &host.id, |h| h.consent = Consent::Always).unwrap();

        let failing = |_: &str| Err(crate::error::AppError::new("remote.state_failed"));
        assert!(remove_host_and_daemon(&store, &host.id, &failing).is_err());
        assert_eq!(store.load_hosts().unwrap().len(), 1, "o host fica");

        remove_host_and_daemon(&store, &host.id, &forget_daemon_in(&store)).unwrap();
        assert!(store.load_hosts().unwrap().is_empty());
        assert!(!state::load(&store).contains_key(&host.id));
    }

    #[test]
    fn so_a_gravacao_bem_sucedida_avisa_que_os_hosts_mudaram() {
        let store = Store::open_in_memory().unwrap();
        let home = tempfile::tempdir().unwrap();
        let notices = std::cell::Cell::new(0);
        let written = || notices.set(notices.get() + 1);

        save_new_host(&store, Some(home.path()), host_form("a"), None, &written).unwrap();
        assert_eq!(notices.get(), 1);

        let dup = save_new_host(&store, Some(home.path()), host_form("a"), None, &written);
        assert_eq!(dup.unwrap_err().code, "ssh.alias_duplicate");
        let mut ruim = host_form("b");
        ruim.port = Some(0);
        let invalid = save_new_host(&store, Some(home.path()), ruim, None, &written);
        assert_eq!(invalid.unwrap_err().code, "ssh.config_invalid");
        assert_eq!(notices.get(), 1, "falha de validação não avisa");

        let mut edited = store.load_hosts().unwrap().remove(0);
        edited.username = Some("outro".into());
        save_host(&store, Some(home.path()), edited, None, &written).unwrap();
        assert_eq!(notices.get(), 2);
    }

    #[test]
    fn host_com_metodo_invalido_devolve_o_erro_do_contrato() {
        let store = Store::open_in_memory().unwrap();
        let home = tempfile::tempdir().unwrap();
        let code = |form: crate::ssh::HostInput| {
            save_new_host(&store, Some(home.path()), form, None, &|| {})
                .unwrap_err()
                .code
        };
        let mut form = host_form("a");
        form.auth_method = crate::ssh::AuthMethod::File;
        form.identity_file = Some(" ".into());
        assert_eq!(code(form), "ssh.identity_file_required");
        let mut form = host_form("b");
        form.auth_method = crate::ssh::AuthMethod::Password;
        form.identity_file = Some("/k".into());
        assert_eq!(code(form), "ssh.auth_fields_conflict");
        let mut form = host_form("c");
        form.auth_method = crate::ssh::AuthMethod::Agent;
        form.agent_key = Some(crate::ssh::AgentKey {
            public_key: crate::ssh::agent_keys::tests::synthetic_key(1),
            name: "k".into(),
            fingerprint: "SHA256:forjada".into(),
        });
        assert_eq!(code(form), "ssh.agent_key_invalid");
        assert!(store.load_hosts().unwrap().is_empty());
    }

    #[test]
    fn host_de_agente_instala_o_pub_e_guarda_a_chave_conferida() {
        let store = Store::open_in_memory().unwrap();
        let home = tempfile::tempdir().unwrap();
        let public_key = format!(
            "{} comentario",
            crate::ssh::agent_keys::tests::synthetic_key(8)
        );
        let mut form = host_form("vps");
        form.auth_method = crate::ssh::AuthMethod::Agent;
        form.agent_key = Some(crate::ssh::AgentKey {
            fingerprint: crate::ssh::agent_keys::fingerprint_of(&public_key).unwrap(),
            public_key,
            name: "Chave".into(),
        });
        let saved = save_new_host(&store, Some(home.path()), form, None, &|| {}).unwrap();
        let key = saved.agent_key.clone().unwrap();
        assert_eq!(
            key.public_key,
            crate::ssh::agent_keys::tests::synthetic_key(8)
        );
        assert_eq!(store.load_hosts().unwrap()[0].agent_key, Some(key.clone()));
        let pub_file = home.path().join(format!(
            ".ssh/config.d/tyba-keys/{}.pub",
            crate::ssh::config::key_file_stem(&key.fingerprint)
        ));
        assert!(pub_file.exists());
    }

    /// `openssl ` sozinho é pergunta, não linha pela metade.
    ///
    /// É o caminho do pedido "o que dá para fazer com `openssl`": o token está
    /// vazio, e é o PREFIXO que carrega o comando. Se esta função devolvesse o
    /// comando vazio aqui, a consulta à base sairia sem `command` e a lista
    /// abriria sem nada — que era o sintoma relatado.
    #[test]
    fn comando_sozinho_com_espaco_ainda_e_o_comando() {
        assert_eq!(
            command_and_scope("openssl "),
            ("openssl".to_string(), String::new())
        );
    }

    /// Caminho absoluto responde pelo nome do binário.
    ///
    /// Quem digita `/usr/bin/openssl ` está pedindo `openssl` — e a base é
    /// indexada por nome. Sem o `rsplit('/')`, a consulta procuraria um comando
    /// chamado `/usr/bin/openssl` e voltaria vazia.
    #[test]
    fn caminho_absoluto_responde_pelo_nome_do_binario() {
        assert_eq!(
            command_and_scope("/usr/bin/openssl "),
            ("openssl".to_string(), String::new())
        );
    }

    /// Dentro de um subcomando, o escopo é o que já foi escolhido.
    #[test]
    fn o_escopo_acumula_o_que_ja_foi_escolhido() {
        assert_eq!(
            command_and_scope("docker container "),
            ("docker".to_string(), "container".to_string())
        );
    }

    fn sugestao(command: &str, kind: &'static str) -> CommandSuggestion {
        CommandSuggestion {
            command: command.to_string(),
            failed: false,
            kind,
            label: None,
        }
    }

    /// O segredo de um snippet entra na redação antes do PTY: o que o bloco
    /// e o histórico gravam (ambos passam pelo `redact`) sai sem ele, mesmo
    /// sendo um token que nenhum padrão reconhece. Duas execuções com valores
    /// diferentes redigem os dois.
    #[test]
    fn segredo_do_snippet_sai_redigido_do_bloco_e_do_historico() {
        let _global = crate::session::prints::TEST_LOCK.lock();
        let first = "tok-falso-snippet-aaaa1111";
        let second = "tok-falso-snippet-bbbb2222";
        for value in [first, second] {
            crate::session::prints::remember(value);
        }
        for value in [first, second] {
            let line =
                format!("curl -H \"Authorization: Bearer {value}\" https://api.exemplo.dev/v1");
            let stored = crate::session::redact::redact(&line);
            assert!(!stored.contains(value), "{stored}");
            assert!(stored.contains(crate::session::redact::REDACTION_MARK));
        }
    }

    /// O pedido de segredo atravessa a fronteira como `{"ask": …}`, ao lado
    /// das strings `sent`/`incomplete` que o front já conhece.
    #[test]
    fn shell_submit_ask_serializa_para_o_front() {
        let ask = super::ShellSubmit::Ask(super::SnippetAsk {
            snippet_id: "s".into(),
            name: "pedido".into(),
            description: None,
            command: "curl {{token}}".into(),
            fields: vec![crate::snippet::AskField {
                name: "token".into(),
                secret: true,
                value: String::new(),
            }],
            source: crate::snippet::Source::Repo,
            repo: Some("loja".into()),
        });
        let json = serde_json::to_value(&ask).unwrap();
        assert_eq!(json["ask"]["snippetId"], "s");
        assert_eq!(json["ask"]["source"], "repo");
        assert_eq!(json["ask"]["repo"], "loja");
        assert_eq!(json["ask"]["fields"][0]["secret"], true);
        assert_eq!(
            serde_json::to_value(super::ShellSubmit::Sent).unwrap(),
            "sent"
        );
    }

    /// O último executado fica em primeiro — é ele que encosta na caixa e que
    /// o ↑ escolhe. Snippet vinha antes e tomava esse lugar.
    #[test]
    fn historico_vem_antes_do_snippet_e_o_snippet_repetido_sai() {
        let out = history_then_snippets(
            vec![
                sugestao("ls -la", "history"),
                sugestao("make deploy", "history"),
            ],
            vec![
                sugestao("make deploy", "snippet"),
                sugestao("kubectl get pods", "snippet"),
            ],
            8,
        );
        let ordem: Vec<(&str, &str)> = out.iter().map(|s| (s.command.as_str(), s.kind)).collect();
        assert_eq!(
            ordem,
            vec![
                ("ls -la", "history"),
                ("make deploy", "history"),
                ("kubectl get pods", "snippet"),
            ]
        );
    }

    #[test]
    fn o_limite_corta_o_snippet_antes_do_historico() {
        let out = history_then_snippets(
            vec![sugestao("a", "history"), sugestao("b", "history")],
            vec![sugestao("c", "snippet")],
            2,
        );
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|s| s.kind == "history"));
    }

    /// Flag digitada antes do subcomando não vira escopo.
    ///
    /// `git --no-pager log ` continua sendo `log` dentro de `git`. Sem o filtro,
    /// o escopo viraria `--no-pager log` e não casaria com nada na base — a
    /// lista fecharia justamente para quem digitou mais.
    #[test]
    fn flag_antes_do_subcomando_nao_vira_escopo() {
        assert_eq!(
            command_and_scope("git --no-pager log "),
            ("git".to_string(), "log".to_string())
        );
    }

    /// Guarda de compilação, não teste: os dois comandos abaixo esperam o boot,
    /// e comando síncrono roda na main thread. Devolvê-los para `fn` congela o
    /// webview por até `BOOT_WAIT` em quem apertar ⌘T na fresta entre o splash
    /// desistir (4 s) e o boot terminar — a regressão que este `assert_future`
    /// impede de voltar em silêncio.
    ///
    /// O `apply_launch_config` está aqui por espera **própria**: ele chama
    /// `wait_for_boot` na primeira linha, porque precisa do layout carregado
    /// para decidir entre reusar e criar workspace. Antes só herdava a espera do
    /// `create_session` de cada slot, e a leitura do layout ficava do lado
    /// errado dela.
    ///
    /// Os dois de worktree entraram pelo mesmo motivo, com o defeito virado ao
    /// contrário: eles não travam nada, mas decidem o que **apagar** a partir de
    /// `sessions.list()`. Com a lista ainda vazia, o `remove` não vê a sessão
    /// viva que a guarda existe para proteger e o `gc` acha que todo worktree
    /// gerenciado é órfão.
    #[allow(dead_code)]
    fn comandos_que_esperam_o_boot_seguem_assincronos(
        app: AppHandle,
        window: tauri::Window,
        state: State<'_, AppState>,
        opts: CreateSessionOpts,
        id: launch_config::LaunchConfigId,
        path: String,
    ) {
        // Uma chamada por comando, e não uma tupla de `impl Future`: a tupla
        // cresce a cada comando que entra no conjunto e o `type_complexity` do
        // clippy passa a reclamar. O `T` fixo em cada chamada mantém a guarda no
        // mesmo lugar — prende o tipo do `Output`, e um `fn` síncrono devolvendo
        // `Result` não é `Future` nenhum.
        fn assert_future<T>(_: impl std::future::Future<Output = T>) {}

        assert_future::<Result<Session, String>>(create_session(app.clone(), state.clone(), opts));
        assert_future::<Result<AppliedLaunchConfig, String>>(apply_launch_config(
            app,
            window,
            state.clone(),
            id,
            None,
            80,
            24,
        ));
        assert_future::<Result<(), String>>(worktree_remove(state.clone(), path, false, false));
        assert_future::<Result<worktree::GcReport, String>>(worktree_gc(state));
    }

    /// A irmã da guarda acima, para o OUTRO portão.
    ///
    /// `submit_shell_line` espera o shell abrir o editor de linha dele. Voltar
    /// a ser síncrono não quebraria compilação em lugar nenhum, e nenhum teste
    /// falharia por comando não executado — ele executa. O que volta é o eco
    /// cru da injeção no topo da sessão e o atraso de um `.zshrc` inteiro entre
    /// o Enter e o comando. Defeito que não quebra teste é o que esta guarda
    /// existe para prender.
    #[allow(dead_code)]
    fn comandos_que_esperam_o_shell_seguem_assincronos(
        state: State<'_, AppState>,
        id: SessionId,
        text: String,
    ) {
        fn assert_future<T>(_: impl std::future::Future<Output = T>) {}

        assert_future::<Result<super::ShellSubmit, String>>(submit_shell_line(state, id, text));
    }

    /// `ls \` + Enter deixa o shell no `PS2`, e quem digita o resto é a linha
    /// do TYBA. Se a linha vazia sumisse no core, não haveria como fechar a
    /// continuação: o shell ficaria esperando para sempre.
    #[test]
    fn linha_vazia_ainda_chega_ao_shell_como_enter() {
        for bracketed in [true, false] {
            assert_eq!(
                super::shell_line_bytes("", bracketed).unwrap(),
                b"\x1b=\n".to_vec()
            );
            assert_eq!(
                super::shell_line_bytes("   ", bracketed).unwrap(),
                b"\x1b=\n".to_vec()
            );
        }
    }

    /// O Enter só vira quebra de linha onde o comando inteiro poderá sair
    /// depois como UM bracketed paste, e nunca no meio de uma continuação.
    #[test]
    fn comando_pela_metade_espera_so_com_bracketed_e_fora_do_ps2() {
        assert!(super::shell_line_waits("ls \\", true, false));
        assert!(super::shell_line_waits("echo 'a", true, false));
        assert!(!super::shell_line_waits("ls -la", true, false));
        // bash 3.2: sem bracketed paste o shell continua decidindo no `PS2`.
        assert!(!super::shell_line_waits("ls \\", false, false));
        // No `PS2` o texto é o resto: `"` aqui FECHA as aspas de antes.
        assert!(!super::shell_line_waits("fim\"", true, true));
    }

    #[test]
    fn linha_com_texto_vai_limpa_embrulhada_e_com_enter() {
        assert_eq!(
            super::shell_line_bytes("echo oi \\", false).unwrap(),
            b"\x1b=echo oi \\\n".to_vec()
        );
        let bytes = super::shell_line_bytes("echo oi", true).unwrap();
        assert!(bytes.starts_with(b"\x1b=\x1b[200~"), "{bytes:?}");
        assert!(bytes.ends_with(b"\x1b[201~\n"), "{bytes:?}");
    }

    /// O `None` do layout antes do boot não é "não existe", é "ainda não li":
    /// `state.layout` só é populado pelo `load_remapped` da thread de boot, e
    /// até lá `workspace_of_launch_config` responde `None` para toda
    /// configuração — inclusive as que já têm workspace. Tratar isso como
    /// ausência faz o `apply_launch_config` criar um SEGUNDO workspace para a
    /// mesma launch config.
    #[test]
    fn layout_nao_carregado_nao_autoriza_criar_workspace() {
        assert_eq!(decide_launch_reuse(false, None), LaunchReuse::Unknown);
    }

    /// O contrapeso do teste acima: com o layout carregado, "não achei" volta a
    /// significar "não existe". Sem este, recusar sempre passaria.
    #[test]
    fn layout_carregado_e_sem_workspace_autoriza_criar() {
        assert_eq!(decide_launch_reuse(true, None), LaunchReuse::Create);
    }

    /// Achar é prova positiva, e o portão fechado não a desfaz. Existe a fresta
    /// entre o `load_remapped` e o `mark_ready` em que o layout já está lido e o
    /// portão ainda não abriu; recusar o reuso ali criaria a duplicata que a
    /// recusa existe para evitar.
    #[test]
    fn workspace_encontrado_dispensa_o_portao() {
        let ws = uuid::Uuid::new_v4();
        assert_eq!(decide_launch_reuse(false, Some(ws)), LaunchReuse::Reuse(ws));
    }

    #[test]
    fn workspace_encontrado_com_layout_carregado_e_reusado() {
        let ws = uuid::Uuid::new_v4();
        assert_eq!(decide_launch_reuse(true, Some(ws)), LaunchReuse::Reuse(ws));
    }

    /// Pânico na thread de boot não pode deixar o portão fechado: fechado para
    /// sempre é o splash desistindo em 4 s, o app sem sessões e sem layout, e
    /// todo comando de escrita pagando `BOOT_WAIT` — falha vestida de lentidão.
    ///
    /// O pânico impresso no output destes dois testes é esperado, e o hook fica
    /// como está de propósito: silenciá-lo é `set_hook` global, que numa suíte
    /// paralela pode vazar para outro teste e engolir a mensagem de uma falha
    /// de verdade.
    #[test]
    fn panico_no_boot_abre_o_portao_e_reporta() {
        let gate = boot::BootGate::new();
        let failed = guard_boot(&gate, || panic!("restore explodiu"));

        assert!(gate.is_ready());
        assert_eq!(failed.as_deref(), Some("restore explodiu"));
    }

    /// Depois do `mark_ready` o arranque já cumpriu o contrato — o que roda ali
    /// é manutenção. Reportar "o app não carregou" por causa dela seria mentira.
    #[test]
    fn panico_depois_do_ready_nao_vira_falha_de_boot() {
        let gate = boot::BootGate::new();
        let failed = guard_boot(&gate, || {
            gate.mark_ready();
            panic!("gc de worktree explodiu");
        });

        assert!(gate.is_ready());
        assert_eq!(failed, None);
    }

    #[test]
    fn boot_sem_panico_nao_reporta_falha() {
        let gate = boot::BootGate::new();
        let failed = guard_boot(&gate, || gate.mark_ready());
        assert!(gate.is_ready());
        assert_eq!(failed, None);
    }

    /// O evento sozinho não basta: `spawn_boot` começa a thread dentro do
    /// `.setup()`, antes de o webview carregar, e o `listen()` do Tauri é
    /// assíncrono. Um pânico dentro do `ssh::config::materialize` ou do
    /// `sessions.restore()` dispara em milissegundos, antes de o listener
    /// existir, e o core não reemite. A mensagem retida no portão é o que o
    /// `boot_snapshot` devolve para quem perdeu o evento.
    #[test]
    fn a_falha_do_boot_continua_legivel_depois_do_evento() {
        let gate = boot::BootGate::new();
        let failed = guard_boot(&gate, || panic!("materialize explodiu"));

        assert_eq!(failed.as_deref(), Some("materialize explodiu"));
        assert_eq!(
            gate.failure().map(|f| f.message).as_deref(),
            Some("materialize explodiu")
        );
    }

    #[test]
    fn boot_sem_panico_nao_deixa_falha_no_portao() {
        let gate = boot::BootGate::new();
        let _ = guard_boot(&gate, || gate.mark_ready());
        assert_eq!(gate.failure(), None);
    }

    /// Mesma razão de `panico_depois_do_ready_nao_vira_falha_de_boot`: o que
    /// roda depois do `mark_ready` é manutenção, e um banner de "o app não
    /// carregou" por causa dela seria mentira — inclusive no snapshot.
    #[test]
    fn panico_depois_do_ready_nao_aparece_no_snapshot() {
        let gate = boot::BootGate::new();
        let _ = guard_boot(&gate, || {
            gate.mark_ready();
            panic!("gc de worktree explodiu");
        });
        assert_eq!(gate.failure(), None);
    }

    fn empty_boot_loaded() -> BootLoaded {
        BootLoaded {
            sessions: Vec::new(),
            layout: layout::LayoutState {
                workspaces: Vec::new(),
                active_workspace: None,
            },
        }
    }

    /// O poll do boot roda a cada ~150ms **enquanto o boot não termina**, e o
    /// front descarta tudo que não venha `ready`. Cada tick que lê prefs, sessões
    /// e layout paga o `Mutex<Connection>` e os locks de sessão/layout que a
    /// thread de boot está usando naquele exato instante para `restore` e
    /// `drain_checkpoints`: quem espera o boot terminar não pode ser quem o
    /// atrasa. Contar as leituras é o que prova que o portão fechado responde de
    /// graça — a economia não aparece em nenhuma asserção sobre o payload.
    #[test]
    fn a_closed_gate_answers_without_reading_any_state() {
        let gate = boot::BootGate::new();
        let reads = std::cell::Cell::new(0u32);

        for _ in 0..10 {
            let snapshot = boot_gate_snapshot(&gate, || {
                reads.set(reads.get() + 1);
                empty_boot_loaded()
            });
            assert!(!snapshot.ready);
            assert!(snapshot.loaded.is_none());
        }

        assert_eq!(reads.get(), 0, "o poll leu estado que o front descarta");
    }

    /// O contrapeso do teste acima: sem ele, um retorno cedo incondicional —
    /// que nunca entregaria sessão nem layout — passaria igual.
    #[test]
    fn an_open_gate_reads_the_state_once() {
        let gate = boot::BootGate::new();
        gate.mark_ready();
        let reads = std::cell::Cell::new(0u32);

        let snapshot = boot_gate_snapshot(&gate, || {
            reads.set(reads.get() + 1);
            empty_boot_loaded()
        });

        assert!(snapshot.ready);
        assert!(snapshot.loaded.is_some());
        assert_eq!(reads.get(), 1);
    }

    /// O retorno cedo não pode engolir a notícia da falha: ela é a única segunda
    /// via do `app://boot-failed`, que dispara antes de o listener do front
    /// existir. E não engole porque não chega a ser o portador — `mark_failed`
    /// grava a mensagem e abre o portão sob o mesmo lock, então toda falha sai
    /// por aqui, pelo caminho `ready: true`, com o payload junto.
    #[test]
    fn a_dead_boot_thread_reports_through_the_gate_snapshot() {
        let gate = boot::BootGate::new();
        gate.mark_failed("restore explodiu");

        let snapshot = boot_gate_snapshot(&gate, empty_boot_loaded);

        assert!(snapshot.ready);
        assert_eq!(
            snapshot.boot_failure.map(|f| f.message).as_deref(),
            Some("restore explodiu")
        );
        assert!(snapshot.loaded.is_some());
    }

    /// Boot em andamento não é falha: `bootFailure` nulo com `ready: false` é o
    /// caso normal do poll, e reportá-lo viraria banner de "o app não carregou"
    /// em cima de um app que está carregando.
    #[test]
    fn a_pending_boot_is_not_a_failure() {
        let gate = boot::BootGate::new();
        let snapshot = boot_gate_snapshot(&gate, empty_boot_loaded);
        assert!(!snapshot.ready);
        assert_eq!(snapshot.boot_failure, None);
    }

    /// O banco degradado é conhecido no `.setup()`, antes de a thread de boot
    /// começar, e registrá-lo não abre o portão — o estado ainda vai carregar.
    /// O retorno cedo do poll é por onde essa notícia chega, então ele não pode
    /// engoli-la: o `loaded` continua ausente (não há o que entregar), mas a
    /// falha viaja.
    #[test]
    fn a_degraded_store_reports_before_the_gate_opens() {
        let gate = boot::BootGate::new();
        gate.note_failure("o banco de sessões não abriu");

        let snapshot = boot_gate_snapshot(&gate, empty_boot_loaded);

        assert!(!snapshot.ready);
        assert!(snapshot.loaded.is_none());
        assert_eq!(
            snapshot.boot_failure.map(|f| f.message).as_deref(),
            Some("o banco de sessões não abriu")
        );
    }

    /// E continua reportando depois que o boot termina bem — que é o caso real
    /// do banco degradado: o arranque completa, e o que falta falta porque o
    /// banco não tinha para dar.
    #[test]
    fn a_degraded_store_still_reports_after_a_clean_boot() {
        let gate = boot::BootGate::new();
        gate.note_failure("o banco de sessões não abriu");
        let failed = guard_boot(&gate, || gate.mark_ready());

        // Não houve pânico: quem reporta é o campo do portão, não o retorno.
        assert_eq!(failed, None);
        let snapshot = boot_gate_snapshot(&gate, empty_boot_loaded);
        assert!(snapshot.ready);
        assert_eq!(
            snapshot.boot_failure.map(|f| f.message).as_deref(),
            Some("o banco de sessões não abriu")
        );
    }

    /// O caminho de pânico tem de deixar o app no mesmo estado observável do
    /// caminho feliz — e o pontapé da reconciliação faz parte dele. Sem este
    /// `send`, a thread `repo-reconcile` fica parada no `recv()` e os chips de
    /// branch e de diff nunca se preenchem, em cima de um app que já perdeu as
    /// sessões, até que um `EVENT_CWD_CHANGED` qualquer chegue por acaso.
    #[test]
    fn a_dead_boot_still_kicks_the_reconciler() {
        let app = tauri::test::mock_app();
        let (tx, rx) = std::sync::mpsc::channel::<()>();

        finish_failed_boot(
            app.handle(),
            &tx,
            boot::Failure {
                kind: boot::FailureKind::BootThreadDied,
                message: "restore explodiu".into(),
            },
        );

        assert!(
            rx.try_recv().is_ok(),
            "o ramo de falha do boot não cutucou o canal de reconciliação"
        );
    }

    fn git_in_test(dir: &std::path::Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        assert!(ok, "git {args:?} falhou em {}", dir.display());
    }

    /// Repositório de verdade num temp: `repo::toplevel` chama o binário do git,
    /// e um fixture de mentira não distinguiria "existe" de "sumiu" — que é
    /// exatamente a distinção sob teste.
    fn temp_repo() -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!("tyba-roots-{}", uuid::Uuid::new_v4()));
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in_test(&repo, &["init", "-q", "-b", "main"]);
        git_in_test(&repo, &["config", "user.email", "t@t.com"]);
        git_in_test(&repo, &["config", "user.name", "t"]);
        // Assinatura desligada, como nos outros fixtures de git do repo. Com
        // `commit.gpgsign` ligado no global — e é o caso de quem assina com
        // 1Password ou chave em hardware —, o `git commit` daqui vai ao agente
        // e pendura o teste esperando uma aprovação que ninguém vai dar.
        git_in_test(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git_in_test(&repo, &["add", "-A"]);
        git_in_test(&repo, &["commit", "-qm", "init"]);
        repo
    }

    /// Um processo de verdade no pool, no id da sessão: `sh -c script`.
    #[cfg(unix)]
    fn pane_running(
        pool: &pty::PtyPool,
        app: &tauri::App<tauri::test::MockRuntime>,
        id: SessionId,
        script: &str,
    ) {
        let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(script);
        pool.spawn(
            app.handle().clone(),
            id,
            cmd,
            None,
            None,
            80,
            24,
            &SessionKind::Shell,
            Box::new(|| {}),
        )
        .expect("spawn");
    }

    fn profile_in(id: &str, dir: &std::path::Path) -> account_profile::AccountProfile {
        account_profile::AccountProfile {
            id: id.into(),
            name: id.into(),
            color: account_profile::ProfileColor::Green,
            folders: vec![format!("{}/*", dir.display())],
            git_access: account_profile::GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: vec![],
        }
    }

    /// `set_session_profile`, a decisão: perfil que já vale só troca o modo
    /// (`Unchanged`), com algo rodando no pane pergunta (`NeedsConfirm`),
    /// `force` reabre, aba de agente e perfil que não existe são recusados.
    /// Processos de verdade num PTY; pastas e perfis sintéticos num temp.
    #[cfg(unix)]
    #[test]
    fn set_session_profile_decides_unchanged_confirm_and_force() {
        use session::ProfileMode;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let store = Arc::new(session::store::Store::open_in_memory().unwrap());
        for (i, id) in ["acme", "pessoal"].iter().enumerate() {
            std::fs::create_dir_all(root.join(id).join("app")).unwrap();
            store
                .upsert_account_profile(&profile_in(id, &root.join(id)), i as i64)
                .unwrap();
        }
        let acme_app = root.join("acme/app");
        let shell = |profile: &str| {
            let mut s = agent_session(uuid::Uuid::new_v4(), None);
            s.kind = SessionKind::Shell;
            s.cwd = Some(acme_app.clone());
            s.profile = store
                .load_account_profiles()
                .unwrap()
                .into_iter()
                .find(|p| p.id == profile)
                .map(|p| p.to_ref());
            s
        };
        let (idle, busy, background) = (shell("acme"), shell("acme"), shell("acme"));
        let fixed = session::Session {
            profile_mode: ProfileMode::Manual {
                id: Some("acme".into()),
            },
            ..shell("acme")
        };
        let agent = agent_session(uuid::Uuid::new_v4(), None);
        for s in [&idle, &busy, &background, &fixed, &agent] {
            store.upsert_session(s).unwrap();
        }
        let sessions = session::SessionManager::new(Arc::clone(&store));
        sessions.restore().unwrap();

        let app = tauri::test::mock_app();
        let pool = pty::PtyPool::new();
        // `exec`: o dash do Ubuntu deixaria o `sleep` como filho do `sh`, e
        // filho do líder conta como job em segundo plano.
        pane_running(&pool, &app, idle.id, "exec sleep 60");
        // Com controle de job, o `sleep` toma o terminal: um `vim` na frente.
        pane_running(&pool, &app, busy.id, "set -m; sleep 60; sleep 60");
        // O job em segundo plano (`npm run dev &`): o líder tem um filho.
        pane_running(&pool, &app, background.id, "sleep 60 & sleep 60");
        pane_running(&pool, &app, fixed.id, "exec sleep 60");
        let leader = pool.leader_pid(busy.id);
        // Teto folgado nas duas esperas daqui: o `sh` do pane sobe o job
        // quando a máquina deixa, e se a espera vence antes disso o plano
        // sai `Reopen` em vez de perguntar.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while pool.foreground_group(busy.id) == leader && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }

        let manual = |id: &str| ProfileMode::Manual {
            id: Some(id.into()),
        };
        let plan = |id, mode: &ProfileMode, force| {
            plan_profile_switch(&sessions, &pool, id, mode, force, Some(&acme_app))
        };
        // O perfil que já vale: fixo nele, ou Automático na pasta dele.
        for id in [idle.id, busy.id] {
            assert_eq!(
                plan(id, &manual("acme"), false).unwrap(),
                ProfileSwitch::Unchanged
            );
            assert_eq!(
                plan(id, &ProfileMode::Auto, false).unwrap(),
                ProfileSwitch::Unchanged
            );
        }
        // Outro perfil: o shell sozinho reabre; com um job na frente, pergunta.
        assert_eq!(
            plan(idle.id, &manual("pessoal"), false).unwrap(),
            ProfileSwitch::Reopen
        );
        assert_eq!(
            plan(idle.id, &ProfileMode::Manual { id: None }, false).unwrap(),
            ProfileSwitch::Reopen
        );
        assert!(matches!(
            plan(busy.id, &manual("pessoal"), false).unwrap(),
            ProfileSwitch::NeedsConfirm { .. }
        ));
        assert_eq!(
            plan(busy.id, &manual("pessoal"), true).unwrap(),
            ProfileSwitch::Reopen
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !pool.leader_pid(background.id).is_some_and(has_children)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(
            plan(background.id, &manual("pessoal"), false).unwrap(),
            ProfileSwitch::NeedsConfirm { .. }
        ));
        // Manual → Automático reabre mesmo com o mesmo perfil efetivo: sem
        // reabrir, o gancho não existe.
        assert_eq!(
            plan(fixed.id, &ProfileMode::Auto, false).unwrap(),
            ProfileSwitch::Reopen
        );
        assert_eq!(
            plan(fixed.id, &manual("acme"), false).unwrap(),
            ProfileSwitch::Unchanged
        );
        // Recusas.
        let code = |r: Result<ProfileSwitch, AppError>| r.unwrap_err().code;
        assert_eq!(
            code(plan(agent.id, &manual("acme"), false)),
            "session.profile_agent"
        );
        assert_eq!(
            code(plan(idle.id, &manual("sumiu"), true)),
            "account_profile.not_found"
        );
        assert_eq!(
            code(plan(idle.id, &manual("../acme"), true)),
            "account_profile.not_found"
        );
        assert_eq!(
            code(plan(uuid::Uuid::new_v4(), &ProfileMode::Auto, false)),
            "session.not_found"
        );
        pool.kill_all();
    }

    /// A troca de perfil recusa como o "Abrir shell": sessão noutro TYBA ou
    /// numa versão anterior, com os mesmos erros.
    #[test]
    fn profile_switch_refuses_like_reopen_shell_tab() {
        let store = Arc::new(session::store::Store::open_in_memory().unwrap());
        let sessions = session::SessionManager::new(store);
        let app = tauri::test::mock_app();
        let (here, elsewhere, previous) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        sessions.set_elsewhere([elsewhere].into_iter().collect());
        assert_eq!(reopen_refusal(app.handle(), &sessions, here), Ok(()));
        assert_eq!(
            reopen_refusal(app.handle(), &sessions, elsewhere),
            Err(ELSEWHERE_REFUSAL)
        );
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let left = daemon::previous::Left::default();
            left.set(Vec::new(), [previous].into_iter().collect());
            app.manage(left);
            assert_eq!(
                reopen_refusal(app.handle(), &sessions, previous),
                Err(PREVIOUS_VERSION_REFUSAL)
            );
        }
        let _ = previous;
    }

    /// O host do gancho com o pane de verdade e a home e o `prepare` de
    /// teste: nada toca a home de quem roda a suíte.
    #[cfg(unix)]
    struct TestFollowHost {
        core: CoreFollowHost,
        home: std::path::PathBuf,
        leader: u32,
    }

    #[cfg(unix)]
    impl account_profile::follow::FollowHost for TestFollowHost {
        fn session_for_token(
            &self,
            token: &str,
            peer_pid: u32,
        ) -> Option<account_profile::follow::FollowSession> {
            // O mesmo caminho do `CoreFollowHost`, com o líder fixo: o peer
            // aqui é o próprio processo da suíte, filho do líder escolhido.
            self.core.sessions.follow_session(
                token,
                peer_pid,
                |_| Some(self.leader),
                repo::process_parent,
            )
        }
        fn profiles(&self) -> Vec<account_profile::AccountProfile> {
            self.core.profiles()
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            Some(self.home.clone())
        }
        fn login_env(&self) -> std::collections::HashMap<String, String> {
            std::collections::HashMap::new()
        }
        fn prepare(&self, _profile: &account_profile::AccountProfile) {}
    }

    /// Ponta a ponta no canal, com o `ProfileFollow` de verdade: o cliente
    /// (`profile_env_records`, o mesmo do `tyba _profile-env`) pergunta com o
    /// token de um pane Automático e recebe o perfil da pasta do processo,
    /// lida do kernel. Token desconhecido, pane Manual e peer que não
    /// descende do líder são recusados. Mede o p95 do pedido.
    #[cfg(unix)]
    #[test]
    fn profile_env_end_to_end_with_the_real_follow() {
        use session::ProfileMode;
        let tmp = tempfile::tempdir().unwrap();
        let here = repo::canonicalize_or(&std::env::current_dir().unwrap());
        let store = Arc::new(session::store::Store::open_in_memory().unwrap());
        // O perfil pega a pasta em que a suíte roda (a cwd do peer).
        store
            .upsert_account_profile(&profile_in("acme", &here), 0)
            .unwrap();
        let shell = |mode: ProfileMode| {
            let mut s = agent_session(uuid::Uuid::new_v4(), None);
            s.kind = SessionKind::Shell;
            s.profile_mode = mode;
            s
        };
        let autos: Vec<Session> = (0..3).map(|_| shell(ProfileMode::Auto)).collect();
        let manual = shell(ProfileMode::Manual { id: None });
        for s in autos.iter().chain([&manual]) {
            store.upsert_session(s).unwrap();
        }
        let sessions: SharedSessionManager =
            Arc::new(session::SessionManager::new(Arc::clone(&store)));
        sessions.restore().unwrap();
        for (i, s) in autos.iter().chain([&manual]).enumerate() {
            sessions.restore_pane_token(s.id, &format!("tok{i}"));
        }
        let gen_file = tmp.path().join("profiles.gen");
        let server_for = |leader: u32, sock: &str| {
            let follow = account_profile::follow::ProfileFollow::new(
                Box::new(TestFollowHost {
                    core: CoreFollowHost {
                        sessions: Arc::clone(&sessions),
                        pool: Arc::new(pty::PtyPool::new()),
                        store: Arc::clone(&store),
                    },
                    home: tmp.path().to_path_buf(),
                    leader,
                }),
                gen_file.clone(),
            );
            let path = tmp.path().join(sock);
            let server = hook_ipc::channel::ChannelServer::bind_with(
                &path,
                Arc::new(|_pid, _req| hook_ipc::channel::ChannelResponse::Plugin),
                Some(Arc::new(
                    move |pid, token: &str, gen, admit: &dyn Fn() -> bool| {
                        follow.handle_profile_env(token, pid, gen, admit)
                    },
                )),
            )
            .unwrap();
            (path, server)
        };
        // Prazo folgado: com a máquina sob carga, 500 ms por pedido estourava
        // e derrubava a suíte sem nada estar errado. Quem responde "não"
        // responde na hora, então a recusa não fica esperando o prazo.
        let timeout = Duration::from_secs(10);
        let ask = |path: &std::path::Path, token: &str| {
            hook_ipc::channel::profile_env_records(path, token, None, timeout)
        };

        // O líder do pane é o pai da suíte: o peer descende dele.
        let parent = repo::process_parent(std::process::id()).unwrap();
        let (path, server) = server_for(parent, "a.sock");
        let reply = account_profile::hook::parse(&ask(&path, "tok0").expect("resposta")).unwrap();
        assert_eq!(reply.profile.as_deref(), Some("acme"));
        assert!(reply
            .set
            .iter()
            .any(|(k, v)| k == "TYBA_PROFILE" && v == "acme"));
        assert_eq!(ask(&path, "desconhecido"), None);
        assert_eq!(ask(&path, "tok3"), None, "pane Manual não segue o cd");

        // p95 do pedido inteiro (conectar, pedir, resolver, responder), em
        // três panes para não bater no teto por token.
        let mut took: Vec<Duration> = Vec::new();
        for token in ["tok0", "tok1", "tok2"] {
            for _ in 0..60 {
                let at = std::time::Instant::now();
                assert!(ask(&path, token).is_some());
                took.push(at.elapsed());
            }
        }
        took.sort();
        let p95 = took[took.len() * 95 / 100];
        eprintln!("profile_env p50 {:?} p95 {:?}", took[took.len() / 2], p95);
        // Sem teto aqui: tempo de parede numa suíte paralela mede a carga da
        // máquina, não o código. O número sai no `eprintln` acima.
        server.shutdown();

        // O mesmo token, mas o líder não é ancestral do peer: recusado.
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let (path, server) = server_for(child.id(), "b.sock");
        assert_eq!(ask(&path, "tok0"), None);
        server.shutdown();
        let _ = child.kill();
        let _ = child.wait();
    }

    /// Agente na frente (turno aberto) conta como algo rodando, com o    /// Agente na frente (turno aberto) conta como algo rodando, com o
    /// comando redigido.
    #[test]
    fn an_agent_in_front_counts_as_running() {
        let pool = pty::PtyPool::new();
        let mut s = agent_session(uuid::Uuid::new_v4(), None);
        s.kind = SessionKind::Shell;
        assert_eq!(running_in_pane(&pool, &s), None);
        s.turn_open = true;
        assert_eq!(running_in_pane(&pool, &s).as_deref(), Some(""));
    }

    /// O reabrir leva o modo pedido; sem pedido, o da aba (Manual mantém a
    /// escolha, Automático segue Automático). Nunca a escolha do core.
    #[test]
    fn reopen_opts_carry_the_mode() {
        use session::ProfileMode;
        let mut s = agent_session(uuid::Uuid::new_v4(), None);
        s.kind = SessionKind::Shell;
        s.profile_mode = ProfileMode::Manual {
            id: Some("acme".into()),
        };
        let opts = reopen_opts(&s, None, None);
        assert_eq!(opts.profile_mode, Some(s.profile_mode.clone()));
        assert!(opts.account_profile.is_none());
        let opts = reopen_opts(&s, None, Some(ProfileMode::Auto));
        assert_eq!(opts.profile_mode, Some(ProfileMode::Auto));
        s.profile_mode = ProfileMode::Auto;
        assert_eq!(
            reopen_opts(&s, None, None).profile_mode,
            Some(ProfileMode::Auto)
        );
    }

    /// O que o webview recebe.
    #[test]
    fn set_profile_outcome_serde() {
        let id = uuid::Uuid::nil();
        assert_eq!(
            serde_json::to_value(SetProfileOutcome::Reopened { session_id: id }).unwrap(),
            serde_json::json!({"outcome": "reopened", "session_id": id.to_string()})
        );
        assert_eq!(
            serde_json::to_value(SetProfileOutcome::NeedsConfirm {
                running: "vim".into()
            })
            .unwrap(),
            serde_json::json!({"outcome": "needs_confirm", "running": "vim"})
        );
        assert_eq!(
            serde_json::to_value(SetProfileOutcome::Unchanged).unwrap(),
            serde_json::json!({"outcome": "unchanged"})
        );
    }

    fn agent_session(id: SessionId, worktree: Option<std::path::PathBuf>) -> Session {
        Session {
            id,
            kind: SessionKind::Agent {
                runner: session::AgentRunnerKind::ClaudeCode,
            },
            title: "agente".into(),
            repo_root: None,
            worktree: worktree.map(|path| worktree::Worktree {
                path,
                branch: "tyba/x".into(),
                base_ref: "0".repeat(40),
                dirty: false,
                ahead: 0,
            }),
            // Encerrada: é o caso que não tinha raiz observada.
            status: SessionStatus::Exited { code: 0 },
            attention: false,
            created_at: chrono::Utc::now(),
            cwd: None,
            connection: session::ConnectionState::Live,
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
            turn_started_at_ms: None,
            turn_prompt: None,
            paused_at_ms: None,
            paused_ms: 0,
            waiting_since_ms: None,
            last_words: None,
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

    #[test]
    fn pr_open_session_reuses_only_a_live_shell_on_the_same_pr_head() {
        let main = std::path::PathBuf::from("/repos/app");
        let head = "ab".repeat(20);
        let pr_shell = |branch: &str, base_ref: &str| {
            let mut s = agent_session(uuid::Uuid::new_v4(), Some("/wt/pr".into()));
            s.kind = SessionKind::Shell;
            s.status = SessionStatus::Running;
            s.repo_root = Some(main.clone());
            let wt = s.worktree.as_mut().unwrap();
            wt.branch = branch.into();
            wt.base_ref = base_ref.into();
            s
        };
        let good = pr_shell("tyba/pr/7-abcd1234", &head);
        let found = |sessions: &[Session], sha: &str| {
            pr_open_session(sessions, &main, 7, sha).map(|s| s.id)
        };

        assert_eq!(found(std::slice::from_ref(&good), &head), Some(good.id));
        // sha em maiúsculas é o mesmo commit.
        assert_eq!(
            found(std::slice::from_ref(&good), &head.to_ascii_uppercase()),
            Some(good.id)
        );
        // O PR andou (force-push): worktree novo, não o antigo.
        assert_eq!(found(std::slice::from_ref(&good), &"cd".repeat(20)), None);
        // Task do usuário chamada "PR 7 …" (`tyba/pr-7-…`): não é do PR.
        assert_eq!(
            found(&[pr_shell("tyba/pr-7-conserta-abcd1234", &head)], &head),
            None
        );
        // Outro PR com prefixo parecido.
        assert_eq!(
            found(&[pr_shell("tyba/pr/70-abcd1234", &head)], &head),
            None
        );
        // Launch config chamado "PR" (`tyba/pr/<slot>`) e sufixos fora do
        // formato `<8 hex>`: o namespace não é exclusivo, o prefixo não basta.
        for branch in [
            "tyba/pr/7-review",
            "tyba/pr/7-abcd12345",
            "tyba/pr/7-abcd123",
            "tyba/pr/7-ABCD1234",
            "tyba/pr/7-abcd123g",
        ] {
            assert_eq!(found(&[pr_shell(branch, &head)], &head), None, "{branch}");
        }
        // Sessão encerrada.
        let mut exited = good.clone();
        exited.status = SessionStatus::Exited { code: 0 };
        assert_eq!(found(&[exited], &head), None);
        let mut failed = good.clone();
        failed.status = SessionStatus::Failed {
            reason: "pty".into(),
        };
        assert_eq!(found(&[failed], &head), None);
        // Sessão de agente no mesmo worktree.
        let mut agent = good.clone();
        agent.kind = SessionKind::Agent {
            runner: session::AgentRunnerKind::ClaudeCode,
        };
        assert_eq!(found(&[agent], &head), None);
        // Outro repo.
        let mut other = good.clone();
        other.repo_root = Some("/repos/outro".into());
        assert_eq!(found(&[other], &head), None);
    }

    #[test]
    fn pr_checkout_is_refused_in_any_tyba_worktree() {
        let plain = agent_session(uuid::Uuid::new_v4(), None);
        let user_repo = std::env::temp_dir().join("tyba-repo-do-usuario");
        assert!(!pr_checkout_in_worktree(&plain, &user_repo, &[]));
        // Shell comum que entrou num worktree gerido (ou shell de PR retomado
        // sem o `worktree`).
        let managed = worktree::managed_root().unwrap().join("app").join("pr-7-x");
        assert!(pr_checkout_in_worktree(&plain, &managed, &[]));
        // A sessão tem worktree.
        let with_wt = agent_session(uuid::Uuid::new_v4(), Some("/wt/x".into()));
        assert!(pr_checkout_in_worktree(&with_wt, &user_repo, &[]));
    }

    #[test]
    fn pr_checkout_is_refused_under_a_live_in_place_agent() {
        let user_repo = std::env::temp_dir().join("tyba-repo-do-usuario");
        let plain = agent_session(uuid::Uuid::new_v4(), None);
        // Agente in-place (`worktree::existing`) na pasta do usuário.
        let mut agent = agent_session(uuid::Uuid::new_v4(), Some(user_repo.clone()));
        agent.status = SessionStatus::Running;
        let refused = |others: &[Session]| pr_checkout_in_worktree(&plain, &user_repo, others);

        assert!(refused(std::slice::from_ref(&agent)));
        // Numa subpasta do repo também é o mesmo checkout.
        let mut in_subdir = agent.clone();
        in_subdir.worktree.as_mut().unwrap().path = user_repo.join("src");
        assert!(refused(&[in_subdir]));
        // Encerrada ou falha: não segura nada.
        let mut exited = agent.clone();
        exited.status = SessionStatus::Exited { code: 0 };
        let mut failed = agent.clone();
        failed.status = SessionStatus::Failed {
            reason: "pty".into(),
        };
        assert!(!refused(&[exited, failed]));
        // Outra pasta, com prefixo de nome parecido.
        let mut elsewhere = agent.clone();
        elsewhere.worktree.as_mut().unwrap().path =
            std::env::temp_dir().join("tyba-repo-do-usuario-2");
        assert!(!refused(&[elsewhere]));
        // A própria sessão na lista não conta contra ela.
        assert!(!refused(std::slice::from_ref(&plain)));
    }

    #[test]
    fn pr_links_to_a_session_only_from_the_own_repo_and_with_repo_root() {
        let root = std::path::PathBuf::from("/repos/app");
        let mut s = agent_session(uuid::Uuid::new_v4(), Some("/wt/x".into()));
        s.repo_root = Some(root.clone());
        let sessions = vec![s.clone()];
        // PR do próprio repo, mesma branch: liga.
        let link = pr_session_link(&sessions, Some(&root), "tyba/x", true).unwrap();
        assert_eq!(link.session, s.id);
        assert_eq!(link.agent.as_deref(), Some("claude"));
        // PR de fork com o mesmo nome de branch: não liga.
        assert_eq!(
            pr_session_link(&sessions, Some(&root), "tyba/x", false),
            None
        );
        // Quem pergunta não sabe o repo: não liga.
        assert_eq!(pr_session_link(&sessions, None, "tyba/x", true), None);
        // Sessão de outro repo com a mesma branch: não liga.
        let outro = std::path::PathBuf::from("/repos/outro");
        assert_eq!(
            pr_session_link(&sessions, Some(&outro), "tyba/x", true),
            None
        );
        // Sessão sem repo_root: não liga.
        let mut sem_root = s;
        sem_root.repo_root = None;
        assert_eq!(
            pr_session_link(&[sem_root], Some(&root), "tyba/x", true),
            None
        );
    }

    fn leaf(session: SessionId) -> layout::PaneNode {
        layout::PaneNode::Leaf {
            id: uuid::Uuid::new_v4(),
            session_id: session,
        }
    }

    fn workspace_with(roots: Vec<layout::PaneNode>) -> layout::LayoutState {
        let tabs = roots
            .into_iter()
            .map(|root| layout::Tab {
                id: uuid::Uuid::new_v4(),
                title: None,
                view: None,
                active_pane: None,
                root: Some(root),
                zoomed: None,
                created_at: chrono::Utc::now(),
            })
            .collect();
        layout::LayoutState {
            workspaces: vec![layout::Workspace {
                id: uuid::Uuid::new_v4(),
                name: "w".into(),
                name_locked: false,
                repo_root: None,
                color: None,
                group: None,
                kind: layout::WorkspaceKind::User,
                launch_config_id: None,
                active_tab: None,
                tabs,
                side_view: None,
                side_ratio: 0.5,
                side_expanded: false,
                history: Vec::new(),
                screens: Default::default(),
                created_at: chrono::Utc::now(),
            }],
            active_workspace: None,
        }
    }

    /// Split aninhado e tab que não é a ativa contam: o que decide é estar
    /// preso a um pane, não estar visível agora.
    #[test]
    fn as_sessoes_de_todos_os_panes_entram_no_corte() {
        let visible = uuid::Uuid::new_v4();
        let nested = uuid::Uuid::new_v4();
        let other_tab = uuid::Uuid::new_v4();

        let split = layout::PaneNode::Split {
            id: uuid::Uuid::new_v4(),
            split: layout::SplitKind::H,
            ratio: 0.5,
            first: Box::new(leaf(visible)),
            second: Box::new(leaf(nested)),
        };
        let layout = workspace_with(vec![split, leaf(other_tab)]);

        let bound = pane_bound_sessions(&layout);
        assert_eq!(bound.len(), 3);
        for id in [visible, nested, other_tab] {
            assert!(bound.contains(&id), "{id} ficou de fora");
        }
    }

    #[test]
    fn layout_sem_pane_nenhum_nao_prende_sessao() {
        assert!(pane_bound_sessions(&workspace_with(Vec::new())).is_empty());
    }

    /// O achado: sessão de agente ENCERRADA com worktree passa a ganhar raiz
    /// observada — sem ela o chip de branch não tinha o que mostrar.
    #[test]
    fn o_worktree_de_uma_sessao_encerrada_num_pane_vira_raiz_observada() {
        let repo = temp_repo();
        let id = uuid::Uuid::new_v4();
        let sessions = vec![agent_session(id, Some(repo.clone()))];
        let bound: std::collections::HashSet<SessionId> = [id].into_iter().collect();

        let roots = session_worktree_roots(&sessions, &bound);
        assert_eq!(
            roots,
            [repo::canonicalize_or(&repo)].into_iter().collect(),
            "worktree de sessão encerrada não virou raiz"
        );
        std::fs::remove_dir_all(repo.parent().unwrap()).ok();
    }

    /// O corte. Sessão fora de qualquer pane não pode ser mostrada por chip
    /// nenhum, e a tabela `sessions` guarda todas as de todos os tempos.
    #[test]
    fn sessao_fora_de_pane_nao_vira_raiz_observada() {
        let repo = temp_repo();
        let sessions = vec![agent_session(uuid::Uuid::new_v4(), Some(repo.clone()))];

        let roots = session_worktree_roots(&sessions, &std::collections::HashSet::new());
        assert!(roots.is_empty(), "{roots:?}");
        std::fs::remove_dir_all(repo.parent().unwrap()).ok();
    }

    /// `gc_orphans` remove órfão, e o usuário pode apagar a pasta na mão.
    /// Caminho morto sai da lista em silêncio — nem erro, nem raiz fantasma.
    #[test]
    fn worktree_que_sumiu_do_disco_e_descartado_em_silencio() {
        let id = uuid::Uuid::new_v4();
        let ghost = std::env::temp_dir().join(format!("tyba-sumiu-{}", uuid::Uuid::new_v4()));
        let sessions = vec![agent_session(id, Some(ghost))];
        let bound: std::collections::HashSet<SessionId> = [id].into_iter().collect();

        assert!(session_worktree_roots(&sessions, &bound).is_empty());
    }

    fn worktrees_bound_to_panes(
        paths: &[&str],
    ) -> (Vec<Session>, std::collections::HashSet<SessionId>) {
        let sessions: Vec<Session> = paths
            .iter()
            .map(|path| agent_session(uuid::Uuid::new_v4(), Some(std::path::PathBuf::from(*path))))
            .collect();
        let bound = sessions.iter().map(|s| s.id).collect();
        (sessions, bound)
    }

    /// Nenhum destes caminhos chega ao `git rev-parse`.
    ///
    /// O chamador é a thread `repo-reconcile`: `repo::toplevel` faz shell-out e
    /// bloqueia no `output()`. Num mount morto o `git` fica em I/O
    /// ininterrompível, a thread nunca volta e o `EVENT_RECONCILED` para de sair
    /// para **todos** os repositórios. `/mnt` e `/media` entram na lista por
    /// causa desse custo — o arranque, que paga uma aba, os deixa passar. Ver
    /// `session::cwd::may_hang_shared_thread`.
    #[test]
    fn worktree_em_mount_suspeito_nao_chega_ao_git() {
        let (sessions, bound) = worktrees_bound_to_panes(&[
            "/Volumes/NAS/repo",
            "/Network/Servers/ci/repo",
            "/net/host/share/repo",
            "/mnt/nas/repo",
            "/media/nas/repo",
            r"\\servidor\share\repo",
            "//servidor/share/repo",
        ]);

        let touchable: Vec<_> = touchable_worktrees(&sessions, &bound).collect();
        assert!(touchable.is_empty(), "{touchable:?}");
    }

    /// O contraponto que separa o filtro certo de um `filter` que descarta tudo:
    /// worktree local — inclusive sob pasta do TCC, onde o diálogo tem fim —
    /// continua chegando ao `git`.
    #[test]
    fn worktree_local_continua_chegando_ao_git() {
        let (sessions, bound) = worktrees_bound_to_panes(&[
            "/Users/tester/code/tyba",
            "/Users/tester/Documents/tyba",
            "/tmp/tyba",
        ]);

        let touchable: Vec<_> = touchable_worktrees(&sessions, &bound).collect();
        assert_eq!(touchable.len(), 3, "{touchable:?}");
    }

    #[test]
    fn sessao_sem_worktree_nao_acrescenta_raiz() {
        let id = uuid::Uuid::new_v4();
        let sessions = vec![agent_session(id, None)];
        let bound: std::collections::HashSet<SessionId> = [id].into_iter().collect();

        assert!(session_worktree_roots(&sessions, &bound).is_empty());
    }

    #[test]
    fn build_info_carries_version_and_platform() {
        let info = build_info();
        assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
        assert!(!info.os.is_empty());
        assert!(!info.arch.is_empty());
    }

    #[test]
    fn build_info_serializes_without_git() {
        let info = BuildInfo {
            version: "0.3.0".into(),
            commit: String::new(),
            commit_date: String::new(),
            os: "linux".into(),
            arch: "x86_64".into(),
            webview: String::new(),
        };
        let json = serde_json::to_string(&info).expect("serializa sem git");
        assert!(json.contains("\"commit\":\"\""));
        assert!(json.contains("\"commit_date\":\"\""));
    }

    // --- Bug do retest: `claude` hospedado (shim v2) contava subagente
    // duas vezes ---------------------------------------------------------
    //
    // Raiz: `drive_disk_observer` ligava o disk observer (F1→F2, síntese de
    // subagente por ARQUIVO) para QUALQUER Claude Code detectado num shell,
    // hospedado ou não. Um hospedado já tem `HookServer` de verdade
    // entregando `SubagentStarted`/`SubagentEnded` pelo socket
    // (`prepare_hosted_agent`) — com o disk observer TAMBÉM ligado, as duas
    // fontes chamam `SubagentTracker::on_subagent_started` para o MESMO
    // `agent_id`, e `SessionSubagents::promote()` (que não deduplica por id
    // fora do slot "Starting" pendente) empilha uma segunda `SubagentRun` —
    // o "agente iniciado duas vezes" que o dono viu no painel. A própria doc
    // de `drive_disk_observer` já dizia "Claude cru num shell ganha captura
    // por disco": o corte por `hosted` só nunca tinha sido escrito.

    #[test]
    fn shell_resume_line_clears_the_prompt_and_submits_the_resume() {
        let id = "5f2a1c40-0000-4000-8000-00000000abcd";
        assert_eq!(
            shell_resume_line(id, &agent::ResumeDir::Here),
            Some(b"\x1b=\x05\x15claude --resume 5f2a1c40-0000-4000-8000-00000000abcd\r".to_vec())
        );
        let cd = agent::ResumeDir::Cd(std::path::PathBuf::from("/home/u/o 'repo'"));
        assert_eq!(
            shell_resume_line(id, &cd),
            Some(
                b"\x1b=\x05\x15builtin cd -- '/home/u/o '\\''repo'\\''' && claude --resume 5f2a1c40-0000-4000-8000-00000000abcd\r"
                    .to_vec()
            )
        );
        let newline = agent::ResumeDir::Cd(std::path::PathBuf::from("/home/u/a\nb"));
        assert_eq!(shell_resume_line(id, &newline), None);
    }

    #[test]
    fn plugin_chip_only_for_a_raw_claude() {
        use crate::session::AgentRunnerKind;
        assert!(wants_plugin_chip(&AgentRunnerKind::ClaudeCode, false));
        assert!(
            !wants_plugin_chip(&AgentRunnerKind::ClaudeCode, true),
            "claude hospedado pelo shim: o hook do plugin nem roda"
        );
        assert!(!wants_plugin_chip(&AgentRunnerKind::Codex, false));
    }

    #[test]
    fn wants_disk_observer_is_true_for_a_bare_claude_code_without_hosting() {
        assert!(wants_disk_observer(
            &crate::session::AgentRunnerKind::ClaudeCode,
            false
        ));
    }

    /// A correção: hospedado (shim v2, `TYBA_HOSTED=1`) já tem hook de
    /// verdade — o disk observer teria que ficar de fora, nunca duplicando a
    /// fonte de `SubagentStarted`.
    #[test]
    fn wants_disk_observer_is_false_for_a_hosted_claude_code_even_though_it_is_claude() {
        assert!(!wants_disk_observer(
            &crate::session::AgentRunnerKind::ClaudeCode,
            true
        ));
    }

    /// Codex fica de fora do disk observer independente de hosting — "Codex
    /// disk-driven fica para depois" já era a regra antes deste fix, e o
    /// corte por `hosted` não pode mudar isso.
    #[test]
    fn wants_disk_observer_is_false_for_codex_regardless_of_hosting() {
        for hosted in [false, true] {
            assert!(!wants_disk_observer(
                &crate::session::AgentRunnerKind::Codex,
                hosted
            ));
        }
    }
}

/// Guarda de [`off_main`]: command síncrono roda na main thread do Tauri, e
/// qualquer espera ali congela a janela. Lê este arquivo e recusa command sem
/// `async` cujo corpo chame algo que sabidamente espera (subprocesso, pedido
/// ao language server, leitura de disco, sono).
#[cfg(test)]
mod command_threading_tests {
    /// Chamadas que esperam: subprocesso, rede, disco, LSP, sono.
    const BLOCKING: &[&str] = &[
        "Command::new(",
        "std_command()",
        "repo::toplevel(",
        "session_repo_context(",
        "run_docker(",
        "ensure_known(",
        "open_container_tab(",
        "master_alive(",
        "require_session_if_password(",
        "open_on_master(",
        "close_on_master(",
        "open_ssh_session(",
        "recv_timeout(",
        ".recv()",
        "thread::sleep(",
        "read_dir(",
        "std::fs::",
        "lsp.open(",
        "lsp.retry(",
        "lsp.status(",
        "lsp.completion(",
        "lsp.hover(",
        "lsp.definition(",
        "lsp.signature(",
        "lsp.code_actions(",
        "lsp.symbol_path(",
        "install_hints(",
        "editor::detect(",
        "available_shells(",
        "completion::complete_path(",
        "read_entries(",
        "history::import::run(",
        "themes.import(",
        "files_for(",
        "runs.start(",
    ];

    /// Síncronos de propósito, com o motivo.
    const ALLOWED: &[(&str, &str)] = &[(
        "submit_rich_input",
        "50 ms entre colar e Enter; síncrono para manter a ordem com write_to_session",
    )];

    /// (nome, corpo) de cada `#[tauri::command]` sem `async`.
    fn sync_commands(src: &str) -> Vec<(String, String)> {
        let lines: Vec<&str> = src.lines().collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            if lines[i].trim_start().starts_with("#[tauri::command") {
                let mut j = i + 1;
                while j < lines.len()
                    && (lines[j].trim_start().starts_with("#[")
                        || lines[j].trim_start().starts_with("//"))
                {
                    j += 1;
                }
                let sig = lines.get(j).copied().unwrap_or("").trim_start();
                let sig = sig.strip_prefix("pub ").unwrap_or(sig);
                if let Some(rest) = sig.strip_prefix("fn ") {
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_')
                        .collect();
                    let end = (j..lines.len()).find(|&k| lines[k] == "}").unwrap_or(j);
                    out.push((name, lines[j..=end].join("\n")));
                }
                i = j;
            }
            i += 1;
        }
        out
    }

    fn offenders(src: &str) -> Vec<String> {
        sync_commands(src)
            .into_iter()
            .filter(|(name, _)| !ALLOWED.iter().any(|(n, _)| n == name))
            .filter_map(|(name, body)| {
                let hits: Vec<&str> = BLOCKING
                    .iter()
                    .copied()
                    .filter(|t| body.contains(t))
                    .collect();
                (!hits.is_empty()).then(|| format!("{name}: {}", hits.join(", ")))
            })
            .collect()
    }

    #[test]
    fn blocking_commands_are_async() {
        let src = include_str!("lib.rs");
        // Se o leitor parar de achar os commands, a guarda passaria calada.
        assert!(sync_commands(src).len() > 50, "leitor de commands quebrou");
        // Os do tailnet (T6b) moram fora do lib.rs e são todos async: o
        // serviço lê o nó e abre o núcleo (Keychain, disco).
        let tailnet = sync_commands(include_str!("tailnet/commands.rs"));
        assert!(
            tailnet.is_empty(),
            "command síncrono no tailnet: {tailnet:?}"
        );
        let found = offenders(src);
        assert!(
            found.is_empty(),
            "command síncrono com espera (roda na main thread e congela a UI) — \
             torne-o async com off_main/spawn_blocking: {found:#?}"
        );
    }

    #[test]
    fn guard_flags_a_sync_command_that_spawns() {
        let src =
            "#[tauri::command]\nfn bad(state: State<'_, AppState>) {\n    repo::toplevel(&p);\n}\n\
                   #[tauri::command]\nasync fn good() {\n    repo::toplevel(&p);\n}\n";
        assert_eq!(offenders(src), vec!["bad: repo::toplevel(".to_string()]);
    }
}

#[cfg(test)]
mod files_follow_tests {
    use super::root_moved;
    use std::path::Path;

    #[test]
    fn opening_follows_the_pane_to_another_folder() {
        let athos = Path::new("/w/athos");
        let backoffice = Path::new("/w/backoffice");
        assert!(root_moved(athos, Some(backoffice), false));
    }

    #[test]
    fn same_folder_unknown_folder_or_open_tabs_keep_the_root() {
        let athos = Path::new("/w/athos");
        assert!(!root_moved(athos, Some(athos), false));
        assert!(!root_moved(athos, None, false), "cwd ilegível não troca");
        assert!(
            !root_moved(athos, Some(Path::new("/w/backoffice")), true),
            "aba de editor aberta segura a raiz"
        );
    }
}
