use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use parking_lot::{Condvar, Mutex};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime};
use uuid::Uuid;

use crate::agent::auth_watch::AuthWatch;
use crate::session::cano::{CanoOutcome, CanoWatch};
use crate::session::SessionKind;
use crate::status::observer::ScreenObserver;
use crate::status::program_status;

use observe::ScreenPipe;

mod capture;
mod holdback;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod host_tests;
mod observe;
mod pane_cwd;
pub(crate) use pane_cwd::offers_process_cwd;
pub(crate) use tyba_ptyd::session_kill;
pub mod tmux_control;

#[cfg(target_os = "windows")]
pub mod conpty_jailed;

pub const EVENT_CWD_CHANGED: &str = "session://cwd-changed";

const FLUSH_INTERVAL: Duration = Duration::from_millis(16);
const READ_BUF_SIZE: usize = 8 * 1024;
const SCROLLBACK_LINES: usize = 1000;
/// Teto do tamanho de PTY que vem de outro aparelho (S6b): o `capture -S`
/// interpreta o anel de lá nesse tamanho, e o portão recusa `Resize` acima
/// dele. O app não põe teto nos PTYs locais (o tamanho vem da janela);
/// 1000×500 cobre com folga uma tela 8K em fonte pequena (~600×200).
pub const MAX_PEER_COLS: u16 = 1000;
pub const MAX_PEER_ROWS: u16 = 500;
const CHANNEL_CAPACITY: usize = 128;

pub type PtyId = Uuid;

/// "O shell já chegou ao editor de linha dele?"
///
/// Serve a quem vai INJETAR uma linha. Antes desse instante o tty está em modo
/// canônico, e escrever ali não perde nada — o driver enfileira, e o zsh executa
/// quando assume o terminal — mas custa duas coisas:
///
/// - **o driver ECOA os bytes crus na tela**, então a injeção aparece como
///   `^[=<comando>` no topo da sessão, antes de qualquer `133;A`: lixo solto,
///   fora de qualquer bloco (verificado em pty real, 2026-08-22);
/// - **o comando só roda quando o shell termina de carregar**, o que no
///   `.zshrc` do dono é 1,4 s. Da cadeira, é apertar Enter e não acontecer nada.
///
/// > [!warning] O portão NÃO existe para impedir perda de byte. Isso foi
/// > medido e é falso: `tcsetattr` do zsh não descarta a fila de entrada, e a
/// > linha escrita em t=0 executa (4/4 em pty real, em t=0, 50 ms e 200 ms).
/// > Quem "otimizar" isto de volta para uma escrita direta não vai ver teste
/// > quebrar por perda — vai ver o eco cru voltar ao topo da sessão.
///
/// O sinal é o `633;P` do `precmd`, que sai imediatamente antes de o zle
/// assumir: medindo o `ECHO` do termios do master a cada 5 ms, ele cai no MESMO
/// milissegundo em que o `633;P` chega. Por isso o portão abre com o `633;P`
/// **em qualquer modo** — ele responde "o editor de linha está vivo", não "o
/// modo prompt está ligado". Um shell em modo clássico também aceita a injeção:
/// o `bindkey '\e='` é instalado pelo rc de qualquer jeito.
///
/// `Mutex` próprio, e não o da tela: o único caminho que o toma é este, sempre
/// como folha — quem espera aqui nunca segura a tela, e quem abre já está
/// dentro dela. Inverter isso é o que criaria ordem de lock.
///
/// Mesmo desenho do [`crate::boot::BootGate`], e pela mesma razão: quem só quer
/// *perguntar* é síncrono, quem vai *escrever* espera.
#[derive(Default)]
pub struct LineEditorGate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl LineEditorGate {
    fn mark_open(&self) {
        let mut open = self.open.lock();
        if *open {
            return;
        }
        *open = true;
        self.changed.notify_all();
    }

    /// Segura até o shell alcançar o editor de linha, e devolve se alcançou.
    ///
    /// `false` é o teto estourado com o portão ainda fechado: shell sem
    /// integração (nunca emite `633;P`), ou que morreu carregando. Quem chama
    /// **escreve assim mesmo** — a espera é para não ecoar lixo, não para
    /// evitar perda, e recusar deixaria de rodar um comando que hoje roda.
    ///
    /// Bloqueante de propósito: o chamador é um comando `async` e paga isto num
    /// `spawn_blocking`, como o `wait_for_boot`.
    pub fn wait_open(&self, timeout: Duration) -> bool {
        let mut open = self.open.lock();
        if *open {
            return true;
        }
        // Laço com prazo, e não um `wait_for` só: `Condvar` acorda espúrio, e
        // uma volta a mais devolveria `false` antes da hora — que aqui não é
        // "esperei demais", é escrever no tty canônico e ecoar a injeção crua,
        // exatamente o que o portão existe para evitar. Mesmo desenho do
        // `BootGate::wait_ready`.
        let deadline = Instant::now() + timeout;
        while !*open {
            if self.changed.wait_until(&mut open, deadline).timed_out() {
                return *open;
            }
        }
        true
    }
}

/// O que o core sabe do shell que está subindo, para a linha do TYBA dizer a
/// etapa real ("carregando o ~/.zshrc") enquanto espera o primeiro prompt, em
/// vez de um "carregando o shell" que não diz nada.
///
/// Só fatos do spawn: o shell e o rc que ele vai ler. Caminho com `~`, nunca
/// conteúdo do arquivo nem variável de ambiente.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShellBoot {
    /// `zsh`, `bash`…
    pub shell: String,
    /// O rc do usuário que o shell lê ao subir, já com `~`; `None` quando o
    /// core não sabe (shell sem integração).
    pub rc: Option<String>,
    /// Epoch em ms do spawn.
    pub started_at_ms: u64,
}

impl ShellBoot {
    /// O rc que o shell integrado lê, como o usuário o reconhece. `zsh` lê o
    /// `.zshrc` do `ZDOTDIR` dele (ou da home); `bash` integrado roda a cadeia
    /// de login e o `~/.bashrc` (ver `tyba-bash-rc.sh`).
    pub fn rc_label(shell: &str, zdotdir: Option<&str>, home: Option<&str>) -> Option<String> {
        let home = home.filter(|h| !h.is_empty());
        match shell {
            "zsh" => {
                let dir = zdotdir.filter(|d| !d.is_empty()).or(home)?;
                let dir = dir.trim_end_matches('/');
                let path = format!("{dir}/.zshrc");
                Some(match home.map(|h| h.trim_end_matches('/')) {
                    Some(h) if path.starts_with(&format!("{h}/")) => {
                        format!("~{}", &path[h.len()..])
                    }
                    _ => path,
                })
            }
            "bash" => Some("~/.bashrc".to_string()),
            _ => None,
        }
    }
}

struct ScreenState {
    parser: crate::status::screen::Parser,
    pending: Vec<u8>,
    attachers: HashMap<String, usize>,
    /// Última resposta do shell sobre o modo prompt (`633;P`). Guardada para
    /// poder ser CONSULTADA: evento só é entregue a quem já estava ouvindo.
    prompt_mode: bool,
    /// O hook chegou a ser injetado nesta sessão?
    ///
    /// Existe porque `prompt_mode: false` é ambíguo e responde a duas
    /// perguntas diferentes: "o shell ainda não reportou" e "o shell nunca vai
    /// reportar". A integração só existe para `bash` e `zsh`; num `fish` ou
    /// PowerShell nenhum `633;P` chega jamais, e sem este campo a interface não
    /// tem como saber a diferença — ela mostraria para sempre uma linha
    /// dizendo que o shell está carregando.
    hook_expected: bool,
    /// O shell e o rc do spawn — ver [`ShellBoot`]. `None` fora de shell local.
    boot: Option<ShellBoot>,
    /// Aberto pelo mesmo `633;P` que atualiza o campo acima — ver
    /// [`LineEditorGate`].
    line_editor: Arc<LineEditorGate>,
    /// O último `CommandState` anunciado, guardado para poder ser CONSULTADO:
    /// evento só é entregue a quem já estava ouvindo. O religar do daemon (D4)
    /// refaz o comando em curso no boot, antes de o front assinar — sem a
    /// consulta o pane do `claude` aberto voltava como shell ocioso. A linha
    /// do TYBA também lê o `continuation` daqui: na continuação o texto é o
    /// RESTO de um comando, e julgá-lo sozinho como "pela metade" prenderia o
    /// usuário.
    command: SessionCommandPayload,
    /// Cópia de [`capture::CaptureMachine::ready_at_prompt`] depois de cada
    /// chunk: a máquina mora na thread de leitura, e quem pergunta é o pool.
    prompt_ready: bool,
    /// O código do último bloco que fechou (`133;D`); `None` sem bloco ainda,
    /// ou quando o shell não disse. É o que o `tyba wait` devolve com o
    /// shell já no prompt.
    last_exit_code: Option<i32>,
    /// A pasta que o pane mostra — ver [`pane_cwd`]. Fica aqui para o pool
    /// (leitura do processo do agente) e a thread leitora (`OSC 7`) filtrarem
    /// contra o mesmo estado. Trava própria, e o `emit` sai sob ela: os dois
    /// lados emitem na ordem em que gravaram. Quem a segura não toma outra.
    pane_cwd: Arc<Mutex<pane_cwd::PaneCwd>>,
}

impl ScreenState {
    fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: crate::status::screen::new_parser(rows, cols, SCROLLBACK_LINES),
            pending: Vec::with_capacity(READ_BUF_SIZE),
            attachers: HashMap::new(),
            prompt_mode: false,
            hook_expected: false,
            boot: None,
            line_editor: Arc::new(LineEditorGate::default()),
            command: SessionCommandPayload::default(),
            prompt_ready: false,
            last_exit_code: None,
            pane_cwd: Arc::default(),
        }
    }

    fn attached(&self) -> bool {
        !self.attachers.is_empty()
    }

    /// O modo prompt reposto de fora, sem `633;P` no fluxo — reatar uma sessão
    /// integrada, ou religar o Cano no mesmo id. Nos dois casos quem repõe é a
    /// camada de sessão, no marco de LOGIN: o respawn em si não herda nada
    /// disso, porque até o login o terminal ainda pode estar pedindo senha.
    ///
    /// Ligado, abre o portão junto: o `633;P` que o shell remoto emitiu abriu o
    /// portão da tela ANTERIOR, e repor um sem o outro deixaria a sessão num
    /// estado que shell nenhum produz — modo prompt ligado com o editor de
    /// linha dado como ausente, o que faz a primeira submissão esperar o teto
    /// inteiro. Desligar não afirma nada: o portão responde "o editor de linha
    /// está vivo", não "o modo prompt está ligado".
    fn restore_prompt_mode(&mut self, on: bool) {
        self.prompt_mode = on;
        if on {
            self.line_editor.mark_open();
        }
    }

    fn attach(&mut self, window: &str) {
        *self.attachers.entry(window.to_string()).or_insert(0) += 1;
    }

    fn detach(&mut self, window: &str) {
        let Some(count) = self.attachers.get_mut(window) else {
            return;
        };
        if *count > 1 {
            *count -= 1;
        } else {
            self.drop_window(window);
        }
    }

    fn drop_window(&mut self, window: &str) {
        self.attachers.remove(window);
        if !self.attached() {
            self.pending.clear();
        }
    }

    fn take_pending(&mut self) -> Option<Vec<u8>> {
        if !self.attached() || self.pending.is_empty() {
            self.pending.clear();
            return None;
        }
        Some(std::mem::replace(
            &mut self.pending,
            Vec::with_capacity(READ_BUF_SIZE),
        ))
    }
}

type SharedScreen = Arc<Mutex<ScreenState>>;

/// O que sobrevive a um respawn no mesmo id — ver [`PtyPool::inherited_screen`].
///
/// Nem `prompt_mode` nem `hook_expected` entram, e pelo mesmo motivo: a camada
/// de sessão é quem os reafirma depois do spawn — `hook_expected` já no spawn
/// (`mark_hook_expected`) e o modo prompt só no marco de LOGIN
/// (`restore_integrated_prompt_mode`, que chama [`PtyPool::set_prompt_mode`]).
/// Repor o modo prompt aqui seria repor na fase CRUA do religar, antes do
/// login: com o teclado na linha de comando do TYBA, o pedido de senha do `ssh`
/// cairia numa caixa que segura o que foi digitado em vez de entregar ao
/// terminal.
struct Inherited {
    size: (u16, u16),
    /// O `size` é o do pane. `false` só na aba de host do boot antes do
    /// primeiro resize do pane: a volta fica com o tamanho de lá.
    sized: bool,
    attachers: HashMap<String, usize>,
}

/// Par (master, child) de um spawn enjaulado. Alias porque a tupla de dois trait
/// objects boxed dispara `clippy::type_complexity` no gate.
type JailedPtyPair = (Box<dyn MasterPty + Send>, Box<dyn Child + Send + Sync>);

/// O PTY já nasceu fora do app antes de entrar no pool: religado no daemon
/// local (D4, com o anel a refazer) ou subido no daemon de um host SSH (R2).
struct Born {
    pair: JailedPtyPair,
    replay: Option<ReplayCut>,
    host: Option<HostOps>,
}

/// O que fala com o daemon de um host SSH (R2 bloco 3) além do par.
pub struct HostOps {
    /// O redimensionamento no daemon de lá.
    pub resize: Box<dyn Fn(u16, u16) -> Result<(), String> + Send + Sync>,
    /// O `ECHO` do termios do PTY de lá (`Query`).
    pub line_echo: Box<dyn Fn() -> Option<bool> + Send + Sync>,
    /// O nome da aba, para a lista de outro TYBA (v7, decisão 13).
    pub label: Box<dyn Fn(Option<String>) -> Result<(), String> + Send + Sync>,
    /// O que mantém a conexão com o host de pé enquanto a aba vive (o
    /// `Arc<Link>`): largado quando a fila da aba acaba.
    pub keep: Box<dyn std::any::Any + Send + Sync>,
}

/// Um pedido ao daemon do host, na ordem em que a aba o fez.
enum HostOp {
    Write(Vec<u8>),
    Resize(u16, u16),
    #[cfg_attr(not(unix), allow(dead_code))]
    Echo,
    Label(Option<String>),
    Kill,
}

/// A sessão mora no daemon de um host SSH (R2 bloco 3). Tudo que fala com
/// ele pela rede (escrever, redimensionar, matar, perguntar o eco) vai a
/// uma fila com thread própria: quem chama (o command síncrono, na main
/// thread, e o pool sob o lock `ptys`) só enfileira. Um `ssh` travado
/// segura só a aba dele, nunca a janela nem os panes locais (gate do 3a).
/// O pid de lá nunca chega aqui.
struct OnHost {
    queue: std::sync::mpsc::Sender<HostOp>,
    /// O último `ECHO` que o daemon de lá respondeu (`None`: não sei).
    #[cfg_attr(not(unix), allow(dead_code))]
    echo: Arc<Mutex<Option<bool>>>,
    /// Uma consulta de eco já está na fila.
    #[cfg_attr(not(unix), allow(dead_code))]
    echo_asked: Arc<std::sync::atomic::AtomicBool>,
    /// O último tamanho enfileirado. A fila guarda o que lá recusou e tenta
    /// de novo antes de cada pedido seguinte: o front não repete o resize
    /// que recebeu `Ok`.
    sent_size: Mutex<Option<(u16, u16)>>,
    /// A aba fechou: o que ainda está na fila antes do kill não vai mais.
    closing: Arc<std::sync::atomic::AtomicBool>,
    /// Desconecta quando a thread da fila acaba, depois de largar o link
    /// (o `keep`): o ⌘Q espera por ele (R2 bloco 6, [`PtyPool::detach_daemon`]).
    #[cfg_attr(not(unix), allow(dead_code))]
    finished: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl OnHost {
    fn start(
        session_id: PtyId,
        ops: HostOps,
        writer: SharedWriter,
        killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
    ) -> Result<Self, PtyError> {
        let (queue, ops_rx) = std::sync::mpsc::channel::<HostOp>();
        let (finished_tx, finished) = std::sync::mpsc::channel::<()>();
        let echo = Arc::new(Mutex::new(None));
        let echo_asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (echo_w, asked_w, closing_w) = (
            Arc::clone(&echo),
            Arc::clone(&echo_asked),
            Arc::clone(&closing),
        );
        std::thread::Builder::new()
            .name(format!("host-ops-{session_id}"))
            .spawn(move || {
                // Declarado antes de tudo: sai por último, depois do link.
                let _finished = finished_tx;
                // `ops` inteiro (com o `keep`, que nenhum braço usa) vive até
                // a fila acabar: o kill da aba fechada ainda sai pelo link.
                let ops = ops;
                let mut killer = killer;
                let writer = writer;
                // O tamanho que lá ainda não aceitou.
                let mut owed: Option<(u16, u16)> = None;
                for op in ops_rx {
                    let closing = closing_w.load(std::sync::atomic::Ordering::SeqCst);
                    if closing && !matches!(op, HostOp::Kill) {
                        continue;
                    }
                    if let HostOp::Resize(cols, rows) = op {
                        owed = Some((cols, rows));
                    }
                    if let Some((cols, rows)) = owed.filter(|_| !closing) {
                        if (ops.resize)(cols, rows).is_ok() {
                            owed = None;
                        }
                    }
                    match op {
                        HostOp::Write(data) => {
                            let mut w = writer.lock();
                            let _ = w.write_all(&data).and_then(|_| w.flush());
                        }
                        HostOp::Resize(..) => {}
                        HostOp::Echo => {
                            asked_w.store(false, std::sync::atomic::Ordering::SeqCst);
                            *echo_w.lock() = (ops.line_echo)();
                        }
                        HostOp::Label(label) => {
                            let _ = (ops.label)(label);
                        }
                        HostOp::Kill => {
                            let _ = killer.kill();
                        }
                    }
                }
            })
            .map_err(|e| PtyError::Open(e.to_string()))?;
        Ok(Self {
            queue,
            echo,
            echo_asked,
            sent_size: Mutex::new(None),
            closing,
            finished: Mutex::new(Some(finished)),
        })
    }

    fn send(&self, op: HostOp) {
        let _ = self.queue.send(op);
    }

    /// Encerra a sessão lá: o que estava na fila antes não vai mais.
    fn kill(&self) {
        self.closing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.send(HostOp::Kill);
    }

    /// Pede o tamanho ao daemon de lá, a não ser que já seja o último pedido.
    fn resize(&self, cols: u16, rows: u16) {
        let mut sent = self.sent_size.lock();
        if *sent != Some((cols, rows)) {
            *sent = Some((cols, rows));
            self.send(HostOp::Resize(cols, rows));
        }
    }

    /// O último eco conhecido, sem esperar; pede o próximo à fila.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn line_echo(&self) -> Option<bool> {
        if !self
            .echo_asked
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            self.send(HostOp::Echo);
        }
        *self.echo.lock()
    }
}

/// Estratégia de spawn enjaulado (Camada A do Windows, decisão de integração
/// Opção B). Quando o `PtyPool` recebe uma, sobe o processo por ela — ConPTY sob
/// token restrito — em vez do `portable-pty` nativo. A trait é cross-platform de
/// propósito (só o Windows a implementa hoje) para não espalhar `cfg` pelas
/// assinaturas da camada de sessão.
pub trait JailedSpawner: Send {
    fn spawn_jailed(&self, cmd: &CommandBuilder, size: PtySize) -> Result<JailedPtyPair, String>;
}

fn now_ms() -> i64 {
    crate::approvals::now_ms() as i64
}

/// Apaga tela e scrollback e volta o cursor ao topo.
const CLEAR_SCREEN: &[u8] = b"\x1b[H\x1b[2J\x1b[3J";

/// Volta do buffer alternativo ao normal — ver `Action::ResetScreen` em
/// [`apply_screen`].
const LEAVE_ALT_SCREEN: &[u8] = b"\x1b[?1049l";

fn emit_pending<R: Runtime>(state: &mut ScreenState, app: &AppHandle<R>, event: &str) {
    if let Some(bytes) = state.take_pending() {
        let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let _ = app.emit(event, PtyOutputPayload { data });
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    #[error("failed to open pty: {0}")]
    Open(String),
    #[error("failed to spawn command: {0}")]
    Spawn(String),
    #[error("pty not found: {0}")]
    NotFound(PtyId),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Serialize)]
pub struct PtyOutputPayload {
    pub data: String,
}

/// A grade (do core) em que a foto do `attach` foi tirada. O xterm que ainda
/// não fez o fit (aba escondida, `display:none`, fica nos 80×24 de fábrica)
/// adota esta grade antes de pintar a foto: desenhada numa grade menor, ela
/// sai torta — o `CUP` e o `CUF` param na borda — e o fit depois não conserta.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PtyGrid {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Serialize)]
pub struct PtyExitPayload {
    pub code: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SessionCommandPayload {
    /// Linha de comando em execução (shell integration), ou `None` quando ocioso.
    pub command: Option<String>,
    pub running: bool,
    pub agent_match: bool,
    /// O shell está em prompt de continuação (`PS2`): a última linha submetida
    /// não fechou o comando — `for`, `while`, `if`, `cat <<EOF`, aspas abertas.
    ///
    /// Nunca vem junto de `running: true`: são estados diferentes do mesmo
    /// ciclo. Enquanto for `true`, o que o usuário mandar é MAIS LINHA do
    /// mesmo comando, e não comando novo — sem isto o front só vê
    /// `running: false` e oferece a linha como se fosse começar do zero.
    pub continuation: bool,
    /// Quando o comando em execução começou (`133;C`), em ms desde a época.
    /// `None` quando ocioso. É o relógio do "rodando Ns" do bloco ao vivo:
    /// medido no core, para a contagem não recomeçar quando o front remonta.
    pub started_at_ms: Option<i64>,
}

/// Diretório de trabalho reportado via `OSC 7`.
///
/// Atacante-controlável: qualquer processo que escreva no tty pode forjar.
/// Uso exclusivo de exibição — nunca embasa decisão de segurança.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct SessionCwdPayload {
    pub cwd: String,
    pub canonical: String,
}

impl SessionCwdPayload {
    pub fn of(path: &std::path::Path) -> Self {
        Self {
            cwd: path.to_string_lossy().into_owned(),
            canonical: crate::repo::canonicalize_or(path)
                .to_string_lossy()
                .into_owned(),
        }
    }
}

#[derive(Clone, Serialize)]
pub struct SessionBracketedPayload {
    pub bracketed_paste: bool,
}

/// O shell confirmando se o `PS1` saiu da tela. Só o hook sabe — o app pediu,
/// mas quem responde é o shell.
#[derive(Clone, Serialize)]
pub struct SessionPromptModePayload {
    pub prompt_mode: bool,
}

/// Por onde a sessão fala, do ponto de vista de quem renderiza.
///
/// Existe porque o front precisa PARAR de responder às consultas do terminal
/// (DA, DSR, DECRQM) quando o transporte é de controle: o tmux remoto responde
/// a elas sozinho e ainda encaminha os bytes crus da consulta ao cliente de
/// controle. A resposta do xterm.js seria a segunda, e só pode voltar como
/// `send-keys` — digitação no pane (visto na tela: `1;2c0;276;0c` no prompt).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    Raw,
    TmuxControl,
}

impl TransportKind {
    fn of(in_control: bool) -> Self {
        if in_control {
            Self::TmuxControl
        } else {
            Self::Raw
        }
    }
}

#[derive(Clone, Serialize)]
pub struct SessionTransportPayload {
    pub transport: TransportKind,
}

/// Por onde a sessão fala com o processo do outro lado.
///
/// O `PtyPool` é quem possui o handle e quem troca de transporte; nenhum outro
/// módulo escreve no PTY de uma sessão em modo de controle (ver §7 do desenho).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    /// O PTY como sempre foi: byte entra, byte sai.
    Raw,
    /// Modo de controle do tmux (`tmux -C`): a saída vem embrulhada em
    /// `%output` e a entrada vai por comando.
    TmuxControl {
        /// Alvo de `send-keys`/`capture-pane`. Vale qualquer alvo que o tmux
        /// entenda — o nome da sessão resolve para o pane ativo dela, o que
        /// evita depender do `%N` que só se descobre em voo.
        pane: String,
        /// Nome da sessão remota, para quem precisar identificá-la.
        session: String,
        /// O marco que anuncia a troca de protocolo (regra 1 da spec).
        /// `None` = o primeiro byte já é protocolo (um `tmux -C` local);
        /// `Some(m)` = tudo antes de `m` é byte cru do ssh (banner, senha e o
        /// marco de login do Cano) e só depois dele começa o protocolo.
        control_marker: Option<String>,
    },
}

impl Transport {
    fn tmux_target(&self) -> Option<&str> {
        match self {
            Transport::Raw => None,
            Transport::TmuxControl { pane, .. } => Some(pane),
        }
    }
}

/// O escritor do PTY é compartilhado porque a thread leitora também escreve:
/// é ela que descobre a troca de protocolo e manda ali mesmo o `refresh-client`
/// (e a captura que ficou pendurada). Ela nunca toma o lock do mapa de PTYs,
/// então não há ciclo com quem chama `write`.
type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

struct PtyHandle {
    master: Box<dyn MasterPty + Send>,
    writer: SharedWriter,
    child: Box<dyn Child + Send + Sync>,
    leader_pid: Option<u32>,
    leader_start: Option<u64>,
    screen: SharedScreen,
    size: (u16, u16),
    /// Por onde o poll de processo acorda a thread emissora desta sessão.
    ///
    /// Existe porque o observador de tela vive DENTRO daquela thread e ela fica
    /// bloqueada no `recv` enquanto não há saída. Um agente que subiu e deixou
    /// a tela parada seria descoberto pelo poll e nunca reavaliado — ver
    /// [`PtyPool::nudge_screen`].
    ///
    /// **Fraca, e isso não é detalhe.** A thread emissora termina quando o
    /// canal desconecta, e desconectar exige que a ÚLTIMA ponta emissora morra
    /// junto com a thread leitora. Uma ponta forte aqui segurava o canal aberto
    /// para sempre: o laço nunca saía, `ScreenPipe::finish` nunca rodava, e o
    /// palpite de um agente que já morreu ficava no quadro — além de vazar uma
    /// thread por sessão. Pego pelo teste que afirma que a morte do PTY leva o
    /// palpite junto.
    nudge: std::sync::Weak<std::sync::mpsc::SyncSender<Vec<u8>>>,
    transport: Transport,
    /// A ponta compartilhada com o decodificador desta sessão. `None` no
    /// transporte cru.
    control: Option<tmux_control::ControlLink>,
    /// Sessão efêmera ([`PtyPool::set_ephemeral`]): o SID cujos process
    /// groups o kill derruba todos, além do grupo do líder. `None` na grade
    /// e na sessão do Orbit que mora no daemon: quem varre ali é ele.
    sweep_session: Option<u32>,
    /// O PTY mora num daemon (o local, ou o de um host SSH): quem colhe o
    /// líder é ele, então o app nunca sinaliza o pid sozinho — o número pode
    /// já ser de outro processo. O kill vai inteiro pelo `child.kill()` (que
    /// o daemon faz com `killpg`).
    in_daemon: bool,
    /// O daemon é o de um host SSH (R2), não o local: ver [`OnHost`].
    on_host: Option<Arc<OnHost>>,
    /// D4: o ⌘Q desliga a sessão do daemon sem matá-la.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    detach: DetachLink,
    /// `true` depois que o líder foi colhido (`child.kill`). Quem colhe e
    /// quem varre seguram este lock: o líder não é colhido no meio de uma
    /// varredura, e ninguém varre (nem `killpg`) o pid de um líder já
    /// colhido, cujo número pode ter voltado para outro processo.
    reaped: Arc<Mutex<bool>>,
    /// O mesmo da thread emissora: a entrega do shell reserva o reinicia.
    #[cfg_attr(not(unix), allow(dead_code))]
    first_prompt: FirstPrompt,
}

/// O ⌘Q com o daemon (D4) e a thread emissora: com `detached` ligado ela sai
/// sem fechar o bloco em voo e sem `on_exit` — o processo segue vivo no
/// daemon, e quem volta é o próximo boot. `done` desconecta quando a thread
/// emissora acaba. Com `stop` ligado ela não processa mais nada, e
/// `progress` diz até onde foi.
#[derive(Default)]
struct DetachLink {
    detached: Arc<std::sync::atomic::AtomicBool>,
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    done: Option<std::sync::mpsc::Receiver<()>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    progress: Arc<Mutex<Progress>>,
}

/// O que a thread emissora já processou, sob o lock que ela segura em cada
/// pedaço: quem pega o lock lê uma posição em que tela, captura e tap
/// pararam juntos — o `processed` do `Detach` no ⌘Q.
#[derive(Default)]
struct Progress {
    /// Bytes da saída (desde o primeiro do anel) que a thread já processou.
    bytes: u64,
    /// O tap mora aqui, e não na thread leitora: o que ele gravou é o que a
    /// tela e a captura processaram, nem mais nem menos.
    tap: Option<OutputTap>,
}

/// O `Detach` de PTYs que já saíram do pool (D4): o ⌘Q de todas as do
/// daemon e o "Desanexar" de uma aba de host (R2). A saída é cortada, a
/// thread emissora processa o que já tinha chegado e acaba sem `on_exit`, e
/// o daemon conta como visto só o que o app processou — o que ficou na fila
/// volta como não visto no próximo `attach`, e o histórico daqui não perde
/// trecho.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn detach_handles(remote: &[PtyHandle], wait: Duration) {
    // Só há `processed` com a posição do anel (o daemon de antes não a
    // dá) e no modo cru (no do tmux a thread conta bytes do pane, não do
    // PTY). Sem ela, o `Detach` vai na hora, como antes: cortar no cliente
    // só jogaria fora saída que o daemon contaria como vista.
    fn precise(handle: &PtyHandle) -> Option<(&crate::daemon::client::DaemonMaster, u64)> {
        let master: &dyn MasterPty = &*handle.master;
        let master = master.downcast_ref::<crate::daemon::client::DaemonMaster>()?;
        master
            .start()
            .filter(|_| handle.control.is_none())
            .map(|start| (master, start))
    }
    // Primeiro o corte: a saída para de chegar e a thread emissora acaba
    // ao processar o que já tinha chegado.
    for handle in remote {
        handle
            .detach
            .detached
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some((master, _)) = precise(handle) {
            master.cut();
            continue;
        }
        let master: &dyn MasterPty = &*handle.master;
        if let Some(master) = master.downcast_ref::<crate::daemon::client::DaemonMaster>() {
            if let Err(e) = master.detach(None, Instant::now() + wait) {
                eprintln!("tyba: detach no daemon falhou ({e}); o PTY segue vivo lá");
            }
        }
    }
    let deadline = Instant::now() + wait;
    for handle in remote {
        if let Some(done) = &handle.detach.done {
            let _ = done.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        }
    }
    // Decisão do dono (2026-12-02): o daemon conta como visto só o que o
    // app processou. A thread emissora que não acabou no prazo para no
    // fim do pedaço em curso; o resto da fila volta como não visto no
    // boot (o bloco fecha, o `log.txt` sai inteiro). Pedaço preso além
    // de outro `wait`: sem `processed`, conta como visto o que o daemon
    // mandou até o `Detach` — o que chegou depois do corte se perde,
    // mas nunca repete bloco nem aviso.
    let late = deadline + wait;
    for handle in remote {
        let Some((master, start)) = precise(handle) else {
            continue;
        };
        handle
            .detach
            .stop
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let processed = handle
            .detach
            .progress
            .try_lock_until(late)
            .map(|mut progress| {
                if let Some(mut t) = progress.tap.take() {
                    t.end(TapEnd::Detach);
                }
                start.saturating_add(progress.bytes)
            });
        if let Err(e) = master.detach(processed, late) {
            eprintln!("tyba: detach no daemon falhou ({e}); o PTY segue vivo lá");
        }
    }
}

/// Quanto o "Desanexar" espera a thread emissora processar o que já chegou
/// (o mesmo do ⌘Q).
#[cfg(any(target_os = "linux", target_os = "macos"))]
const DETACH_ON_HOST_WAIT: Duration = Duration::from_millis(500);

/// O estado do shell que não cabe no anel do daemon, guardado no banco
/// (`session_shell`) e reposto no religar (D4). O anel tem 1 MiB: basta um
/// programa escrever mais que isso desde o último prompt para os marcadores
/// do shell saírem dele.
///
/// `None` é "não foi guardado": sessão que nasceu antes da tabela, ou shell
/// que nunca reportou. Ali vale o que o anel disser, como sempre foi.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShellMemory {
    /// O hook do TYBA foi injetado no spawn ([`ScreenState::hook_expected`]).
    pub hook_expected: Option<bool>,
    /// O último modo prompt que o shell reportou (`633;P`).
    pub prompt_mode: Option<bool>,
}

/// Quem grava o modo prompt que o shell reportou, para o religar o repor
/// ([`ShellMemory`]). Devolve se gravou. Instalado no `setup`: o `PtyPool`
/// não conhece o store.
pub type PromptModeRecorder = Arc<dyn Fn(PtyId, bool) -> bool + Send + Sync>;

/// O modo prompt que já foi ao banco, para gravar só a TROCA: o `633;P` chega
/// a cada prompt, e a thread emissora não paga um `UPDATE` por prompt.
#[derive(Default)]
struct PromptModeMemo {
    /// `None` na sessão efêmera e no pool sem gravador (teste).
    record: Option<PromptModeRecorder>,
    last: Mutex<Option<bool>>,
}

impl PromptModeMemo {
    fn offer(&self, id: PtyId, on: bool) {
        let Some(record) = &self.record else {
            return;
        };
        let mut last = self.last.lock();
        // Só conta como gravado se foi: a linha da sessão pode ainda não
        // existir, e o prompt seguinte tenta de novo.
        if *last != Some(on) && record(id, on) {
            *last = Some(on);
        }
    }
}

/// O que o `attach` de um PTY religado (D4) põe na frente da saída: os
/// primeiros `ring` bytes são o anel, e os primeiros `seen` deles um app
/// anterior já tinha processado.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplayCut {
    pub ring: usize,
    pub seen: usize,
    /// Quando começou o comando que estava rodando no ⌘Q — o `started_at_ms`
    /// do checkpoint dele. O que já foi visto é passado com esta hora: o
    /// bloco e o cronômetro do cartão não recomeçam no boot.
    pub started_at_ms: Option<i64>,
    /// Antes do anel houve saída que nenhum app recebeu (transbordou com o
    /// app fechado): o tap ganha [`TAP_LOST_LINE`] antes de tudo.
    pub lost: bool,
    /// O que o banco guardou do shell: vale onde o anel não disser nada.
    pub shell: ShellMemory,
}

/// A linha que o tap de um PTY religado recebe quando parte da saída se
/// perdeu com o app fechado ([`ReplayCut::lost`]): o `log.txt` do nó marca o
/// buraco em vez de juntar as pontas sem aviso.
pub const TAP_LOST_LINE: &[u8] = "[… saída perdida com o TYBA fechado]\n".as_bytes();

/// A mesma marca no PTY recém-nascido: o `attach` do spawn chegou depois do
/// prazo em que o daemon segura a leitura (a ligação travou), e o começo da
/// saída caiu do anel. O app estava aberto: a [`TAP_LOST_LINE`] mentiria.
pub const TAP_LOST_AT_SPAWN_LINE: &[u8] =
    "[… começo da saída perdido antes de o TYBA se ligar à sessão]\n".as_bytes();

/// A linha que marca o buraco no começo do tap, se houve perda: a do PTY
/// religado ([`ReplayCut::lost`]) ou a do recém-nascido (`lost_at_spawn`).
fn tap_lost_line(replay: Option<ReplayCut>, lost_at_spawn: bool) -> Option<&'static [u8]> {
    match replay {
        Some(cut) => cut.lost.then_some(TAP_LOST_LINE),
        None => lost_at_spawn.then_some(TAP_LOST_AT_SPAWN_LINE),
    }
}

/// Como a thread emissora trata um pedaço da saída.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Já processado antes do ⌘Q: refaz tela e captura, nada vai ao banco.
    Seen,
    /// Chegou com o app fechado: o bloco e o histórico vão ao banco, mas
    /// nada avisa (é passado).
    Unseen,
    Live,
}

/// Onde a saída está em relação ao [`ReplayCut`]: corta cada pedaço nas
/// fronteiras do anel. Sem corte, tudo é `Live`.
struct ReplayCursor {
    cut: ReplayCut,
    at: usize,
}

impl ReplayCursor {
    fn new(cut: Option<ReplayCut>) -> Self {
        let cut = cut.unwrap_or_default();
        ReplayCursor {
            cut: ReplayCut {
                seen: cut.seen.min(cut.ring),
                ..cut
            },
            at: 0,
        }
    }

    /// As partes de um pedaço de `len` bytes, na ordem, cada uma com o seu
    /// modo. Pedaço vazio (a cutucada da tela) é `Live`.
    fn split(&mut self, len: usize) -> Vec<(Mode, std::ops::Range<usize>)> {
        if self.at >= self.cut.ring || len == 0 {
            self.at = self.at.saturating_add(len);
            return vec![(Mode::Live, 0..len)];
        }
        let mut parts = Vec::with_capacity(3);
        let mut from = 0;
        for (mode, end) in [
            (Mode::Seen, self.cut.seen),
            (Mode::Unseen, self.cut.ring),
            (Mode::Live, usize::MAX),
        ] {
            if from == len {
                break;
            }
            if self.at >= end {
                continue;
            }
            let take = (end - self.at).min(len - from);
            parts.push((mode, from..from + take));
            from += take;
            self.at += take;
        }
        parts
    }

    /// O anel inteiro já passou (ou não havia anel).
    fn done(&self) -> bool {
        self.at >= self.cut.ring
    }

    /// [`Self::split`] já em pedaços. O anel chega num bloco só, e a tela do
    /// core se limpa no `133;C` DEPOIS de ler o pedaço inteiro: a saída do
    /// comando que viesse junto sumiria. Ao vivo ela chega em leituras
    /// separadas; no replay, cada pedaço acaba logo depois de um BEL (o fim
    /// dos marcos OSC da integração), como uma leitura acabaria.
    fn pieces<'a>(&mut self, whole: &'a [u8]) -> Vec<(Mode, &'a [u8])> {
        let mut out = Vec::new();
        for (mode, range) in self.split(whole.len()) {
            let part = &whole[range];
            if mode == Mode::Live {
                out.push((mode, part));
            } else {
                out.extend(part.split_inclusive(|b| *b == 0x07).map(|p| (mode, p)));
            }
        }
        out
    }
}

#[cfg(test)]
mod replay_cursor_tests {
    use super::{Mode, ReplayCursor, ReplayCut};

    /// A perda no spawn (o `attach` atrasado) ganha a linha dela, que não
    /// fala em TYBA fechado; a do PTY religado segue com a de sempre, e sem
    /// perda não há linha.
    #[test]
    fn a_perda_no_spawn_tem_a_linha_dela() {
        use super::{tap_lost_line, TAP_LOST_AT_SPAWN_LINE, TAP_LOST_LINE};
        let cut = |lost| {
            Some(ReplayCut {
                lost,
                ..Default::default()
            })
        };
        assert_eq!(tap_lost_line(None, true), Some(TAP_LOST_AT_SPAWN_LINE));
        assert_eq!(tap_lost_line(None, false), None);
        assert_eq!(tap_lost_line(cut(true), false), Some(TAP_LOST_LINE));
        assert_eq!(tap_lost_line(cut(false), false), None);
        assert!(!String::from_utf8_lossy(TAP_LOST_AT_SPAWN_LINE).contains("fechado"));
    }

    #[test]
    fn sem_corte_tudo_e_ao_vivo() {
        let mut cursor = ReplayCursor::new(None);
        assert_eq!(cursor.split(10), vec![(Mode::Live, 0..10)]);
    }

    #[test]
    fn o_pedaco_que_cruza_as_fronteiras_e_cortado_nelas() {
        let mut cursor = ReplayCursor::new(Some(ReplayCut {
            ring: 10,
            seen: 4,
            ..Default::default()
        }));
        // O primeiro pedaço é o anel inteiro mais um tanto (não acontece pela
        // fila, mas o corte não pode depender disso).
        assert_eq!(
            cursor.split(12),
            vec![
                (Mode::Seen, 0..4),
                (Mode::Unseen, 4..10),
                (Mode::Live, 10..12)
            ]
        );
        assert_eq!(cursor.split(3), vec![(Mode::Live, 0..3)]);
    }

    #[test]
    fn o_anel_chega_em_varios_pedacos() {
        let mut cursor = ReplayCursor::new(Some(ReplayCut {
            ring: 6,
            seen: 3,
            ..Default::default()
        }));
        assert_eq!(cursor.split(2), vec![(Mode::Seen, 0..2)]);
        assert_eq!(cursor.split(0), vec![(Mode::Live, 0..0)], "a cutucada");
        assert_eq!(
            cursor.split(2),
            vec![(Mode::Seen, 0..1), (Mode::Unseen, 1..2)]
        );
        assert_eq!(cursor.split(2), vec![(Mode::Unseen, 0..2)]);
        assert_eq!(cursor.split(5), vec![(Mode::Live, 0..5)]);
    }

    #[test]
    fn o_anel_se_corta_depois_de_cada_bel_e_o_ao_vivo_nao() {
        let mut cursor = ReplayCursor::new(Some(ReplayCut {
            ring: 9,
            seen: 4,
            ..Default::default()
        }));
        let whole = b"a\x07bc\x07d\x07e\x07fg\x07h";
        let got = cursor.pieces(whole);
        assert_eq!(
            got,
            vec![
                (Mode::Seen, &b"a\x07"[..]),
                (Mode::Seen, &b"bc"[..]),
                (Mode::Unseen, &b"\x07"[..]),
                (Mode::Unseen, &b"d\x07"[..]),
                (Mode::Unseen, &b"e\x07"[..]),
                (Mode::Live, &b"fg\x07h"[..]),
            ]
        );
    }

    #[test]
    fn visto_nunca_passa_do_anel() {
        let mut cursor = ReplayCursor::new(Some(ReplayCut {
            ring: 2,
            seen: 9,
            ..Default::default()
        }));
        assert_eq!(
            cursor.split(4),
            vec![(Mode::Seen, 0..2), (Mode::Live, 2..4)]
        );
    }

    /// Achado do gate do D4: o anel cru no xterm.js faz ele responder a `CSI
    /// 6n`, `CSI c` e `OSC 11;?` pelo `onData`, e a resposta vira digitação
    /// no shell de agora. Do anel, a janela só recebe a foto do core, e só no
    /// fim dele.
    #[test]
    fn nenhum_byte_do_anel_vai_cru_ao_webview() {
        use super::{capture, ingest_piece, ScreenState};
        let mut state = ScreenState::new(24, 80);
        state.attach("main");
        let mut machine = capture::CaptureMachine::new("s".into());
        ingest_piece(
            &mut state,
            &mut machine,
            b"visto\x1b[6n\x1b]11;?\x07",
            0,
            Mode::Seen,
            false,
        );
        assert!(state.take_pending().is_none(), "nada do anel antes do fim");
        ingest_piece(
            &mut state,
            &mut machine,
            b"\x1b[cnao-visto\r\n",
            0,
            Mode::Unseen,
            true,
        );
        let sent = state.take_pending().expect("a foto do core no fim do anel");
        for query in [&b"\x1b[6n"[..], b"\x1b[c", b"\x1b]11;?"] {
            assert!(
                !sent.windows(query.len()).any(|w| w == query),
                "consulta crua {query:?} na janela: {:?}",
                String::from_utf8_lossy(&sent)
            );
        }
        let text = String::from_utf8_lossy(&sent);
        assert!(
            text.contains("visto") && text.contains("nao-visto"),
            "{text:?}"
        );

        // Depois do anel, o ao vivo segue como sempre.
        ingest_piece(&mut state, &mut machine, b"agora", 0, Mode::Live, false);
        assert_eq!(state.take_pending().as_deref(), Some(&b"agora"[..]));
    }

    /// Achado da re-revisão do D4: `contents_formatted` não leva a tela
    /// alternativa nem os modos de entrada. Com vim aberto no ⌘Q, a janela
    /// religada ficaria no buffer normal, e setas e rodinha chegariam erradas.
    #[test]
    fn a_foto_do_fim_do_anel_leva_tela_alternativa_e_modos() {
        use super::{capture, ingest_piece, ScreenState};
        let mut state = ScreenState::new(24, 80);
        state.attach("main");
        let mut machine = capture::CaptureMachine::new("s".into());
        ingest_piece(
            &mut state,
            &mut machine,
            b"\x1b[?1049h\x1b[?1h\x1b[?1000h\x1b[?1006hvim-aberto",
            0,
            Mode::Seen,
            true,
        );
        let sent = state.take_pending().expect("a foto");
        let at = |seq: &[u8]| sent.windows(seq.len()).position(|w| w == seq);
        for seq in [
            &b"\x1b[?1049h"[..],
            b"\x1b[?1h",
            b"\x1b[?1000h",
            b"\x1b[?1006h",
        ] {
            assert!(
                at(seq).is_some(),
                "sem {seq:?}: {:?}",
                String::from_utf8_lossy(&sent)
            );
        }
        assert!(
            at(b"\x1b[?1049h") < at(b"vim-aberto"),
            "a tela alternativa entra antes do conteúdo, que é desenhado nela"
        );
    }

    #[test]
    fn um_anel_todo_novo_e_so_o_que_veio_com_o_app_fechado() {
        let mut cursor = ReplayCursor::new(Some(ReplayCut {
            ring: 3,
            seen: 0,
            ..Default::default()
        }));
        assert_eq!(cursor.split(3), vec![(Mode::Unseen, 0..3)]);
    }
}

impl PtyHandle {
    fn write_raw(&self, data: &[u8]) -> Result<(), PtyError> {
        let mut writer = self.writer.lock();
        writer.write_all(data)?;
        writer.flush()?;
        Ok(())
    }

    /// O alvo do tmux, só quando o protocolo já começou. Enquanto a sessão
    /// está no prelúdio cru — banner, pedido de senha — a resposta é `None` e
    /// o que o dono digita vai como byte, que é o que o `ssh` espera ali.
    fn tmux_target(&self) -> Option<&str> {
        if !self.control.as_ref()?.in_control() {
            return None;
        }
        self.transport.tmux_target()
    }
}

/// Um `send-keys` por lote: colar 200 KB numa linha só daria um comando de
/// meio mega para o lexer do tmux. A ordem entre lotes é a da escrita.
const SEND_KEYS_CHUNK: usize = 512;

/// Como uma sessão ganha (ou não) um observador de tela.
///
/// Fábrica, e não um observador pronto por parâmetro, porque quem sabe montá-lo
/// — registro de manifestos, `SessionManager`, `AppHandle`, prober de processo —
/// só existe junto no `setup` do app. O `PtyPool` não conhece nenhum deles.
pub type ScreenObserverFactory =
    Arc<dyn Fn(PtyId, &SessionKind) -> Option<ScreenObserver> + Send + Sync>;

/// Entrega C — gêmeo de `ScreenObserverFactory`: quem sabe montar o
/// `AuthWatch` (`SessionManager`, `AppHandle`) só existe junto no `setup` do
/// app; o `PtyPool` não conhece nenhum dos dois.
pub type AuthWatchFactory = Arc<dyn Fn(PtyId, &SessionKind) -> Option<AuthWatch> + Send + Sync>;

/// Gêmeo das fábricas acima para o `ssh` digitado: quem resolve o Host
/// (store) e emite o aviso (`AppHandle`) só existe junto no `setup`.
pub type TypedSshFactory = Arc<dyn Fn(PtyId, &SessionKind) -> Option<TypedSshPipe> + Send + Sync>;

/// A detecção do `ssh` digitado de uma sessão, e o que fazer quando um loga.
/// Roda na thread emissora; `on_detect` só informa — nada volta ao PTY.
pub struct TypedSshPipe {
    pub tracker: crate::ssh::typed::TypedSshTracker,
    pub on_detect: Box<dyn FnMut(crate::ssh::typed::Detected) + Send>,
}

/// O observador do marco de login de um Cano, com o que fazer quando ele
/// aparece e quando o processo acaba. Roda na thread leitora: `on_finish` é
/// chamado antes do `on_exit` da sessão, sempre.
pub struct LoginPipe {
    pub watch: CanoWatch,
    pub on_login: Box<dyn FnOnce() + Send>,
    pub on_finish: Box<dyn FnOnce(CanoOutcome) + Send>,
}

/// Quem lê o fluxo do pane além da tela: o `log.txt` do processo do Orbit.
/// Roda na thread emissora, junto com a tela, com os bytes do pane (já sem o
/// protocolo do tmux), e é solto antes do `on_exit` — o que ele grava está
/// no disco quando a sessão avisa que saiu.
pub type OutputTap = Box<dyn Tap>;

/// O que o tap recebe. Um `FnMut(&[u8])` é um tap que só ouve a saída nova.
pub trait Tap: Send {
    /// Saída nova.
    fn feed(&mut self, bytes: &[u8]);
    /// O começo do anel de um PTY religado (D4) que um app anterior já tinha
    /// entregue a este tap: refaz o estado (linha aberta, CSI, `\r`) sem
    /// gravar nada.
    fn prime(&mut self, _bytes: &[u8]) {}
    /// A linha que marca um buraco ([`TAP_LOST_LINE`],
    /// [`TAP_LOST_AT_SPAWN_LINE`]): o que vem depois começa em linha inteira,
    /// mas o começo dela ficou no que se perdeu — quem redige com estado
    /// (chave aberta) não viu o `BEGIN`. Por padrão é saída como outra.
    fn lost(&mut self, line: &[u8]) {
        self.feed(line);
    }
    /// O fluxo acabou, e por quê. Vem antes de o tap ser solto.
    fn end(&mut self, _why: TapEnd) {}
}

impl<F: FnMut(&[u8]) + Send> Tap for F {
    fn feed(&mut self, bytes: &[u8]) {
        self(bytes)
    }
}

/// O que o `on_exit` de uma sessão de host quer dizer ([`PtyPool::host_exit`]).
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostExit {
    /// A conexão caiu sem `Exit`: o processo segue no daemon de lá.
    Dropped(crate::daemon::client::DaemonId),
    /// O dono de lá derrubou a conexão (o "Derrubar" do tailnet, gate do
    /// T7b): o processo segue lá, mas a aba não religa sozinha.
    Held(crate::daemon::client::DaemonId),
    /// O ⌘Q desligou o app: o processo segue lá e o boot religa.
    Quit,
    /// O processo saiu lá.
    Exited,
}

/// Por que o fluxo do tap acabou.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapEnd {
    /// O processo saiu (ou foi morto): a linha aberta é o fim dele.
    Exit,
    /// ⌘Q com o daemon: o processo segue vivo lá e o próximo boot continua
    /// a linha aberta (ver [`Tap::prime`]).
    Detach,
}

/// O token do pane (`SessionManager::prepare_env`), que o daemon guarda
/// como `meta`.
const PANE_TOKEN_ENV: &str = "TYBA_PANE_TOKEN";

/// Quanto o ⌘Q espera, depois do `Detach`, as filas das abas de host
/// acabarem (o `Kill` da aba já encerrada, o link largado). Passou: o app
/// sai mesmo assim, e o que ficou para trás lá é o mesmo da queda do `ssh`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub const HOST_QUIT_WAIT: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct PtyPool {
    ptys: Mutex<HashMap<PtyId, PtyHandle>>,
    observers: Mutex<Option<ScreenObserverFactory>>,
    auth_watchers: Mutex<Option<AuthWatchFactory>>,
    typed_ssh: Mutex<Option<TypedSshFactory>>,
    prompt_mode_recorder: Mutex<Option<PromptModeRecorder>>,
    /// Taps esperando o spawn da sessão ([`PtyPool::set_tap`]).
    taps: Mutex<HashMap<PtyId, OutputTap>>,
    /// Sessões marcadas efêmeras esperando o spawn ([`PtyPool::set_ephemeral`]).
    ephemeral: Mutex<std::collections::HashSet<PtyId>>,
    /// O nome da aba esperando o spawn no daemon ([`PtyPool::set_label`]).
    labels: Mutex<HashMap<PtyId, String>>,
    /// Sessões que varrem o SID também no `exit` ([`PtyPool::set_sweep_on_exit`]).
    sweep_on_exit: Mutex<std::collections::HashSet<PtyId>>,
    /// O daemon que segura os PTYs (D2; padrão desde o D7). `None`:
    /// os PTYs nascem dentro do app, como sempre.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    daemon: Mutex<Option<Arc<crate::daemon::client::DaemonClient>>>,
    /// As janelas e o tamanho da aba de host que caiu (R2 5c): a volta no
    /// mesmo id as herda, como o Cano religado ([`PtyPool::inherited_screen`]).
    /// Sai na volta ou no kill da aba.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    dropped_screens: Mutex<HashMap<PtyId, Inherited>>,
    /// O ⌘Q começou ([`PtyPool::detach_daemon`]): a saída de uma sessão de
    /// host que chegar daqui em diante é o desligar do app, não o fim do
    /// processo lá (R2 bloco 6, ver [`PtyPool::host_exit`]).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    quitting: std::sync::atomic::AtomicBool,
}

/// Uma linha FÍSICA do terminal, como o `vt100` guarda. `wrapped`: o
/// terminal a quebrou por largura (soft-wrap) e ela continua na de baixo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenRow {
    pub text: String,
    pub wrapped: bool,
}

/// O histórico do `vt100` (scrollback e tela), linha física por linha
/// física, com a flag de soft-wrap de cada uma. O `vt100` só mostra a janela
/// visível no deslocamento atual, então a leitura anda o deslocamento do topo
/// até 0 e devolve o deslocamento que estava — tudo sob o lock de quem chama,
/// a tela nunca fica num meio-termo.
fn scrollback_rows<CB: vt100::Callbacks>(parser: &mut vt100::Parser<CB>) -> Vec<ScreenRow> {
    let previous = parser.screen().scrollback();
    let (_, cols) = parser.screen().size();
    // O histórico inteiro, não só uma tela: o vt100 0.16 corrigiu o offset
    // maior que a altura da tela (no 0.15 ele estourava).
    parser.screen_mut().set_scrollback(usize::MAX);
    let depth = parser.screen().scrollback();
    let mut rows = Vec::new();
    for offset in (1..=depth).rev() {
        parser.screen_mut().set_scrollback(offset);
        let screen = parser.screen();
        if let Some(text) = screen.rows(0, cols).next() {
            rows.push(ScreenRow {
                text,
                wrapped: screen.row_wrapped(0),
            });
        }
    }
    parser.screen_mut().set_scrollback(0);
    let screen = parser.screen();
    for (i, text) in screen.rows(0, cols).enumerate() {
        rows.push(ScreenRow {
            text,
            wrapped: screen.row_wrapped(i as u16),
        });
    }
    parser.screen_mut().set_scrollback(previous);
    rows
}

/// O histórico que `bytes` (a saída crua de um PTY, como o anel do daemon)
/// deixa num terminal de `rows`×`cols` com o mesmo scrollback das abas, em
/// linhas físicas ([`ScreenRow`]). Texto CRU, como o
/// [`PtyPool::scrollback_rows`]: é o `tyba capture -S` (S6b), que não tem a
/// tela do pane de outro aparelho, só o anel dele.
pub fn rows_of_output(bytes: &[u8], rows: u16, cols: u16) -> Vec<ScreenRow> {
    // O tamanho vem do outro aparelho: no teto (um par que diz 65535×65535
    // faria o vt100 alocar ~137 GB; gate da S6b).
    let (rows, cols) = (rows.clamp(1, MAX_PEER_ROWS), cols.clamp(1, MAX_PEER_COLS));
    let mut parser = crate::status::screen::new_parser(rows, cols, SCROLLBACK_LINES);
    parser.process(bytes);
    scrollback_rows(&mut parser)
}

#[cfg(test)]
mod scrollback_tests {
    use super::{scrollback_rows, ScreenRow};

    #[test]
    fn the_output_of_another_device_becomes_rows_at_its_size() {
        let rows = super::rows_of_output(b"abcdefghijKLMNOPQRST\r\nfim\r\n", 4, 10);
        assert_eq!(texts(&rows), ["abcdefghij", "KLMNOPQRST", "fim"]);
        assert!(rows[0].wrapped);
        // Tamanho zero (PTY que não disse) não derruba o parser.
        assert!(!super::rows_of_output(b"x", 0, 0).is_empty());
        // Gate da S6b: o tamanho que o par diz fica no teto (65535×65535
        // alocaria ~137 GB). A tela tem no máximo o teto de linhas.
        let huge = super::rows_of_output(b"x", u16::MAX, u16::MAX);
        assert_eq!(huge.len(), usize::from(super::MAX_PEER_ROWS));
        assert!(huge
            .iter()
            .all(|r| r.text.chars().count() <= usize::from(super::MAX_PEER_COLS)));
    }

    fn texts(rows: &[ScreenRow]) -> Vec<&str> {
        rows.iter()
            .map(|r| r.text.as_str())
            .filter(|t| !t.is_empty())
            .collect()
    }

    #[test]
    fn reads_the_whole_history_above_the_screen_in_order() {
        let mut parser = vt100::Parser::new(4, 20, 100);
        for i in 0..3 {
            parser.process(format!("linha {i}\r\n").as_bytes());
        }
        let expected: Vec<String> = (0..3).map(|i| format!("linha {i}")).collect();
        assert_eq!(texts(&scrollback_rows(&mut parser)), expected);

        // Mais fundo que uma tela: vem o histórico inteiro, sem pânico.
        for i in 3..20 {
            parser.process(format!("linha {i}\r\n").as_bytes());
        }
        let expected: Vec<String> = (0..20).map(|i| format!("linha {i}")).collect();
        assert_eq!(texts(&scrollback_rows(&mut parser)), expected);
    }

    #[test]
    fn wrapped_rows_carry_the_flag() {
        let mut parser = vt100::Parser::new(4, 10, 100);
        parser.process(b"abcdefghijKLMNOPQRST\r\nfim\r\n");
        let rows = scrollback_rows(&mut parser);
        assert_eq!(texts(&rows), ["abcdefghij", "KLMNOPQRST", "fim"]);
        assert!(rows[0].wrapped);
        assert!(!rows[1].wrapped);
        assert!(!rows[2].wrapped);
    }

    #[test]
    fn restores_the_scroll_offset_it_found() {
        let mut parser = vt100::Parser::new(4, 20, 100);
        for i in 0..10 {
            parser.process(format!("linha {i}\r\n").as_bytes());
        }
        parser.screen_mut().set_scrollback(3);
        let _ = scrollback_rows(&mut parser);
        assert_eq!(parser.screen().scrollback(), 3);
    }
}

/// A parte visual das ações, sob um lock só.
///
/// `chunk.get` em vez de índice: o recorte vem da máquina e o chunk é o mesmo
/// que a alimentou, mas um descompasso aqui viraria pânico numa thread de PTY —
/// e thread de PTY que morre leva a sessão junto, em silêncio.
fn apply_screen(state: &mut ScreenState, chunk: &[u8], actions: &[capture::Action]) {
    for action in actions {
        match action {
            capture::Action::Live(range) => {
                if state.attached() {
                    if let Some(bytes) = chunk.get(range.clone()) {
                        state.pending.extend_from_slice(bytes);
                    }
                }
            }
            // Bytes próprios, e não recorte: o eco resgatado veio de um chunk
            // que já passou. Vai para a fila sem limpar nada — o prompt
            // primário que o precede continua desenhado, e o `PS2` que o segue
            // entra depois. O core já tem a linha (ele vê o chunk inteiro), o
            // que faltava era a janela anexada.
            capture::Action::LiveEcho(bytes) => {
                if state.attached() {
                    state.pending.extend_from_slice(bytes);
                }
            }
            capture::Action::LiveRestart(range) => {
                if state.attached() {
                    if let Some(bytes) = chunk.get(range.clone()) {
                        state.pending.clear();
                        state.pending.extend_from_slice(CLEAR_SCREEN);
                        state.pending.extend_from_slice(bytes);
                    }
                }
            }
            // Sequência em vez de parser novo: recriar perderia os modos (como
            // o bracketed paste).
            capture::Action::ClearCoreScreen => state.parser.process(CLEAR_SCREEN),
            capture::Action::ResetScreen => {
                // A fila ao vivo é esvaziada porque o bloco assume a saída —
                // mas ela carrega junto as trocas de MODO que o comando fez, e
                // essas não são saída: são estado do terminal.
                //
                // A que dói é a tela alternativa. O `?1049l` do app que morreu
                // costuma cair no MESMO chunk do `133;D` — no transporte de
                // controle é a regra, porque uma leitura do socket traz vários
                // `%output` de uma vez — e some aqui dentro. O core, que viu o
                // chunk inteiro, volta à tela normal; o webview fica desenhando
                // no buffer alternativo: pane em branco, e o front (que lê
                // `buffer.type` do xterm.js) continua dando o teclado a um app
                // que já não existe. Medido com um tmux ANINHADO dentro de uma
                // sessão SSH integrada, contra o VPS do dono, 2026-09-18.
                //
                // O caminho contrário é silêncio de propósito: repetir um
                // `?1049h` salvaria o cursor de novo (DECSC) e estragaria a
                // volta seguinte, e um bloco que termina DENTRO da tela
                // alternativa já deixa os dois lados no mesmo buffer.
                let left_alt_screen = !state.parser.screen().alternate_screen();
                state.parser.process(CLEAR_SCREEN);
                state.pending.clear();
                if state.attached() {
                    if left_alt_screen {
                        state.pending.extend_from_slice(LEAVE_ALT_SCREEN);
                    }
                    state.pending.extend_from_slice(CLEAR_SCREEN);
                }
            }
            // O portão abre com o `633;P` em QUALQUER modo: ele diz que o
            // editor de linha assumiu o terminal, não que o modo prompt está
            // ligado. Ver [`LineEditorGate`].
            capture::Action::PromptMode(on) => {
                state.prompt_mode = *on;
                state.line_editor.mark_open();
            }
            capture::Action::CommandState(command) => state.command = command.clone(),
            capture::Action::Finalize(block) => state.last_exit_code = block.exit_code,
            _ => {}
        }
    }
}

/// Um chunk inteiro sob UM lock só: o parse, a decisão da máquina e o que vai
/// para a fila da tela ao vivo.
///
/// Estar tudo aqui dentro é a invariante, não arrumação. `PtyPool::attach`
/// tranca ESTA mesma tela e faz, nesta ordem: drena a fila, fotografa
/// `contents_formatted()` e só então registra a janela em `attachers`. A foto
/// começa limpando a tela do destino, então tudo que a janela recebeu ANTES
/// dela é inofensivo — mas o que chegar DEPOIS e já estiver dentro da foto é
/// desenhado duas vezes.
///
/// Com o parse e o enfileiramento em seções críticas separadas, um `attach`
/// cabe entre os dois: a foto já traz o efeito do chunk, a janela entra em
/// `attachers`, e o `apply_screen` seguinte vê `attached()` e empurra o MESMO
/// chunk para a fila. O caminho é real — `attach_session` é `async` e roda num
/// worker do runtime, em paralelo com esta thread.
///
/// Passar um `attached()` fotografado no primeiro lock fecharia o caso de UMA
/// janela, mas não o de duas: com outra já anexada, a fotografia diz `true` e
/// o `Live` sai assim mesmo — para quem acabou de anexar, duplicado. O único
/// jeito de a fresta não existir é não haver dois locks.
///
/// O custo cabe: esta seção crítica já carrega o `emit_pending`, que faz base64
/// e atravessa o IPC. Ao lado disso, varrer o chunk atrás de OSC e copiá-lo
/// para a captura não muda de ordem de grandeza — e a tela só tem um usuário
/// quente, que é esta thread.
///
/// O vt100 do core vê o chunk INTEIRO: o recorte da máquina decide o que vira
/// bloco, não o que o terminal desenha.
fn ingest_chunk(
    state: &mut ScreenState,
    machine: &mut capture::CaptureMachine,
    chunk: &[u8],
    now_ms: i64,
) -> Vec<capture::Action> {
    state.parser.process(chunk);
    let alt_screen = state.parser.screen().alternate_screen();
    let actions = machine.on_chunk(chunk, now_ms, alt_screen);
    apply_screen(state, chunk, &actions);
    state.prompt_ready = machine.ready_at_prompt();
    actions
}

/// A foto da tela do core que uma janela recebe ao anexar (e no fim do anel,
/// D4). `contents_formatted` sozinho não leva a tela alternativa nem os modos
/// de entrada: com vim aberto, a janela ficaria no buffer normal e setas e
/// rodinha chegariam erradas. A ordem importa para o xterm.js: entrar na
/// tela alternativa primeiro (o conteúdo é desenhado nela), depois o
/// conteúdo, depois os modos (teclado de aplicação, cursor de aplicação,
/// bracketed paste, mouse). Título fica de fora: ele tem caminho próprio.
fn screen_photo(screen: &vt100::Screen) -> Vec<u8> {
    let mut photo = Vec::new();
    if screen.alternate_screen() {
        photo.extend_from_slice(b"\x1b[?1049h");
    }
    photo.extend(screen.contents_formatted());
    photo.extend(screen.input_mode_formatted());
    photo
}

/// [`ingest_chunk`] para um pedaço já cortado pelo [`ReplayCursor`].
///
/// Nenhum byte do anel (D4) vai cru ao webview: o xterm.js responde às
/// consultas que ele traz (`CSI 6n`, `CSI c`, `OSC 11;?`) pelo `onData`, e a
/// resposta entraria como digitação no shell de agora. O core processa o anel
/// e a fila da janela fica vazia; no último pedaço dele, quem já está anexado
/// recebe a foto do core ([`screen_photo`], que limpa a tela antes de desenhar),
/// a mesma do `attach`. Quem anexar depois recebe a foto pelo `attach`.
fn ingest_piece(
    state: &mut ScreenState,
    machine: &mut capture::CaptureMachine,
    chunk: &[u8],
    now_ms: i64,
    mode: Mode,
    ring_ends: bool,
) -> Vec<capture::Action> {
    let actions = ingest_chunk(state, machine, chunk, now_ms);
    if mode != Mode::Live {
        // Antes do fim do anel a fila só tem bytes dele: o ao vivo vem depois.
        state.pending.clear();
        if ring_ends && state.attached() {
            let snapshot = screen_photo(state.parser.screen());
            state.pending.extend_from_slice(&snapshot);
        }
    }
    actions
}

/// O `ssh` digitado: o estado do comando arma e desarma a detecção, e só a
/// saída DEPOIS do `133;C` alimenta a confirmação de login — o prompt e o eco
/// locais que vêm antes do marcador teriam cara de prompt remoto. O chunk em
/// que o comando acaba já chega desarmado: o prompt local depois do `133;D`
/// também.
fn observe_typed_ssh(
    pipe: &mut TypedSshPipe,
    actions: &[capture::Action],
    chunk: &[u8],
    now_ms: i64,
) {
    const START: &[u8] = b"\x1b]133;C";
    let mut from = 0;
    for action in actions {
        if let capture::Action::CommandState(state) = action {
            pipe.tracker.on_command(
                state.running,
                state.command.as_deref(),
                state.started_at_ms,
                now_ms,
            );
            if state.running {
                // Marcador partido entre chunks: nada deste é saída garantida.
                from = chunk
                    .windows(START.len())
                    .rposition(|w| w == START)
                    .unwrap_or(chunk.len());
            }
        }
    }
    if let Some(detected) = pipe.tracker.feed(&chunk[from..], now_ms) {
        (pipe.on_detect)(detected);
    }
}

/// O OSC 7501 de uma sessão: responde à detecção e acompanha o registro raiz.
///
/// O estado vai para o palpite de tela (que só existe em sessão sem hook); a
/// resposta à detecção vale para toda sessão de transporte cru, para o
/// programa se comportar igual dentro e fora de sessão de agente.
struct ProgramStatusLink {
    scanner: program_status::Osc7501Scanner,
    tracker: program_status::ProgramTracker,
    limiter: program_status::QueryLimiter,
    writer: SharedWriter,
    answers_query: bool,
    /// Uma resposta por vez. A escrita sai numa thread porque a fila de
    /// entrada do PTY pode estar cheia (programa que não lê stdin despejando
    /// consultas), e bloquear a thread emissora pararia a saída — que é o que
    /// o programa espera para voltar a ler. Resposta com outra em voo é
    /// descartada: no máximo uma thread presa por sessão.
    in_flight: Arc<std::sync::atomic::AtomicBool>,
}

impl ProgramStatusLink {
    fn new(writer: SharedWriter, answers_query: bool) -> Self {
        Self {
            scanner: program_status::Osc7501Scanner::new(),
            tracker: program_status::ProgramTracker::new(),
            limiter: program_status::QueryLimiter::new(),
            writer,
            answers_query,
            in_flight: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Devolve se o registro raiz mudou neste chunk. Um aviso por chunk, não
    /// por relatório: programa que alterna estado mil vezes num chunk custa
    /// uma publicação só.
    fn feed(&mut self, chunk: &[u8]) -> bool {
        let mut changed = false;
        for event in self.scanner.feed(chunk) {
            if let program_status::ProgramEvent::Query { bel } = event {
                self.reply(bel);
                continue;
            }
            changed |= self.tracker.apply(&event);
        }
        changed
    }

    fn current(&self) -> Option<&program_status::ProgramStatus> {
        self.tracker.current()
    }

    fn reply(&mut self, bel: bool) {
        use std::sync::atomic::Ordering;
        if !self.answers_query || !self.limiter.allow(Instant::now()) {
            return;
        }
        if self.in_flight.swap(true, Ordering::SeqCst) {
            return;
        }
        let writer = Arc::clone(&self.writer);
        let in_flight = Arc::clone(&self.in_flight);
        let spawned = std::thread::Builder::new()
            .name("osc7501-reply".into())
            .spawn(move || {
                let mut writer = writer.lock();
                let _ = writer.write_all(program_status::query_reply(bel));
                let _ = writer.flush();
                drop(writer);
                in_flight.store(false, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.in_flight.store(false, Ordering::SeqCst);
        }
    }
}

/// O lado não-visual das ações: eventos para o webview, histórico e blocos.
/// Fora do lock de tela — `emit` atravessa IPC e não pode segurar o terminal.
struct ActionSink<R: Runtime> {
    app: AppHandle<R>,
    session_id: PtyId,
    /// O filtro da pasta ([`ScreenState::pane_cwd`]); o `emit` sai sob a
    /// trava dele.
    pane_cwd: Arc<Mutex<pane_cwd::PaneCwd>>,
    command_event: String,
    cwd_event: String,
    prompt_mode_event: String,
    /// `false` na sessão efêmera ([`PtyPool::set_ephemeral`]): nada vai ao
    /// banco, e o bloco só sai como evento.
    persist: bool,
    prompt_mode_memo: PromptModeMemo,
    /// O instante do spawn, até o primeiro `633;P` ao vivo: é o que o
    /// diagnóstico registra como tempo até o primeiro prompt. `None` na sessão
    /// religada (o prompt dela é antigo) e depois de registrado.
    first_prompt: FirstPrompt,
}

/// O relógio do primeiro prompt: desde quando, e de quê (`spawn` ou, no shell
/// reserva, `entrega`).
type FirstPrompt = Arc<Mutex<Option<(Instant, &'static str)>>>;

/// O que a captura manda ao banco. Um ponto só: é aqui que o teste vê o que
/// uma sessão gravaria.
enum Persist {
    History(crate::history::CommandRecord),
    Block(crate::blocks::Finished),
    Checkpoint(crate::blocks::Checkpoint),
    /// D4: o replay retomou o comando do checkpoint e refaz o bloco — o
    /// checkpoint sai.
    CheckpointClear(String),
    /// D4: o replay não retomou (anel aparado sem o `133;C`) — o checkpoint
    /// vira o bloco "sem fim" agora, antes que um comando novo o sobrescreva.
    CheckpointDrain(String),
}

#[cfg(test)]
thread_local! {
    static PERSISTED: std::cell::RefCell<Vec<&'static str>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// O mesmo registro, visível de qualquer thread (a emissora, num teste de
/// ponta a ponta): sessão, o que foi gravado, comando e início.
#[cfg(test)]
static PERSISTED_ROWS: std::sync::Mutex<Vec<(String, &'static str, String, i64)>> =
    std::sync::Mutex::new(Vec::new());

/// A saída dos blocos gravados (sessão, bytes, colunas, linhas), para o teste
/// ver o que o bloco levaria ao disco.
#[cfg(test)]
type PersistedOutput = (String, Vec<u8>, u16, u16);
#[cfg(test)]
static PERSISTED_OUTPUT: std::sync::Mutex<Vec<PersistedOutput>> = std::sync::Mutex::new(Vec::new());

fn persist(work: Persist) {
    #[cfg(test)]
    if let (Persist::Block(b), Ok(mut out)) = (&work, PERSISTED_OUTPUT.lock()) {
        out.push((b.session_id.clone(), b.bytes.clone(), b.cols, b.rows));
    }
    #[cfg(test)]
    if let Ok(mut rows) = PERSISTED_ROWS.lock() {
        rows.push(match &work {
            Persist::History(r) => (
                r.session_id.clone(),
                "history",
                r.command.clone(),
                r.started_at_ms,
            ),
            Persist::Block(b) => (
                b.session_id.clone(),
                "block",
                b.command.clone(),
                b.started_at_ms,
            ),
            Persist::Checkpoint(c) => (
                c.session_id.clone(),
                "checkpoint",
                c.command.clone(),
                c.started_at_ms,
            ),
            Persist::CheckpointClear(s) => (s.clone(), "checkpoint-clear", String::new(), 0),
            Persist::CheckpointDrain(s) => (s.clone(), "checkpoint-drain", String::new(), 0),
        });
    }
    #[cfg(test)]
    PERSISTED.with(|log| {
        log.borrow_mut().push(match &work {
            Persist::History(_) => "history",
            Persist::Block(_) => "block",
            Persist::Checkpoint(_) => "checkpoint",
            Persist::CheckpointClear(_) => "checkpoint-clear",
            Persist::CheckpointDrain(_) => "checkpoint-drain",
        })
    });
    match work {
        Persist::History(record) => crate::history::record(record),
        Persist::Block(finished) => crate::blocks::finalize(finished),
        Persist::Checkpoint(cp) => crate::blocks::submit(crate::blocks::Work::Save(cp)),
        Persist::CheckpointClear(s) => crate::blocks::submit(crate::blocks::Work::Clear(s)),
        Persist::CheckpointDrain(s) => crate::blocks::submit(crate::blocks::Work::Drain(s)),
    }
}

impl<R: Runtime> ActionSink<R> {
    /// Devolve `true` quando um comando começou — é o sinal para reiniciar o
    /// relógio do checkpoint.
    fn run(&self, actions: Vec<capture::Action>, cols: u16, rows: u16) -> bool {
        self.run_as(actions, cols, rows, Mode::Live)
    }

    /// [`Self::run`] num pedaço do replay (D4): o que já foi gravado antes do
    /// ⌘Q (`Seen`) não vai ao banco de novo — nem histórico, nem bloco, nem a
    /// limpeza de um `clear` antigo —, e o que é passado não acorda o `tyba
    /// run --wait`. Estado (comando, cwd, modo prompt) sai sempre.
    fn run_as(&self, actions: Vec<capture::Action>, cols: u16, rows: u16, mode: Mode) -> bool {
        let mut started = false;
        for action in actions {
            match action {
                // Um payload por estado, e o estado vem pronto da máquina. Já
                // foram três ações — `Running`, `Idle`, `Continuation` — e cada
                // uma montava aqui um `SessionCommandPayload` COMPLETO com os
                // campos que não conhecia zerados. Como o front substitui o
                // objeto da sessão a cada payload, a última a sair apagava as
                // anteriores: o `Continuation` do fim do chunk derrubava o
                // `Running` empurrado um instante antes.
                capture::Action::CommandState(state) => {
                    started |= state.running;
                    let _ = self.app.emit(&self.command_event, state);
                }
                capture::Action::Record(_) if mode == Mode::Seen => {}
                capture::Action::Record(record) => {
                    if self.persist {
                        persist(Persist::History(record));
                    } else {
                        // Sessão efêmera: o ↑ e o cinza da linha do TYBA leem
                        // este, só em memória e já redigido.
                        crate::history::LIVE.remember(record);
                    }
                }
                capture::Action::ShellPath(path) => {
                    crate::completion::binary::set_path(&self.session_id.to_string(), &path);
                }
                capture::Action::ShellCommands(batch) => {
                    crate::completion::binary::absorb_reported(
                        &self.session_id.to_string(),
                        &batch,
                    );
                }
                capture::Action::Wipe if mode == Mode::Seen => {}
                capture::Action::Wipe => {
                    crate::blocks::submit(crate::blocks::Work::Wipe(self.session_id.to_string()))
                }
                capture::Action::Finalize(_) if mode == Mode::Seen => {}
                capture::Action::Finalize(block) => {
                    // `tyba run --wait` esperando este pane? Só então copia.
                    if mode == Mode::Live {
                        crate::cli::waiters::offer(&self.session_id.to_string(), || {
                            crate::cli::waiters::Done {
                                exit_code: block.exit_code,
                                bytes: block.bytes.clone(),
                                cols,
                                rows,
                            }
                        });
                    }
                    let finished = crate::blocks::Finished {
                        session_id: self.session_id.to_string(),
                        command: block.command,
                        exit_code: block.exit_code,
                        cwd: block.cwd,
                        started_at_ms: block.started_at_ms,
                        finished_at_ms: block.finished_at_ms,
                        bytes: block.bytes,
                        cols,
                        rows,
                        dropped: block.dropped,
                        alt_screen: block.alt_screen,
                    };
                    if self.persist {
                        persist(Persist::Block(finished));
                    } else {
                        crate::blocks::show(finished);
                    }
                }
                // Emitido a CADA prompt, não só na mudança: um evento só chega
                // a quem já estava ouvindo, e quem assinou tarde ficaria sem
                // saber para sempre — foi o que deixou a linha de comando sem
                // aparecer.
                capture::Action::PromptMode(on) => {
                    if mode == Mode::Live {
                        if let Some((since, what)) = self.first_prompt.lock().take() {
                            crate::diag!(
                                "pty",
                                "sessão {}: primeiro prompt {} ms depois de {what}",
                                self.session_id,
                                crate::diag::ms(since)
                            );
                        }
                    }
                    let _ = self.app.emit(
                        &self.prompt_mode_event,
                        SessionPromptModePayload { prompt_mode: on },
                    );
                    self.prompt_mode_memo.offer(self.session_id, on);
                }
                capture::Action::Cwd(payload) => {
                    let mut pane = self.pane_cwd.lock();
                    if let Some(payload) = pane.offer(payload) {
                        let _ = self.app.emit(&self.cwd_event, payload);
                        let _ = self.app.emit(EVENT_CWD_CHANGED, self.session_id);
                    }
                }
                capture::Action::Live(_)
                | capture::Action::LiveEcho(_)
                | capture::Action::LiveRestart(_)
                | capture::Action::ClearCoreScreen
                | capture::Action::ResetScreen => {}
            }
        }
        started
    }

    /// Checkpoint do comando longo em voo. Devolve `true` quando gravou — é o
    /// sinal para reiniciar o relógio. A sessão efêmera nunca grava: o
    /// checkpoint vai para o disco (redigido, `blocks::for_disk`), e o dreno
    /// do boot o vira bloco.
    /// D4, no fim do que o app anterior já tinha visto: a captura retomou o
    /// comando do checkpoint (está capturando desde a hora dele)? Então o
    /// replay refaz o bloco e o checkpoint sai. Senão — o anel aparado chegou
    /// sem o `133;C` —, nada refaria o bloco, e o checkpoint vira o "sem fim".
    fn settle_checkpoint(&self, machine: &capture::CaptureMachine, started_at_ms: i64) {
        if !self.persist {
            return;
        }
        let session = self.session_id.to_string();
        persist(if machine.capturing_since() == Some(started_at_ms) {
            Persist::CheckpointClear(session)
        } else {
            Persist::CheckpointDrain(session)
        });
    }

    fn checkpoint(&self, machine: &capture::CaptureMachine, cols: u16, rows: u16) -> bool {
        if !self.persist {
            return false;
        }
        // Sem isto, um crash no meio de um comando longo perde a saída
        // inteira: o bloco só nasce no `133;D`.
        let Some(snapshot) = machine.checkpoint(now_ms()) else {
            return false;
        };
        persist(Persist::Checkpoint(crate::blocks::Checkpoint {
            session_id: self.session_id.to_string(),
            command: snapshot.command,
            started_at_ms: snapshot.started_at_ms,
            bytes: snapshot.bytes,
            dropped: snapshot.dropped,
            cols,
            rows,
        }));
        true
    }
}

impl PtyPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Liga o daemon: daqui em diante as sessões da grade nascem nele.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn set_daemon(&self, client: Arc<crate::daemon::client::DaemonClient>) {
        *self.daemon.lock() = Some(client);
    }

    /// Os PTYs que seguem vivos no daemon (D4): os que o boot religa no
    /// mesmo id. Vazio sem daemon ou se ele não responder.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn daemon_alive(&self) -> Vec<crate::daemon::protocol::PtyInfo> {
        self.daemon_list()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.exited.is_none())
            .collect()
    }

    /// O que o daemon diz agora do PTY `id` (vivo ou não). `None`: sem
    /// daemon, sem resposta, ou o daemon não o tem.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn daemon_info(&self, id: PtyId) -> Option<crate::daemon::protocol::PtyInfo> {
        let daemon = self.daemon.lock().clone()?;
        daemon.list().ok()?.into_iter().find(|p| p.id == id)
    }

    /// O cliente do daemon ligado a este pool (o registro de sessões, S2b).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn daemon_client(&self) -> Option<Arc<crate::daemon::client::DaemonClient>> {
        self.daemon.lock().clone()
    }

    /// Os PTYs que o daemon tem, para o boot, inclusive os que saíram com o
    /// app fechado (o do Orbit religa e fecha o nó pela saída). `None`: sem
    /// daemon, ou ele não respondeu — na dúvida, o boot não religa nem mata
    /// nada do Orbit.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn daemon_list(&self) -> Option<Vec<crate::daemon::protocol::PtyInfo>> {
        let daemon = self.daemon.lock().clone()?;
        match daemon.list() {
            Ok(ptys) => Some(ptys),
            Err(e) => {
                eprintln!("tyba: daemon não listou os PTYs ({e}); nenhuma sessão religa");
                None
            }
        }
    }

    /// Há daemon ligado a este pool.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn has_daemon(&self) -> bool {
        self.daemon.lock().is_some()
    }

    /// Religa a sessão `info.id` ao PTY que seguiu vivo no daemon (D4): mesmo
    /// id, sem spawn. A tela e a captura se refazem com o anel em modo replay
    /// (ver [`ReplayCut`]); dali em diante é uma sessão como as outras.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn reattach<R: Runtime>(
        &self,
        app: AppHandle<R>,
        info: &crate::daemon::protocol::PtyInfo,
        kind: &SessionKind,
        started_at_ms: Option<i64>,
        shell: ShellMemory,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> Result<(), PtyError> {
        let daemon = self
            .daemon
            .lock()
            .clone()
            .ok_or_else(|| PtyError::Spawn("sem daemon".into()))?;
        let back = daemon
            .reattach(info)
            .map_err(|e| PtyError::Spawn(format!("daemon: {e}")))?;
        let cut = ReplayCut {
            ring: back.ring,
            seen: back.seen,
            started_at_ms,
            lost: back.lost,
            shell,
        };
        self.spawn_inner(
            app,
            info.id,
            CommandBuilder::new(""),
            None,
            None,
            info.cols,
            info.rows,
            kind,
            None,
            Transport::Raw,
            Some(Born {
                pair: back.pair,
                replay: Some(cut),
                host: None,
            }),
            on_exit,
        )
    }

    /// [`PtyPool::reattach`] da sessão do Orbit (D5 fatia 3): efêmera ANTES
    /// de religar — o replay do anel passa pela captura, e sem a marca o que
    /// o agente rodou com o app fechado iria ao banco (princípio 10). Falhou:
    /// a memória que a marca abriu fecha junto.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn reattach_ephemeral<R: Runtime>(
        &self,
        app: AppHandle<R>,
        info: &crate::daemon::protocol::PtyInfo,
        kind: &SessionKind,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> Result<(), PtyError> {
        let id = info.id;
        self.set_ephemeral(id);
        let back = self.reattach(app, info, kind, None, ShellMemory::default(), on_exit);
        if back.is_err() {
            self.ephemeral.lock().remove(&id);
            crate::blocks::LIVE.close(&id.to_string());
            crate::history::LIVE.close(&id.to_string());
        }
        back
    }

    /// R2 bloco 3: uma sessão nova no daemon de um host SSH, pelo `client`
    /// do link dele. Só vai o `spawn` montado para o servidor (nunca o env,
    /// a pasta nem o token deste app). Qualquer falha é a falha da aba: o
    /// PTY nunca nasce no app no lugar (uma aba remota não vira shell local
    /// em silêncio). `keep` segura o link enquanto a aba vive.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_on_host<R: Runtime>(
        &self,
        app: AppHandle<R>,
        session_id: PtyId,
        client: &Arc<crate::daemon::client::DaemonClient>,
        spawn: crate::daemon::client::RemoteSpawn,
        keep: Box<dyn std::any::Any + Send + Sync>,
        cols: u16,
        rows: u16,
        kind: &SessionKind,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> Result<(), PtyError> {
        if !client.is_remote() {
            return Err(PtyError::Spawn(
                "a sessão de host só nasce no daemon remoto".into(),
            ));
        }
        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        // Pelo tailnet (T6b) o spawn é montado do outro lado (o portão): vão
        // só o id, o tamanho e o nome.
        let pair = if client.is_tailnet() {
            client.spawn_tailnet(session_id, size, spawn.label)
        } else {
            client.spawn_remote(
                session_id,
                spawn,
                size,
                crate::daemon::protocol::Sweep::Never,
            )
        }
        .map_err(|e| PtyError::Spawn(format!("daemon do host: {e}")))?;
        // O link fica de pé até o kill abaixo: largado antes (o `spawn_inner`
        // que falha solta o `keep` dele), o cliente já estaria fechado e o
        // processo ficaria lá sem dono (gate do 3b-3).
        let keep: Arc<dyn std::any::Any + Send + Sync> = Arc::from(keep);
        let (resizer, asker, namer) = (Arc::clone(client), Arc::clone(client), Arc::clone(client));
        let on_host = HostOps {
            resize: Box::new(move |cols, rows| resizer.resize_pty(session_id, cols, rows)),
            line_echo: Box::new(move || asker.line_echo(session_id)),
            label: Box::new(move |label| namer.set_label(session_id, label)),
            keep: Box::new(Arc::clone(&keep)),
        };
        let spawned = self.spawn_inner(
            app,
            session_id,
            CommandBuilder::new(""),
            None,
            None,
            cols,
            rows,
            kind,
            None,
            Transport::Raw,
            Some(Born {
                pair,
                replay: None,
                host: Some(on_host),
            }),
            on_exit,
        );
        if spawned.is_err() {
            // Nasceu lá e a aba não abriu: não fica processo sem dono.
            let _ = client.kill(session_id);
        }
        drop(keep);
        spawned
    }

    /// R2 bloco 4: abre aqui uma sessão que já vive no daemon de um host
    /// (criada por outro TYBA, ou por este antes). A tela se refaz pelo anel
    /// em modo replay, como no [`PtyPool::reattach`]; o resto é o caminho do
    /// [`PtyPool::spawn_on_host`]. Se a aba não abrir, a sessão segue lá:
    /// ela não nasceu aqui, então nada é morto — salvo quando a thread
    /// leitora ou a emissora não sobe (o `spawn_inner` mata pelo caminho de
    /// sempre; registrado no gate do 4b).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn attach_on_host<R: Runtime>(
        &self,
        app: AppHandle<R>,
        info: &crate::daemon::protocol::PtyInfo,
        client: &Arc<crate::daemon::client::DaemonClient>,
        keep: Box<dyn std::any::Any + Send + Sync>,
        kind: &SessionKind,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> Result<(), PtyError> {
        if !client.is_remote() {
            return Err(PtyError::Spawn(
                "a sessão de host só abre pelo daemon remoto".into(),
            ));
        }
        let session_id = info.id;
        // A volta de uma queda (R2 5c): o PTY de lá ganha o tamanho que o
        // pane tem agora (o resize da queda deu `NotFound`), e o
        // `spawn_inner` herda as janelas.
        let resized = self
            .dropped_screens
            .lock()
            .get(&session_id)
            .filter(|i| i.sized)
            .map(|i| i.size)
            .filter(|&(cols, rows)| (cols, rows) != (info.cols, info.rows));
        if let Some((cols, rows)) = resized {
            let _ = client.resize_pty(session_id, cols, rows);
        }
        let back = client
            .reattach(info)
            .map_err(|e| PtyError::Spawn(format!("daemon do host: {e}")))?;
        let cut = ReplayCut {
            ring: back.ring,
            seen: back.seen,
            started_at_ms: None,
            lost: back.lost,
            shell: ShellMemory::default(),
        };
        let (resizer, asker, namer) = (Arc::clone(client), Arc::clone(client), Arc::clone(client));
        let on_host = HostOps {
            resize: Box::new(move |cols, rows| resizer.resize_pty(session_id, cols, rows)),
            line_echo: Box::new(move || asker.line_echo(session_id)),
            label: Box::new(move |label| namer.set_label(session_id, label)),
            keep,
        };
        self.spawn_inner(
            app,
            session_id,
            CommandBuilder::new(""),
            None,
            None,
            info.cols,
            info.rows,
            kind,
            None,
            Transport::Raw,
            Some(Born {
                pair: back.pair,
                replay: Some(cut),
                host: Some(on_host),
            }),
            on_exit,
        )
    }

    /// ⌘Q com o daemon (D4): as sessões que moram nele saem do pool SEM
    /// morrer. A saída de cada uma é cortada, a thread emissora processa o
    /// que já tinha chegado e acaba sem `on_exit` (espera até `wait` no
    /// total, e até outro `wait` pelo pedaço em curso), e o `Detach` diz ao
    /// daemon até onde ela processou. O resto do pool fica para o
    /// `kill_all` de sempre.
    ///
    /// As do Orbit (agente, Terminal, Processo) também: o run delas fica
    /// aberto e o boot as religa ao nó (D5, [`crate::orbit::run::Runs::restore`]).
    ///
    /// Sessão de host (R2 bloco 6): a escrita do `Detach` tem o mesmo prazo
    /// (um `ssh` parado não segura o ⌘Q); a já encerrada sai da tabela de lá
    /// com o `Kill` que, como o de sempre, vai pela fila da aba; e o ⌘Q
    /// espera, até [`HOST_QUIT_WAIT`], cada fila acabar e largar o link
    /// (o `Kill` dos `late_kill`, o `-O cancel` do forward), em vez de deixar
    /// isso disputando com o fim do processo.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn detach_daemon(&self, wait: Duration) {
        self.quitting
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let remote: Vec<(PtyId, PtyHandle)> = {
            let mut ptys = self.ptys.lock();
            let ids: Vec<PtyId> = ptys
                .iter()
                .filter(|(_, h)| h.in_daemon)
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter()
                .filter_map(|id| Some((id, ptys.remove(&id)?)))
                .collect()
        };
        // D6: a aba da grade cujo processo já saiu (o `/exit` com a aba
        // aberta) não volta no boot: sai da tabela do daemon com o `Kill`, em
        // vez de ficar lá para sempre segurando o daemon vivo. O `try_wait`
        // do filho do daemon só lê o `Exit` que chegou, não colhe nada. A do
        // Orbit segue como antes: o boot a religa (#485).
        let ephemeral = self.ephemeral.lock().clone();
        let mut hosts = Vec::new();
        let remote: Vec<PtyHandle> = remote
            .into_iter()
            .filter_map(|(id, mut handle)| {
                let grid = !ephemeral.contains(&id);
                if grid && matches!(handle.child.try_wait(), Ok(Some(_))) {
                    match &handle.on_host {
                        Some(host) => {
                            host.kill();
                            hosts.extend(host.finished.lock().take());
                        }
                        None => {
                            let _ = handle.child.kill();
                        }
                    }
                    return None;
                }
                Some(handle)
            })
            .collect();
        detach_handles(&remote, wait);
        // As filas das abas de host acabam quando o handle sai: cada uma larga
        // o link dela, e a última de um host fecha a conexão de controle.
        hosts.extend(
            remote
                .iter()
                .filter_map(|h| h.on_host.as_ref())
                .filter_map(|host| host.finished.lock().take()),
        );
        drop(remote);
        let end = Instant::now() + HOST_QUIT_WAIT;
        for finished in hosts {
            let _ = finished.recv_timeout(end.saturating_duration_since(Instant::now()));
        }
    }

    /// O ⌘Q começou ([`Self::detach_daemon`]).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn quitting(&self) -> bool {
        self.quitting.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Instalada uma vez, no `setup`. Sem ela nenhuma sessão observa tela — que
    /// é o estado de um `PtyPool` de teste.
    pub fn set_screen_observers(&self, factory: ScreenObserverFactory) {
        *self.observers.lock() = Some(factory);
    }

    /// Entrega C — gêmeo de `set_screen_observers`: instalada uma vez, no
    /// `setup`. Sem ela nenhuma sessão de agente Claude ganha o scanner de
    /// auth de runtime.
    pub fn set_auth_watchers(&self, factory: AuthWatchFactory) {
        *self.auth_watchers.lock() = Some(factory);
    }

    /// Instalada uma vez, no `setup`: sem ela nenhuma sessão detecta `ssh`
    /// digitado.
    pub fn set_typed_ssh(&self, factory: TypedSshFactory) {
        *self.typed_ssh.lock() = Some(factory);
    }

    /// Instalado uma vez, no `setup`: sem ele o modo prompt de nenhuma sessão
    /// vai ao banco, e o religar repõe só o que o anel trouxer.
    pub fn set_prompt_mode_recorder(&self, recorder: PromptModeRecorder) {
        *self.prompt_mode_recorder.lock() = Some(recorder);
    }

    /// O próximo spawn de `id` entrega o fluxo do pane a `tap`. Spawn que
    /// falha deixa o tap aqui: quem o pôs tira com [`PtyPool::clear_tap`].
    pub fn set_tap(&self, id: PtyId, tap: OutputTap) {
        self.taps.lock().insert(id, tap);
    }

    pub fn clear_tap(&self, id: PtyId) {
        self.taps.lock().remove(&id);
    }

    /// O próximo spawn de `id` é efêmero (sessão de um nó do Orbit): nada do
    /// que a captura vê vai ao banco — nem histórico, nem bloco, nem
    /// checkpoint; o bloco só sai como evento para a tela viva —, e o kill
    /// derruba todo process group da sessão POSIX do líder, não só o dele
    /// (princípios #9 e #10). Consumido pelo spawn, que falhe ou não.
    ///
    /// No lugar do banco, a memória: blocos e histórico desta sessão ficam em
    /// `blocks::LIVE` e `history::LIVE`, abertos aqui e fechados no `dispose`.
    pub fn set_ephemeral(&self, id: PtyId) {
        self.ephemeral.lock().insert(id);
        crate::blocks::LIVE.open(&id.to_string());
        crate::history::LIVE.open(&id.to_string());
    }

    /// O nome da aba que o próximo spawn de `id` grava no daemon (decisão 13
    /// do R2): a lista de outro TYBA mostra a sessão por ele. Consumido pelo
    /// spawn, com ou sem daemon.
    pub fn set_label(&self, id: PtyId, label: String) {
        self.labels.lock().insert(id, label);
    }

    /// O próximo spawn de `id` (já efêmero) varre a sessão POSIX também
    /// quando o próprio líder sai, não só no kill: é o nó Terminal do Orbit,
    /// cujo `exit` deixaria o job de fundo órfão com a porta presa. Os outros
    /// nós (Processo, Agente) não: um `nohup bun run dev &` que sobrevive à
    /// saída do script é o comportamento esperado ali. Consumido pelo spawn.
    pub fn set_sweep_on_exit(&self, id: PtyId) {
        self.sweep_on_exit.lock().insert(id);
    }

    /// Acorda a thread emissora para reavaliar a tela desta sessão.
    ///
    /// Chamado quando o poll de processo descobre (ou perde) o binário de um
    /// agente: a decisão de identidade tem duas entradas e só uma delas — a
    /// tela — gera flush sozinha. Sem esta cutucada, `claude` cru que sobe e
    /// deixa a tela parada nunca entraria na lista.
    ///
    /// Chunk vazio de propósito: atravessa o mesmo caminho de sempre, não
    /// escreve byte nenhum no parser e faz o laço chegar ao recorte. `try_send`
    /// porque fila cheia significa saída correndo — a reavaliação já vem por
    /// conta própria, e bloquear a thread do poll para dizer "reavalie" seria
    /// pagar caro para não mudar nada.
    pub fn nudge_screen(&self, id: PtyId) -> bool {
        let ptys = self.ptys.lock();
        let Some(handle) = ptys.get(&id) else {
            return false;
        };
        // `upgrade` falha quando a thread leitora já morreu — sessão encerrada
        // que ainda não saiu do mapa não é cutucada.
        let Some(nudge) = handle.nudge.upgrade() else {
            return false;
        };
        nudge.try_send(Vec::new()).is_ok()
    }

    /// O que observa a tela desta sessão, se a fábrica estiver instalada e o
    /// tipo da sessão admitir palpite de tela.
    ///
    /// Resolvido aqui dentro, e não recebido pronto de quem chama o `spawn`:
    /// um parâmetro a mais numa função de doze é um parâmetro que alguém passa
    /// `None` sem que nada acuse.
    fn screen_pipe(&self, id: PtyId, kind: &SessionKind) -> Option<ScreenPipe> {
        let factory = self.observers.lock().clone()?;
        factory(id, kind).map(ScreenPipe::new)
    }

    /// Entrega C — o que escuta o stream cru desta sessão pra auth de
    /// runtime, se a fábrica estiver instalada e a sessão admitir
    /// (`SessionKind::Agent` com tabela não-vazia — ver `AuthWatch::new` /
    /// `patterns_for`, R10 do contrato de cobertura).
    fn auth_pipe(&self, id: PtyId, kind: &SessionKind) -> Option<AuthWatch> {
        let factory = self.auth_watchers.lock().clone()?;
        factory(id, kind)
    }

    fn typed_ssh_pipe(&self, id: PtyId, kind: &SessionKind) -> Option<TypedSshPipe> {
        let factory = self.typed_ssh.lock().clone()?;
        factory(id, kind)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn<R: Runtime>(
        &self,
        app: AppHandle<R>,
        session_id: PtyId,
        cmd: CommandBuilder,
        env: Option<&HashMap<String, String>>,
        jail: Option<Box<dyn JailedSpawner>>,
        cols: u16,
        rows: u16,
        kind: &SessionKind,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> Result<(), PtyError> {
        self.spawn_inner(
            app,
            session_id,
            cmd,
            env,
            jail,
            cols,
            rows,
            kind,
            None,
            Transport::Raw,
            None,
            on_exit,
        )
    }

    /// O `spawn` com o transporte na mão — é por aqui que uma SSH Session
    /// integrada nasce falando o protocolo de controle do tmux. `spawn` e
    /// `spawn_cano` são este mesmo caminho com [`Transport::Raw`].
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_transport<R: Runtime>(
        &self,
        app: AppHandle<R>,
        session_id: PtyId,
        cmd: CommandBuilder,
        env: Option<&HashMap<String, String>>,
        jail: Option<Box<dyn JailedSpawner>>,
        cols: u16,
        rows: u16,
        kind: &SessionKind,
        login: Option<LoginPipe>,
        transport: Transport,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> Result<(), PtyError> {
        self.spawn_inner(
            app, session_id, cmd, env, jail, cols, rows, kind, login, transport, None, on_exit,
        )
    }

    /// Spawn de um Cano: igual ao [`Self::spawn`], com o observador do marco de
    /// login na thread leitora.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_cano<R: Runtime>(
        &self,
        app: AppHandle<R>,
        session_id: PtyId,
        cmd: CommandBuilder,
        cols: u16,
        rows: u16,
        kind: &SessionKind,
        login: LoginPipe,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> Result<(), PtyError> {
        self.spawn_inner(
            app,
            session_id,
            cmd,
            None,
            None,
            cols,
            rows,
            kind,
            Some(login),
            Transport::Raw,
            None,
            on_exit,
        )
    }

    /// Um Cano religado no mesmo id é a mesma SSH Session na tela: o pane
    /// continua anexado e o PTY novo nasce do tamanho que o pane tem agora.
    /// Sem isso o `ScreenState` novo nasce sem janelas e o pane fica mudo.
    fn inherited_screen(&self, id: PtyId, kind: &SessionKind) -> Option<Inherited> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if matches!(kind, SessionKind::Remote { .. }) {
            return self.dropped_screens.lock().remove(&id);
        }
        if !matches!(kind, SessionKind::Ssh { .. }) {
            return None;
        }
        let ptys = self.ptys.lock();
        let previous = ptys.get(&id)?;
        let screen = previous.screen.lock();
        Some(Inherited {
            size: previous.size,
            sized: true,
            attachers: screen.attachers.clone(),
        })
    }

    /// O [`Self::spawn_inner_unlogged`] com o que entrou e o que saiu no log
    /// de diagnóstico. Nunca o env; do `ssh`, opções e destino (é o que se
    /// depura em campo), com o comando remoto trocado pelo tamanho dele — de
    /// agente/shell, o programa e quantos argumentos, já que o argv de um
    /// agente pode levar o prompt.
    #[allow(clippy::too_many_arguments)]
    fn spawn_inner<R: Runtime>(
        &self,
        app: AppHandle<R>,
        session_id: PtyId,
        cmd: CommandBuilder,
        env: Option<&HashMap<String, String>>,
        jail: Option<Box<dyn JailedSpawner>>,
        cols: u16,
        rows: u16,
        kind: &SessionKind,
        login: Option<LoginPipe>,
        transport: Transport,
        born: Option<Born>,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> Result<(), PtyError> {
        if crate::diag::enabled() {
            let argv = cmd.get_argv();
            let shown = if matches!(kind, SessionKind::Ssh { .. }) {
                crate::diag::ssh_argv_for_log(argv)
            } else {
                format!("{:?} +{} args", argv.first(), argv.len().saturating_sub(1))
            };
            crate::diag!(
                "pty",
                "spawn {session_id} kind={kind:?} argv={shown} cwd={:?} jaula={} login={} \
                 transporte={} religado={} size={cols}x{rows}",
                cmd.get_cwd(),
                jail.is_some(),
                login.is_some(),
                if matches!(transport, Transport::Raw) {
                    "raw"
                } else {
                    "tmux_control"
                },
                born.is_some()
            );
        }
        let result = self.spawn_inner_unlogged(
            app, session_id, cmd, env, jail, cols, rows, kind, login, transport, born, on_exit,
        );
        match &result {
            Ok(()) => crate::diag!("pty", "spawn {session_id} ok"),
            Err(e) => crate::diag!("pty", "spawn {session_id} falhou: {e}"),
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_inner_unlogged<R: Runtime>(
        &self,
        app: AppHandle<R>,
        session_id: PtyId,
        mut cmd: CommandBuilder,
        env: Option<&HashMap<String, String>>,
        jail: Option<Box<dyn JailedSpawner>>,
        cols: u16,
        rows: u16,
        kind: &SessionKind,
        login: Option<LoginPipe>,
        transport: Transport,
        born: Option<Born>,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> Result<(), PtyError> {
        // Só o spawn novo mede o primeiro prompt: o da sessão religada é antigo.
        let first_prompt: FirstPrompt = Arc::new(Mutex::new(
            born.is_none().then(|| (Instant::now(), "spawn")),
        ));
        let inherited = self.inherited_screen(session_id, kind);
        let (cols, rows) = inherited
            .as_ref()
            .filter(|i| i.sized)
            .map_or((cols, rows), |i| i.size);
        // O palpite de tela nasce com o PTY e morre com ele. Sessão de agente
        // do TYBA não recebe nenhum: onde há hook, a tela não opina.
        let pipe = self.screen_pipe(session_id, kind);
        // Entrega C: o inverso do palpite de tela acima — só sessão de
        // AGENTE (Claude Code, hoje) ganha o scanner de auth de runtime.
        let auth_watch = self.auth_pipe(session_id, kind);
        let mut typed_ssh = self.typed_ssh_pipe(session_id, kind);
        let tap = self.taps.lock().remove(&session_id);
        let ephemeral = self.ephemeral.lock().remove(&session_id);
        #[cfg_attr(
            not(any(target_os = "linux", target_os = "macos")),
            allow(unused_variables)
        )]
        let label = self.labels.lock().remove(&session_id);
        let sweep_on_exit = self.sweep_on_exit.lock().remove(&session_id);
        if let Some(env) = env {
            // O token do pane fica: é ele que vai como `meta` ao daemon, e o
            // PTY da grade sem `meta` o boot não mata como órfão (bloco 6).
            let token = cmd.get_env(PANE_TOKEN_ENV).map(|t| t.to_os_string());
            cmd.env_clear();
            for (k, v) in env {
                cmd.env(k, v);
            }
            if let Some(token) = token {
                cmd.env(PANE_TOKEN_ENV, token);
            }
        }

        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };

        // Camada A do Windows: quando há jaula, o agente sobe pelo spawn enjaulado
        // (ConPTY sob token restrito), não pelo PTY nativo. Reader/writer/child
        // seguem idênticos daqui pra baixo — a trait devolve os mesmos objetos.
        // D2: sessão da grade nasce no daemon quando ele está ligado. Fica no
        // app o Cano (que religa no mesmo id e sobrevive pelo tmux remoto).
        // D4: o PTY religado já existe no daemon — sem spawn.
        // D5: a sessão do Orbit (efêmera) também nasce lá, e quem varre o SID
        // é o daemon, que é o pai do líder (a varredura usa `waitid`).
        #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(unused_mut))]
        let (mut remote, replay, on_host) = match born {
            Some(born) => (Some(born.pair), born.replay, born.host),
            None => (None, None, None),
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if remote.is_none()
            && jail.is_none()
            && login.is_none()
            && matches!(transport, Transport::Raw)
        {
            let daemon = self.daemon.lock().clone();
            if let Some(daemon) = daemon {
                use crate::daemon::client::Failure;
                use crate::daemon::protocol::Sweep;
                let sweep = match (ephemeral, sweep_on_exit) {
                    (false, _) => Sweep::Never,
                    (true, false) => Sweep::OnKill,
                    (true, true) => Sweep::OnKillAndExit,
                };
                match daemon.spawn(session_id, &cmd, size, sweep, label) {
                    Ok(pair) => remote = Some(pair),
                    // Nada nasceu no daemon: o app sobe no lugar.
                    Err(Failure::Refused(e)) => {
                        eprintln!(
                            "tyba: sessão {session_id} — daemon recusou o spawn ({e}); \
                             o PTY nasce no app"
                        );
                        crate::diag!(
                            "pty",
                            "spawn {session_id}: daemon recusou ({e}); o PTY nasce no app"
                        );
                    }
                    // O daemon pode ter (tido) o processo: subir de novo aqui
                    // rodaria o comando duas vezes. A sessão falha à vista.
                    Err(Failure::Uncertain(e)) => {
                        return Err(PtyError::Spawn(format!("daemon: {e}")));
                    }
                }
            }
        }
        let is_in_daemon = remote.is_some();
        // Sessão de host (R2 bloco 5): a queda da conexão de dados sem `Exit`
        // acaba a saída, mas não o processo de lá.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let host_dropped = on_host
            .as_ref()
            .and(remote.as_ref())
            .and_then(|(master, _)| {
                let master: &dyn MasterPty = &**master;
                master.downcast_ref::<crate::daemon::client::DaemonMaster>()
            })
            .map(|master| master.dropped_flag());
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let host_dropped: Option<Arc<std::sync::atomic::AtomicBool>> = None;
        // O `attach` do spawn no daemon veio com `lost`: ver
        // [`TAP_LOST_AT_SPAWN_LINE`].
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let lost_at_spawn = remote.as_ref().is_some_and(|(master, _)| {
            let master: &dyn MasterPty = &**master;
            master
                .downcast_ref::<crate::daemon::client::DaemonMaster>()
                .is_some_and(|master| master.lost_before_attach())
        });
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let lost_at_spawn = false;
        let (master, child) = match (remote, jail) {
            (Some(pair), _) => pair,
            (None, Some(spawner)) => spawner.spawn_jailed(&cmd, size).map_err(PtyError::Spawn)?,
            (None, None) => {
                // Windows: o ConPTY do portable-pty usa PSEUDOCONSOLE_INHERIT_CURSOR,
                // que faz o conhost mandar `ESC[6n` e TRAVAR esperando a resposta da
                // posição do cursor neste build (26200) — o shell nunca renderiza.
                // Usamos nosso próprio spawn (`conpty_jailed`, flags=0) sem token.
                #[cfg(windows)]
                {
                    let command_line =
                        conpty_jailed::encode_command_line(&cmd).map_err(PtyError::Spawn)?;
                    let env_block = conpty_jailed::encode_env_block(&cmd, &[]);
                    let cwd = conpty_jailed::encode_cwd(&cmd);
                    conpty_jailed::spawn(conpty_jailed::JailSpawnParams {
                        token: std::ptr::null_mut(),
                        command_line,
                        env_block,
                        cwd,
                        size,
                        mitigation: None,
                    })
                    .map_err(PtyError::Spawn)?
                }
                #[cfg(not(windows))]
                {
                    let pair = portable_pty::native_pty_system()
                        .openpty(size)
                        .map_err(|e| PtyError::Open(e.to_string()))?;
                    let child = pair
                        .slave
                        .spawn_command(cmd)
                        .map_err(|e| PtyError::Spawn(e.to_string()))?;
                    drop(pair.slave);
                    (pair.master, child)
                }
            }
        };

        let leader_pid = child.process_id();
        let leader_start = leader_pid.and_then(crate::repo::process_start_time);
        // D4: o PTY religado tem um job na frente do terminal (o grupo da
        // frente não é o do shell)? Perguntado uma vez, antes do anel: se ele
        // chegar sem marcador do shell, é o que diz que há comando em curso
        // (ver `capture::CaptureMachine::resume_unmarked_command`).
        #[cfg(unix)]
        let job_in_front = replay.is_some()
            && matches!(
                (master.process_group_leader(), leader_pid),
                (Some(front), Some(leader)) if u32::try_from(front).ok() != Some(leader)
            );
        #[cfg(not(unix))]
        let job_in_front = false;
        // No daemon quem varre é ele: o app não é o pai do líder.
        let sweep_session = leader_pid
            .filter(|_| ephemeral && !is_in_daemon)
            .and_then(session_kill::session_of_leader);
        let exit_sweep = sweep_session.filter(|_| sweep_on_exit);

        let mut reader = master
            .try_clone_reader()
            .map_err(|e| PtyError::Open(e.to_string()))?;
        let writer: SharedWriter = Arc::new(Mutex::new(
            master
                .take_writer()
                .map_err(|e| PtyError::Open(e.to_string()))?,
        ));
        let on_host = match on_host {
            Some(ops) => Some(Arc::new(OnHost::start(
                session_id,
                ops,
                Arc::clone(&writer),
                child.clone_killer(),
            )?)),
            None => None,
        };

        // Nasce antes do handle porque o handle guarda a outra ponta: quem
        // chama `write` precisa saber em que fase o fluxo está.
        let mut decoder = match &transport {
            Transport::Raw => None,
            Transport::TmuxControl { control_marker, .. } => Some(
                tmux_control::ControlDecoder::with_marker(control_marker.as_deref()),
            ),
        };
        let control = decoder.as_ref().map(|d| d.link());
        if let Some(link) = control.as_ref() {
            link.set_size(cols, rows);
        }
        let control_writer = Arc::clone(&writer);
        let query_writer = Arc::clone(&writer);
        // A resposta à detecção do OSC 7501 vai em bytes crus na entrada do
        // PTY. Em modo de controle do tmux a entrada é o protocolo do tmux, e
        // o programa do pane nem fala com este terminal: não responde.
        let answers_program_query = control.is_none();
        let tmux_target = transport.tmux_target().unwrap_or_default().to_string();
        let control_link = control.clone();
        // Um `tmux -C` local nasce falando o protocolo (sem marco): ali não há
        // transição para anunciar, e o estado inicial já é o definitivo.
        let starts_in_control = control.as_ref().is_some_and(|link| link.in_control());

        let mut state = ScreenState::new(rows, cols);
        if let Some(inherited) = inherited {
            state.attachers = inherited.attachers;
        }
        // D4: o que o banco guardou do shell religado. O hook do spawn vale
        // desde já — a thread emissora o lê no fim do anel.
        let shell_memory = replay.map(|cut| cut.shell).unwrap_or_default();
        if let Some(expected) = shell_memory.hook_expected {
            state.hook_expected = expected;
        }
        let prompt_mode_recorder = self
            .prompt_mode_recorder
            .lock()
            .clone()
            .filter(|_| !ephemeral);
        let screen: SharedScreen = Arc::new(Mutex::new(state));
        let reader_screen = Arc::clone(&screen);

        // Criado antes da inserção porque o handle guarda uma ponta dele. O
        // `Arc` existe só para o handle poder guardar uma ponta FRACA: a única
        // ponta forte vai para a thread leitora e morre com ela.
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(CHANNEL_CAPACITY);
        let tx = std::sync::Arc::new(tx);
        let nudge = std::sync::Arc::downgrade(&tx);
        let reaped = Arc::new(Mutex::new(false));
        let exit_reaped = Arc::clone(&reaped);
        let (emitter_alive, emitter_done) = std::sync::mpsc::channel::<()>();
        let detach = DetachLink {
            detached: Arc::default(),
            done: Some(emitter_done),
            stop: Arc::default(),
            progress: Arc::new(Mutex::new(Progress { bytes: 0, tap })),
        };
        let detached = Arc::clone(&detach.detached);
        let stop = Arc::clone(&detach.stop);
        let progress = Arc::clone(&detach.progress);
        if let Some(sid) = exit_sweep {
            watch_leader_exit(session_id, sid, leader_start, Arc::clone(&reaped));
        }

        self.ptys.lock().insert(
            session_id,
            PtyHandle {
                master,
                writer,
                child,
                leader_pid,
                leader_start,
                screen,
                size: (cols, rows),
                nudge,
                transport,
                control,
                sweep_session,
                in_daemon: is_in_daemon,
                on_host,
                detach,
                reaped,
                first_prompt: Arc::clone(&first_prompt),
            },
        );

        let output_event = format!("pty://output/{session_id}");
        let exit_event = format!("pty://exit/{session_id}");
        let command_event = format!("session://command/{session_id}");
        let cwd_event = format!("session://cwd/{session_id}");
        let bracketed_event = format!("session://bracketed/{session_id}");
        let prompt_mode_event = format!("session://prompt-mode/{session_id}");
        let transport_event = format!("session://transport/{session_id}");
        // O estado inicial sai aqui, e não na primeira leitura: sem ele, uma
        // sessão crua — que nunca transiciona — jamais anunciaria nada, e o
        // front ficaria sem resposta para sempre.
        let _ = app.emit(
            &transport_event,
            SessionTransportPayload {
                transport: TransportKind::of(starts_in_control),
            },
        );
        let reader_app = app.clone();
        let reader_transport_event = transport_event.clone();
        std::thread::Builder::new()
            .name(format!("pty-reader-{session_id}"))
            .spawn(move || {
                let mut buf = [0u8; READ_BUF_SIZE];
                let mut hold_back = holdback::HoldBack::new();
                let mut auth_watch = auth_watch;
                let mut login = login;
                let mut on_login = login
                    .as_mut()
                    .map(|l| std::mem::replace(&mut l.on_login, Box::new(|| {})));
                let mut handshaked = false;
                let mut announced_oddity = false;
                // O anel de um PTY religado (D4) é passado: o scanner de auth
                // não o vê, ou avisaria de novo o que já passou.
                let mut replay_left = replay.map_or(0, |cut| cut.ring);
                let mut decoded = Vec::new();
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            // O transporte é o primeiro a ver o byte: no modo
                            // de controle, o que os três ouvintes abaixo
                            // esperam é o fluxo do PANE, não o protocolo.
                            // Um `Vec` por leitura, e não um evento por
                            // `%output`: o lote de ~16 ms para o webview
                            // continua sendo do emissor (princípio #3).
                            let bytes: &[u8] = match decoder.as_mut() {
                                None => &buf[..n],
                                Some(decoder) => {
                                    decoded.clear();
                                    for event in decoder.feed(&buf[..n]) {
                                        match event {
                                            tmux_control::ControlEvent::Output(chunk) => {
                                                decoded.extend_from_slice(&chunk)
                                            }
                                            // Regra 6: uma linha por sessão no
                                            // log e a sessão segue viva.
                                            tmux_control::ControlEvent::Notification(what)
                                            | tmux_control::ControlEvent::Unparsed(what) => {
                                                if !announced_oddity {
                                                    announced_oddity = true;
                                                    eprintln!(
                                                        "tyba: sessão {session_id} — modo de \
                                                         controle do tmux com linha não \
                                                         reconhecida (a sessão segue): {what}"
                                                    );
                                                }
                                            }
                                            tmux_control::ControlEvent::Exit => {}
                                        }
                                    }
                                    &decoded
                                }
                            };
                            if let Some(link) = control_link.as_ref() {
                                if !handshaked && link.in_control() {
                                    handshaked = true;
                                    let (cols, rows) = link.size();
                                    let mut commands =
                                        format!("{}\n", tmux_control::refresh_client(cols, rows));
                                    // O pedido de redesenho de quem reatou
                                    // esperou aqui: mandá-lo antes do marco
                                    // seria escrever comando de tmux no meio
                                    // do prelúdio do ssh.
                                    if link.take_queued_capture() {
                                        link.arm_capture();
                                        commands.push_str(&tmux_control::capture_pane(
                                            &tmux_target,
                                            tmux_control::CAPTURE_LINES,
                                        ));
                                        commands.push('\n');
                                    }
                                    let mut writer = control_writer.lock();
                                    let _ = writer.write_all(commands.as_bytes());
                                    let _ = writer.flush();
                                    drop(writer);
                                    // Uma vez por sessão, na transição — nunca
                                    // por `%output` (princípio #3). Quem já
                                    // nasceu em modo de controle foi anunciado
                                    // no spawn e não anuncia de novo aqui.
                                    if !starts_in_control {
                                        let _ = reader_app.emit(
                                            &reader_transport_event,
                                            SessionTransportPayload {
                                                transport: TransportKind::TmuxControl,
                                            },
                                        );
                                    }
                                }
                            }
                            // Bytes crus também: o marco não pode depender do
                            // que a retenção de OSC faz com ele.
                            if let Some(l) = login.as_mut() {
                                if l.watch.feed(bytes) {
                                    if let Some(notify) = on_login.take() {
                                        notify();
                                    }
                                }
                            }
                            // Entrega C: bytes CRUS, antes de qualquer coisa
                            // que `hold_back` faça com eles — o scanner
                            // precisa do stream tal como o processo escreveu,
                            // não do que sobra depois da retenção de OSC.
                            let past = replay_left.min(bytes.len());
                            replay_left -= past;
                            if let Some(w) = auth_watch.as_mut() {
                                if past < bytes.len() {
                                    w.feed(&bytes[past..]);
                                }
                            }
                            if bytes.is_empty() {
                                continue;
                            }
                            let ready = hold_back.feed(bytes);
                            if !ready.is_empty() && tx.send(ready).is_err() {
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                let tail = hold_back.flush();
                if !tail.is_empty() {
                    let _ = tx.send(tail);
                }
                // Antes do `tx` cair: é a queda do canal que leva a thread
                // emissora ao `on_exit`, e o desfecho tem de estar pronto antes.
                if let Some(l) = login {
                    (l.on_finish)(l.watch.finish());
                }
                drop(tx);
            })
            .map_err(|e| {
                let _ = self.kill(session_id);
                PtyError::Spawn(format!("pty reader thread: {e}"))
            })?;

        std::thread::Builder::new()
            .name(format!("pty-emitter-{session_id}"))
            .spawn(move || {
                // Cai com a thread: é o sinal do `detach_daemon`.
                let _alive = emitter_alive;
                // O que já foi visto é passado na hora em que o comando do ⌘Q
                // começou (o `133;C` dele está ali): o bloco e o cronômetro do
                // cartão não recomeçam no boot. O que veio com o app fechado
                // fica com a hora de agora.
                let seen_clock = replay.and_then(|cut| cut.started_at_ms);
                // O que transbordou do anel antes de o app se ligar (fechado,
                // ou atrasado no spawn) não volta: o tap marca o buraco antes
                // do resto.
                if let Some(line) = tap_lost_line(replay, lost_at_spawn) {
                    if let Some(t) = progress.lock().tap.as_mut() {
                        t.lost(line);
                    }
                }
                let mut replay = ReplayCursor::new(replay);
                // O checkpoint espera o fim do que já foi visto: ver
                // `settle_checkpoint`. Sem anel, não há o que retomar.
                let mut unsettled = seen_clock;
                let mut queued = false;
                let mut last_flush = Instant::now();
                let mut last_bracketed = false;
                let mut last_checkpoint = Instant::now();
                let mut machine = capture::CaptureMachine::new(session_id.to_string());
                let mut pipe = pipe;
                let mut program = ProgramStatusLink::new(query_writer, answers_program_query);
                let sink = ActionSink {
                    app: app.clone(),
                    session_id,
                    pane_cwd: Arc::clone(&reader_screen.lock().pane_cwd),
                    command_event,
                    cwd_event,
                    prompt_mode_event,
                    persist: !ephemeral,
                    // O modo reposto do banco já está lá: só a troca grava.
                    prompt_mode_memo: PromptModeMemo {
                        record: prompt_mode_recorder,
                        last: Mutex::new(shell_memory.prompt_mode),
                    },
                    first_prompt,
                };
                if replay.done() {
                    if let Some(at) = unsettled.take() {
                        sink.settle_checkpoint(&machine, at);
                    }
                }

                loop {
                    // O despertar extra é do assentamento: ver `observe`.
                    let settling = pipe.as_ref().is_some_and(ScreenPipe::wants_settle);
                    let chunk = if !queued && !settling {
                        match rx.recv() {
                            Ok(chunk) => Some(chunk),
                            Err(_) => break,
                        }
                    } else {
                        match rx.recv_timeout(FLUSH_INTERVAL) {
                            Ok(chunk) => Some(chunk),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    };
                    match chunk {
                        Some(whole) => {
                            // Um pedaço inteiro sob o lock: o ⌘Q lê o
                            // `processed` entre dois pedaços, nunca no meio.
                            let mut progress = progress.lock();
                            if stop.load(std::sync::atomic::Ordering::SeqCst) {
                                break;
                            }
                            // Religado (D4), o começo é o anel: o que já foi
                            // visto refaz tela e captura sem gravar; nada do
                            // anel responde ao programa, alimenta o palpite
                            // de tela ou guarda checkpoint — é passado.
                            let pieces = replay.pieces(&whole);
                            // O último pedaço do anel: dali sai a foto da tela
                            // para quem já está anexado (ver `ingest_piece`).
                            let ring_end = if replay.done() {
                                pieces.iter().rposition(|(mode, _)| *mode != Mode::Live)
                            } else {
                                None
                            };
                            for (i, (mode, chunk)) in pieces.into_iter().enumerate() {
                                let live = mode == Mode::Live;
                                // O tap (o `log.txt` do nó, D5) não grava de
                                // novo o que o app de antes já tinha entregado
                                // a ele: o visto vai ao `prime` (o anel começa
                                // numa linha, e a linha aberta no ⌘Q se
                                // refaz), e só o resto é saída nova.
                                if let Some(t) = progress.tap.as_mut().filter(|_| !chunk.is_empty())
                                {
                                    if mode == Mode::Seen {
                                        t.prime(chunk);
                                    } else {
                                        t.feed(chunk);
                                    }
                                }
                                // O que já foi visto acabou antes deste pedaço.
                                if mode != Mode::Seen {
                                    if let Some(at) = unsettled.take() {
                                        sink.settle_checkpoint(&machine, at);
                                    }
                                }
                                // ANTES de o chunk seguir para o webview: a
                                // resposta à detecção do OSC 7501 tem de chegar ao
                                // programa antes da resposta do xterm.js ao `CSI c`
                                // que vem logo atrás — é o que a especificação usa
                                // para separar "suporta" de "não suporta".
                                // No anel o registro do programa se refaz, mas a
                                // consulta antiga não ganha resposta: ela
                                // entraria como digitação no shell de agora.
                                program.answers_query = answers_program_query && live;
                                if program.feed(chunk) {
                                    if let Some(pipe) = pipe.as_mut() {
                                        pipe.program(program.current());
                                    }
                                }
                                let due = last_flush.elapsed() >= FLUSH_INTERVAL;
                                // Um lock só do parse até a fila: ver `ingest_chunk`.
                                let (actions, bracketed, cols, rows, snapshot) = {
                                    let mut screen = reader_screen.lock();
                                    let actions = ingest_piece(
                                        &mut screen,
                                        &mut machine,
                                        chunk,
                                        match (mode, seen_clock) {
                                            (Mode::Seen, Some(at)) => at,
                                            _ => now_ms(),
                                        },
                                        mode,
                                        ring_end == Some(i),
                                    );
                                    if due {
                                        emit_pending(&mut screen, &app, &output_event);
                                    }
                                    queued = !screen.pending.is_empty();
                                    let (rows, cols) = screen.parser.screen().size();
                                    let snapshot = pipe
                                        .as_mut()
                                        .filter(|_| live)
                                        .and_then(|p| p.cut(&screen, due));
                                    (
                                        actions,
                                        screen.parser.screen().bracketed_paste(),
                                        cols,
                                        rows,
                                        snapshot,
                                    )
                                };
                                // FORA do lock e FORA da main thread, de propósito.
                                //
                                // Sob o lock sai só o RECORTE — título e até oito
                                // linhas —, porque avaliar manifesto ali seria
                                // segurar a tela inteira (o `attach`, o `resize`, o
                                // `write`) por regra de terceiro. E aqui, na thread
                                // emissora desta sessão, e não num comando do
                                // Tauri: comando síncrono roda na main thread do
                                // macOS, onde qualquer microssegundo é frame de UI.
                                //
                                // A alternativa considerada — uma thread só para
                                // observar, comum a todas as sessões — foi
                                // descartada por raio de alcance: aqui, um
                                // manifesto patológico atrasa a sessão que o
                                // carrega; lá, atrasaria a detecção de todas.
                                if let (Some(pipe), Some(snapshot)) = (pipe.as_mut(), snapshot) {
                                    pipe.feed(&snapshot);
                                }
                                if due {
                                    last_flush = Instant::now();
                                }
                                if bracketed != last_bracketed {
                                    last_bracketed = bracketed;
                                    let _ = app.emit(
                                        &bracketed_event,
                                        SessionBracketedPayload {
                                            bracketed_paste: bracketed,
                                        },
                                    );
                                }
                                if let Some(typed) = typed_ssh.as_mut().filter(|_| live) {
                                    observe_typed_ssh(typed, &actions, chunk, now_ms());
                                }
                                if sink.run_as(actions, cols, rows, mode) {
                                    last_checkpoint = Instant::now();
                                }
                                // O anel acabou no que já tinha sido visto.
                                if ring_end == Some(i) {
                                    if let Some(at) = unsettled.take() {
                                        sink.settle_checkpoint(&machine, at);
                                    }
                                    // E acabou sem dizer o que roda: o job
                                    // da frente é o comando em curso. Menos
                                    // no shell que nasceu sem o hook: nenhum
                                    // marcador fecharia o comando anunciado.
                                    let resumed = (job_in_front
                                        && shell_memory.hook_expected != Some(false))
                                    .then(|| machine.resume_unmarked_command())
                                    .flatten();
                                    // Nem disse o modo prompt: vale o último
                                    // que o shell reportou antes do anel.
                                    let restored = shell_memory
                                        .prompt_mode
                                        .and_then(|on| machine.restore_prompt_mode(on));
                                    let actions: Vec<_> =
                                        resumed.into_iter().chain(restored).collect();
                                    if !actions.is_empty() {
                                        apply_screen(&mut reader_screen.lock(), &[], &actions);
                                        sink.run_as(actions, cols, rows, mode);
                                    }
                                }
                                if live
                                    && last_checkpoint.elapsed() >= crate::blocks::CHECKPOINT_EVERY
                                    && sink.checkpoint(&machine, cols, rows)
                                {
                                    last_checkpoint = Instant::now();
                                }
                            }
                            progress.bytes += whole.len() as u64;
                        }
                        None => {
                            let snapshot = {
                                let mut screen = reader_screen.lock();
                                emit_pending(&mut screen, &app, &output_event);
                                queued = false;
                                pipe.as_mut().and_then(|p| p.cut_pending(&screen))
                            };
                            if let (Some(pipe), Some(snapshot)) = (pipe.as_mut(), snapshot) {
                                pipe.feed(&snapshot);
                            }
                            last_flush = Instant::now();
                        }
                    }
                }
                let detached = detached.load(std::sync::atomic::Ordering::SeqCst);
                let dropped = host_dropped
                    .as_ref()
                    .is_some_and(|d| d.load(std::sync::atomic::Ordering::SeqCst));
                crate::diag!(
                    "pty",
                    "{session_id}: fim da saída (desanexado={detached} queda={dropped})"
                );
                // O tap fecha (grava o resto) antes do `on_exit`. No ⌘Q com o
                // daemon a linha aberta fica para o boot que religa. Se o ⌘Q
                // já o fechou no prazo ([`PtyPool::detach_daemon`]), nada aqui.
                if let Some(mut t) = progress.lock().tap.take() {
                    t.end(if detached || dropped {
                        TapEnd::Detach
                    } else {
                        TapEnd::Exit
                    });
                }
                // ⌘Q com o daemon (D4): o processo segue vivo lá. Nada de
                // fechar o bloco em voo (o checkpoint fica para o próximo
                // boot) nem de dar a sessão por encerrada.
                if detached {
                    return;
                }
                // Queda da sessão de host (R2 bloco 5): como no ⌘Q, nada de
                // fechar o bloco em voo nem de avisar a saída à tela — o
                // processo segue lá e a volta religa no mesmo id. O `on_exit`
                // roda para quem cuida da sessão ver a queda
                // ([`PtyPool::release_dropped`]).
                if dropped {
                    let mut screen = reader_screen.lock();
                    emit_pending(&mut screen, &app, &output_event);
                    drop(screen);
                    on_exit();
                    return;
                }
                // O PTY morreu. Se havia comando em voo, o `133;D` nunca vai
                // chegar e este é o último ponto que ainda sabe disso: sem
                // fechar aqui, o bloco fica pulsando para sempre e o front
                // nunca ouve `running: false` — a linha do TYBA fica
                // desabilitada pelo resto da vida da aba.
                let actions = machine.on_eof(now_ms());
                let (cols, rows) = {
                    let mut screen = reader_screen.lock();
                    apply_screen(&mut screen, &[], &actions);
                    emit_pending(&mut screen, &app, &output_event);
                    let (rows, cols) = screen.parser.screen().size();
                    (cols, rows)
                };
                sink.run(actions, cols, rows);
                if let Some(pipe) = pipe.as_mut() {
                    pipe.finish();
                }
                // O que o shell contou morre com a sessão. Sem isto o mapa
                // cresce por toda sessão aberta na vida do app, e o alias de um
                // worktree fechado continuaria sendo sugerido em outro.
                crate::completion::binary::forget_reported(&session_id.to_string());
                // Nó Terminal cujo shell saiu sozinho (`exit`): os jobs de
                // fundo, cada um no próprio grupo, ficariam órfãos com a porta
                // presa — o kill do nó nunca vem (princípio #9).
                if let Some(sid) = exit_sweep {
                    sweep_after_exit(sid, leader_start, &exit_reaped);
                }
                let _ = app.emit(&exit_event, PtyExitPayload { code: None });
                on_exit();
            })
            .map_err(|e| {
                let _ = self.kill(session_id);
                PtyError::Spawn(format!("pty emitter thread: {e}"))
            })?;

        Ok(())
    }

    /// Quem chama continua escrevendo bytes; o transporte decide se eles vão
    /// como bytes ou como `send-keys`.
    pub fn write(&self, id: PtyId, data: &[u8]) -> Result<(), PtyError> {
        // Toda escrita no pane anula o "Negar" do aviso do prompt nativo
        // dele (o dono pode ter respondido no terminal).
        crate::notifications::deny::owner_input(id);
        let ptys = self.ptys.lock();
        let handle = ptys.get(&id).ok_or(PtyError::NotFound(id))?;
        if let Some(host) = &handle.on_host {
            // Cada escrita é um pedido ao daemon do host: vai à fila da aba.
            host.send(HostOp::Write(data.to_vec()));
            return Ok(());
        }
        let Some(target) = handle.tmux_target() else {
            return handle.write_raw(data);
        };
        if data.is_empty() {
            return Ok(());
        }
        let mut commands = String::new();
        for chunk in data.chunks(SEND_KEYS_CHUNK) {
            commands.push_str(&tmux_control::send_keys(target, chunk));
            commands.push('\n');
        }
        handle.write_raw(commands.as_bytes())
    }

    pub fn resize(&self, id: PtyId, cols: u16, rows: u16) -> Result<(), PtyError> {
        let mut ptys = self.ptys.lock();
        // Aba de host caída (R2 5c): o tamanho fica para a volta levar.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if !ptys.contains_key(&id) {
            if let Some(dropped) = self.dropped_screens.lock().get_mut(&id) {
                dropped.size = (cols, rows);
                dropped.sized = true;
                return Ok(());
            }
        }
        let handle = ptys.get_mut(&id).ok_or(PtyError::NotFound(id))?;
        if let Some(host) = handle.on_host.clone() {
            // A tela segue o xterm na hora; o pedido ao daemon de lá vai à
            // fila. Só o tamanho que lá não aceitou é pedido de novo.
            if handle.size != (cols, rows) {
                handle.size = (cols, rows);
                handle
                    .screen
                    .lock()
                    .parser
                    .screen_mut()
                    .set_size(rows, cols);
            }
            host.resize(cols, rows);
            return Ok(());
        }
        if handle.size == (cols, rows) {
            return Ok(());
        }
        // No modo de controle o tamanho do cliente NÃO vem do tty (`man tmux`,
        // `refresh-client -C`): mexer no master faria o `ssh` levar um
        // SIGWINCH que briga com o tamanho declarado pelo comando.
        match handle.control.clone() {
            None => handle
                .master
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|e| PtyError::Open(e.to_string()))?,
            Some(link) => {
                link.set_size(cols, rows);
                // Antes do marco não há tmux para ouvir: o tamanho viaja no
                // `refresh-client` que a troca de protocolo dispara.
                if link.in_control() {
                    handle.write_raw(
                        format!("{}\n", tmux_control::refresh_client(cols, rows)).as_bytes(),
                    )?;
                }
            }
        }
        handle.size = (cols, rows);
        handle
            .screen
            .lock()
            .parser
            .screen_mut()
            .set_size(rows, cols);
        Ok(())
    }

    /// Redesenha a tela de uma sessão reatada a partir do que o tmux guardou
    /// (regra 5) — um cliente de controle que ataca não recebe nada por conta
    /// própria (medido em 2026-09-17).
    ///
    /// O texto capturado volta como corpo de bloco `%begin`/`%end`, e é por
    /// isso que a captura é *armada* antes de o comando sair: só com a captura
    /// armada o decodificador deixa um corpo de bloco virar tela. Chamar isto
    /// num transporte cru é um no-op.
    pub fn redraw_from_capture(&self, id: PtyId) -> Result<(), PtyError> {
        let ptys = self.ptys.lock();
        let handle = ptys.get(&id).ok_or(PtyError::NotFound(id))?;
        let (Some(target), Some(link)) = (handle.transport.tmux_target(), handle.control.as_ref())
        else {
            return Ok(());
        };
        if !link.in_control() {
            link.queue_capture();
            return Ok(());
        }
        link.arm_capture();
        handle.write_raw(
            format!(
                "{}\n",
                tmux_control::capture_pane(target, tmux_control::CAPTURE_LINES)
            )
            .as_bytes(),
        )
    }

    fn screen_of(&self, id: PtyId) -> Option<SharedScreen> {
        Some(Arc::clone(&self.ptys.lock().get(&id)?.screen))
    }

    pub fn attach<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        window: &str,
        id: PtyId,
    ) -> Result<PtyGrid, PtyError> {
        // Aba de host desligada (a queda, o boot): a janela entra nas que a
        // volta herda. Sem isso o pane montado antes da volta ficava mudo.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(grid) = self.attach_awaiting(window, id) {
            return Ok(grid);
        }
        let screen = self.screen_of(id).ok_or(PtyError::NotFound(id))?;
        let event = format!("pty://output/{id}");
        let mut state = screen.lock();

        emit_pending(&mut state, app, &event);

        let snapshot = screen_photo(state.parser.screen());
        if !snapshot.is_empty() {
            let data = base64::engine::general_purpose::STANDARD.encode(&snapshot);
            let _ = app.emit_to(window, &event, PtyOutputPayload { data });
        }
        state.attach(window);
        let (rows, cols) = state.parser.screen().size();
        Ok(PtyGrid { cols, rows })
    }

    pub fn detach(&self, window: &str, id: PtyId) {
        let Some(screen) = self.screen_of(id) else {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if let Some(waiting) = self.dropped_screens.lock().get_mut(&id) {
                if let Some(count) = waiting.attachers.get_mut(window) {
                    *count -= 1;
                    if *count == 0 {
                        waiting.attachers.remove(window);
                    }
                }
            }
            return;
        };
        screen.lock().detach(window);
    }

    /// A janela anexa à aba de host que espera a volta. `None`: a aba está no
    /// pool (ou nem é de host).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn attach_awaiting(&self, window: &str, id: PtyId) -> Option<PtyGrid> {
        let ptys = self.ptys.lock();
        if ptys.contains_key(&id) {
            return None;
        }
        let mut waiting = self.dropped_screens.lock();
        let entry = waiting.get_mut(&id)?;
        *entry.attachers.entry(window.to_string()).or_insert(0) += 1;
        let (cols, rows) = entry.size;
        Some(PtyGrid { cols, rows })
    }

    pub fn drop_window_attachers(&self, window: &str) {
        for handle in self.ptys.lock().values() {
            handle.screen.lock().drop_window(window);
        }
    }

    /// O portão do editor de linha desta sessão — ver [`LineEditorGate`].
    ///
    /// Devolve o `Arc` em vez de esperar aqui dentro: esperar seguraria o lock
    /// do pool inteiro, e o portão de UMA sessão fecharia todas as outras.
    pub fn line_editor_gate(&self, id: PtyId) -> Option<Arc<LineEditorGate>> {
        let ptys = self.ptys.lock();
        let handle = ptys.get(&id)?;
        let gate = Arc::clone(&handle.screen.lock().line_editor);
        Some(gate)
    }

    /// Esta sessão subiu com o hook injetado?
    ///
    /// `false` aqui significa que `prompt_mode` nunca vai virar `true` — não
    /// que ele ainda não virou. Ver [`ScreenState::hook_expected`].
    pub fn hook_expected(&self, id: PtyId) -> Option<bool> {
        let ptys = self.ptys.lock();
        let expected = ptys.get(&id)?.screen.lock().hook_expected;
        Some(expected)
    }

    /// Marcado pelo `SessionManager` logo depois do spawn: só ele sabe qual
    /// shell subiu e se o arquivo de integração existia.
    pub fn set_hook_expected(&self, id: PtyId, expected: bool) {
        let ptys = self.ptys.lock();
        if let Some(handle) = ptys.get(&id) {
            handle.screen.lock().hook_expected = expected;
        }
    }

    /// Marcado pelo `SessionManager` logo depois do spawn de um shell local.
    pub fn set_shell_boot(&self, id: PtyId, boot: ShellBoot) {
        let ptys = self.ptys.lock();
        if let Some(handle) = ptys.get(&id) {
            handle.screen.lock().boot = Some(boot);
        }
    }

    /// O shell que está subindo nesta sessão, para a linha dizer a etapa.
    ///
    /// `None` também é resposta: aqui nenhum shell está subindo. É o caso do
    /// PTY religado do daemon (D4), que nasceu antes desta execução do app e
    /// por isso nunca recebe [`Self::set_shell_boot`] — o front não o mostra
    /// como "abrindo", mesmo que o anel volte sem os marcadores do shell.
    pub fn shell_boot(&self, id: PtyId) -> Option<ShellBoot> {
        let ptys = self.ptys.lock();
        let boot = ptys.get(&id)?.screen.lock().boot.clone();
        boot
    }

    /// O par de escrita de [`Self::prompt_mode`], para quem REATA uma sessão
    /// integrada: o `capture-pane` devolve só o texto do pane, e o `633;P` que
    /// o shell remoto emitiu ficou no tmux — a tela nova nasceria em modo
    /// clássico até o próximo prompt de verdade.
    pub fn set_prompt_mode(&self, id: PtyId, on: bool) {
        let ptys = self.ptys.lock();
        if let Some(handle) = ptys.get(&id) {
            handle.screen.lock().restore_prompt_mode(on);
        }
    }

    /// O modo prompt reportado pelo shell, para quem chegou depois do evento.
    pub fn prompt_mode(&self, id: PtyId) -> Option<bool> {
        let ptys = self.ptys.lock();
        let handle = ptys.get(&id)?;
        let mode = handle.screen.lock().prompt_mode;
        Some(mode)
    }

    /// `ECHO` do termios do PTY — o tty está entregando LINHAS, não teclas.
    ///
    /// Ligado, o driver só devolve a linha ao dar Enter, trata apenas
    /// backspace/kill e ecoa o resto: seta vira byte literal no meio da linha,
    /// que nenhum leitor de linha interpreta. Ela não serve para o programa e
    /// ainda é ecoada — vira `^[[A` na saída e no bloco gravado no disco.
    ///
    /// Desligado (raw), quem lê tecla a tecla precisa das setas de verdade: é o
    /// menu do `npm create`, o `vim`, o `htop`.
    ///
    /// Não confundir com "ninguém está lendo": o `Ok to proceed? (y)` do npm é
    /// canônico COM eco, e é por isso que o `y` digitado aparece. Segurar todo
    /// o teclado neste estado impediria responder ao prompt — por isso só as
    /// setas param aqui.
    ///
    /// Windows não tem termios e devolve `None`: o ConPTY fica como sempre foi.
    #[cfg(unix)]
    pub fn line_echo(&self, id: PtyId) -> Option<bool> {
        let ptys = self.ptys.lock();
        let handle = ptys.get(&id)?;
        if let Some(host) = &handle.on_host {
            // O daemon do host responde pela fila: aqui vai o último eco.
            return host.line_echo();
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let master: &dyn MasterPty = &*handle.master;
            if let Some(remote) = master.downcast_ref::<crate::daemon::client::DaemonMaster>() {
                return remote.line_echo();
            }
        }
        let fd = handle.master.as_raw_fd()?;
        let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: `fd` é o master deste pty, vivo enquanto o handle existir, e
        // o lock acima garante que ele não é fechado no meio da chamada.
        if unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) } != 0 {
            return None;
        }
        let termios = unsafe { termios.assume_init() };
        Some(termios.c_lflag & libc::ECHO != 0)
    }

    #[cfg(not(unix))]
    pub fn line_echo(&self, _id: PtyId) -> Option<bool> {
        None
    }

    /// O nome da aba mudou (v7, decisão 13 do R2): o daemon que segura a
    /// sessão troca o `label` que a lista de outro TYBA mostra. A aba de host
    /// manda pela fila (nunca rede sob o lock nem na main thread); a do
    /// daemon local, direto, fora do lock `ptys` (um daemon travado não
    /// segura o pool). Sessão fora de daemon: nada a fazer. Quem chama já
    /// redigiu.
    pub fn relabel(&self, id: PtyId, label: Option<String>) -> Result<(), PtyError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let local = {
            let ptys = self.ptys.lock();
            let Some(handle) = ptys.get(&id) else {
                return Err(PtyError::NotFound(id));
            };
            if let Some(host) = &handle.on_host {
                host.send(HostOp::Label(label));
                return Ok(());
            }
            let master: &dyn MasterPty = &*handle.master;
            master
                .downcast_ref::<crate::daemon::client::DaemonMaster>()
                .map(|m| m.labeler())
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some((client, pty)) = local {
            if let Err(e) = client.set_label(pty, label) {
                eprintln!("sessão {id}: nome não gravado no daemon ({e})");
                return Err(PtyError::Spawn(format!("daemon: {e}")));
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let ptys = self.ptys.lock();
            if let Some(host) = ptys.get(&id).and_then(|h| h.on_host.as_ref()) {
                host.send(HostOp::Label(label));
            }
        }
        Ok(())
    }

    /// O shell da sessão está no prompt: a integração (OSC 133) diz que o
    /// prompt primário foi pintado e nada foi submetido desde então, e o grupo
    /// em primeiro plano do terminal é o do próprio líder (nenhum programa
    /// rodando por cima dele). É a condição para o core digitar alguma coisa
    /// no shell em nome do dono.
    ///
    /// As duas réguas cobrem buracos diferentes: o OSC 133 pega o `exec`
    /// (mesmo pid e mesmo grupo, mas o prompt nunca volta) e o `read` do rc
    /// (prompt ainda não pintado); o grupo pega um job que tomou o terminal sem
    /// o shell ter marcado nada. Sem integração, `false`: falha fechado.
    ///
    /// `None` quando não dá para saber (Windows, líder morto ou reusado) —
    /// quem pergunta trata como "não".
    #[cfg(unix)]
    pub fn shell_at_prompt(&self, id: PtyId) -> Option<bool> {
        let leader = self.leader_pid(id)?;
        let foreground = self.ptys.lock().get(&id)?.master.process_group_leader()?;
        let (ready, continuing) = {
            let screen = self.screen_of(id)?;
            let state = screen.lock();
            (state.prompt_ready, state.command.continuation)
        };
        Some(ready && u32::try_from(foreground).ok() == Some(leader) && !continuing)
    }

    #[cfg(not(unix))]
    pub fn shell_at_prompt(&self, _id: PtyId) -> Option<bool> {
        None
    }

    /// O grupo de processos na frente do terminal do pane (quem recebe o que
    /// se digita). `None` quando não dá para saber.
    #[cfg(unix)]
    pub fn foreground_group(&self, id: PtyId) -> Option<u32> {
        let group = self.ptys.lock().get(&id)?.master.process_group_leader()?;
        u32::try_from(group).ok()
    }

    /// O shell está esperando o resto de um comando (`PS2`)? Ver
    /// [`ScreenState::command`].
    pub fn continuation(&self, id: PtyId) -> Option<bool> {
        let screen = self.screen_of(id)?;
        let continuing = screen.lock().command.continuation;
        Some(continuing)
    }

    /// A pasta que o pane `id` mostra agora; `None` sem leitura ainda.
    pub fn shown_cwd(&self, id: PtyId) -> Option<SessionCwdPayload> {
        let pane = Arc::clone(&self.screen_of(id)?.lock().pane_cwd);
        let shown = pane.lock().shown().cloned();
        shown
    }

    /// O shell reserva `id` vira sessão ([`crate::session::warm`]): o relógio
    /// do primeiro prompt conta daqui, e a pasta que o rc reportou (a home, à
    /// espera) não é a do pane — vale a do próximo `OSC 7`.
    #[cfg(unix)]
    pub(crate) fn adopt(&self, id: PtyId) {
        let (screen, first_prompt) = {
            let ptys = self.ptys.lock();
            let Some(handle) = ptys.get(&id) else {
                return;
            };
            (Arc::clone(&handle.screen), Arc::clone(&handle.first_prompt))
        };
        *first_prompt.lock() = Some((Instant::now(), "entrega"));
        let pane = Arc::clone(&screen.lock().pane_cwd);
        *pane.lock() = Default::default();
    }

    /// A pasta real do agente recém-detectado (fallback: o shell). Passa pela
    /// régua do `OSC 7` e pelo filtro por canônico; emite os mesmos eventos
    /// do `OSC 7`, sob a trava do filtro, só quando o que o pane mostra muda.
    pub fn offer_process_cwd<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        id: PtyId,
        dir: &std::path::Path,
    ) {
        let Some(payload) = pane_cwd::process_payload(dir) else {
            return;
        };
        let Some(screen) = self.screen_of(id) else {
            return;
        };
        let pane = Arc::clone(&screen.lock().pane_cwd);
        let mut pane = pane.lock();
        if let Some(payload) = pane.offer_process(payload) {
            let _ = app.emit(&format!("session://cwd/{id}"), payload);
            let _ = app.emit(EVENT_CWD_CHANGED, id);
        }
    }

    /// O estado do comando da sessão — o mesmo do `session://command`. Ver
    /// [`ScreenState::command`].
    pub fn command_state(&self, id: PtyId) -> Option<SessionCommandPayload> {
        let screen = self.screen_of(id)?;
        let command = screen.lock().command.clone();
        Some(command)
    }

    /// As últimas `max` linhas da tela renderizada, no tamanho real do PTY.
    ///
    /// Para prévia (nó do Orbit fora do zoom 100%): reinterpretar o fluxo
    /// num segundo emulador de outra largura embaralha TUI que move o cursor
    /// (o Claude redesenha linhas), e o `vt100` daqui já tem a tela certa.
    pub fn screen_lines(&self, id: PtyId, max: usize) -> Option<Vec<String>> {
        let screen = self.screen_of(id)?;
        let state = screen.lock();
        let s = state.parser.screen();
        let (_, cols) = s.size();
        let mut rows: Vec<String> = s.rows(0, cols).map(|r| r.trim_end().to_string()).collect();
        while rows.last().is_some_and(|r| r.is_empty()) {
            rows.pop();
        }
        let start = rows.len().saturating_sub(max);
        Some(rows.split_off(start))
    }

    /// O código do último comando que fechou no pane (`133;D`). `None`: pane
    /// sem terminal, nenhum comando fechou ainda, ou o shell não disse.
    pub fn last_exit_code(&self, id: PtyId) -> Option<i32> {
        self.screen_of(id)?.lock().last_exit_code
    }

    /// Scrollback + tela do core, em linhas físicas com a flag de soft-wrap
    /// ([`ScreenRow`]). Texto CRU: quem entrega para fora junta as linhas
    /// quebradas e redige a linha lógica inteira antes (`tyba capture`, ver
    /// [`crate::cli`]).
    pub fn scrollback_rows(&self, id: PtyId) -> Option<Vec<ScreenRow>> {
        let screen = self.screen_of(id)?;
        let mut state = screen.lock();
        Some(scrollback_rows(&mut state.parser))
    }

    pub fn bracketed_paste(&self, id: PtyId) -> Option<bool> {
        let screen = self.screen_of(id)?;
        let enabled = screen.lock().parser.screen().bracketed_paste();
        Some(enabled)
    }

    /// Derruba o processo e deixa o handle no mapa: o próximo spawn no mesmo id
    /// herda as janelas (ver [`Self::inherited_screen`]).
    pub fn terminate(&self, id: PtyId) -> Result<(), PtyError> {
        let mut ptys = self.ptys.lock();
        let handle = ptys.get_mut(&id).ok_or(PtyError::NotFound(id))?;
        if let Some(host) = &handle.on_host {
            // O kill é um pedido ao daemon do host: vai à fila da aba.
            let mut reaped = handle.reaped.lock();
            if !*reaped {
                host.kill();
                *reaped = true;
            }
            return Ok(());
        }
        let reaped = Arc::clone(&handle.reaped);
        let mut reaped = reaped.lock();
        if *reaped {
            return Ok(());
        }
        if let Some(pid) = handle.leader_pid.filter(|_| !handle.in_daemon) {
            let _ = kill_process_group(pid);
        }
        let _ = handle.child.kill();
        *reaped = true;
        Ok(())
    }

    pub fn kill(&self, id: PtyId) -> Result<(), PtyError> {
        self.kill_checked(id).or_else(|e| match e {
            PtyError::Io(_) => Ok(()),
            e => Err(e),
        })
    }

    /// [`Self::kill`] que conta quando o sinal não saiu (`PtyError::Io`). O
    /// PTY sai do pool do mesmo jeito.
    pub(crate) fn kill_checked(&self, id: PtyId) -> Result<(), PtyError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.dropped_screens.lock().remove(&id);
        let handle = {
            let mut ptys = self.ptys.lock();
            ptys.remove(&id).ok_or(PtyError::NotFound(id))?
        };
        Ok(try_kill_handle(handle)?)
    }

    /// Só no fim do app (⌘Q), depois do [`Self::detach_daemon`]. A sessão de
    /// host nunca morre aqui (decisão 6 do R2): a que entrou no pool depois
    /// do `detach_daemon` (a volta de uma queda no meio do ⌘Q) só larga a
    /// conexão, e o processo segue lá.
    pub fn kill_all(&self) {
        let handles: Vec<PtyHandle> = self.ptys.lock().drain().map(|(_, h)| h).collect();
        for handle in handles {
            if handle.on_host.is_some() {
                continue;
            }
            kill_handle(handle);
        }
    }

    /// Os ids que o pool segura agora (o "Encerrar todas" os lê quando a
    /// confirmação abre).
    pub fn ids(&self) -> std::collections::HashSet<PtyId> {
        self.ptys.lock().keys().copied().collect()
    }

    /// "Encerrar todas as sessões" (D6): derruba os processos de `only` — o
    /// que a confirmação contou, sem as sessões SSH (o tmux segue no host);
    /// a sessão aberta depois dela fica (D6 fatia 3) —, como o
    /// [`Self::kill_all`] — o grupo inteiro (princípio 9), a sessão POSIX da
    /// efêmera e, no daemon, a varredura com que cada uma nasceu — mas, como o
    /// [`Self::terminate`], deixa os handles: cada aba vê a saída e fica como
    /// terminou. O líder local é colhido como no `terminate` (`child.kill`
    /// espera ele sair): não fica zumbi. O kill pelo daemon é um pedido no
    /// socket e sai fora do lock do pool (quem colhe lá é o daemon).
    pub fn terminate_these(&self, only: &std::collections::HashSet<PtyId>) {
        let mut remote = Vec::new();
        {
            let mut ptys = self.ptys.lock();
            for (id, handle) in ptys.iter_mut() {
                if !only.contains(id) {
                    continue;
                }
                if handle.in_daemon {
                    remote.push((Arc::clone(&handle.reaped), handle.child.clone_killer()));
                    continue;
                }
                let reaped = Arc::clone(&handle.reaped);
                let mut reaped = reaped.lock();
                // Já colhido: o pid pode ser de outro processo (ver `kill_handle`).
                if *reaped {
                    continue;
                }
                if let Some(sid) = handle.sweep_session {
                    sweep_if_ours(sid, handle.leader_start, false);
                }
                if let Some(pid) = handle.leader_pid {
                    let _ = kill_process_group(pid);
                }
                let _ = handle.child.kill();
                *reaped = true;
            }
        }
        for (reaped, mut killer) in remote {
            let mut reaped = reaped.lock();
            if *reaped {
                continue;
            }
            let _ = killer.kill();
            *reaped = true;
        }
    }

    /// Pid do líder da sessão, só se o processo por trás dele ainda é o
    /// original: pid morto ou reusado pelo SO devolve `None`, nunca um pid
    /// que aponta para um processo alheio.
    pub fn leader_pid(&self, id: PtyId) -> Option<u32> {
        let mut ptys = self.ptys.lock();
        let handle = ptys.get_mut(&id)?;
        let pid = handle.leader_pid?;
        let current = crate::repo::process_start_time(pid);
        // O do daemon é colhido lá: adotar agora pegaria o início de quem
        // estiver no pid, talvez outro processo (a pausa iria a um estranho).
        if handle.leader_start.is_none() && current.is_some() && !handle.in_daemon {
            handle.leader_start = current;
        }
        (current == handle.leader_start).then_some(pid)
    }

    /// A sessão de host `id` caiu (a conexão de dados sem `Exit`, R2 bloco
    /// 5)? Se sim, devolve o daemon dela, e o handle sai do pool SEM matar
    /// nada lá: a escrita passa a
    /// dar `NotFound` (a entrada trava) e a fila da aba larga o link dela.
    /// O handle cai fora da trava `ptys` — o link largado pode fazer rede.
    /// A sessão de host `id` caiu pelo "Derrubar" do dono de lá
    /// ([`crate::daemon::client::DaemonMaster::held`]).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn held_on_host(&self, id: PtyId) -> bool {
        let ptys = self.ptys.lock();
        ptys.get(&id).is_some_and(|h| {
            let master: &dyn MasterPty = &*h.master;
            h.on_host.is_some()
                && master
                    .downcast_ref::<crate::daemon::client::DaemonMaster>()
                    .is_some_and(|m| m.held())
        })
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn release_dropped(&self, id: PtyId) -> Option<crate::daemon::client::DaemonId> {
        let (handle, daemon) = {
            let mut ptys = self.ptys.lock();
            let daemon = ptys.get(&id).and_then(|h| {
                let master: &dyn MasterPty = &*h.master;
                master
                    .downcast_ref::<crate::daemon::client::DaemonMaster>()
                    .filter(|m| h.on_host.is_some() && m.dropped())
                    .map(|m| m.daemon_id())
            })?;
            let handle = ptys.remove(&id);
            if let Some(h) = &handle {
                let attachers = h.screen.lock().attachers.clone();
                self.dropped_screens.lock().insert(
                    id,
                    Inherited {
                        size: h.size,
                        sized: true,
                        attachers,
                    },
                );
            }
            (handle, daemon)
        };
        drop(handle);
        Some(daemon)
    }

    /// A saída que o `on_exit` de uma sessão de host avisou (R2 blocos 5 e 6):
    /// a conexão caiu ([`Self::release_dropped`]), o ⌘Q desligou o app, ou o
    /// processo saiu lá. No ⌘Q o handle já saiu do pool pelo
    /// [`Self::detach_daemon`], e a queda que chegou junto não é a saída do
    /// processo: o banco não pode gravar a aba como encerrada.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn host_exit(&self, id: PtyId) -> HostExit {
        let held = self.held_on_host(id);
        if let Some(daemon) = self.release_dropped(id) {
            return if held {
                HostExit::Held(daemon)
            } else {
                HostExit::Dropped(daemon)
            };
        }
        if self.quitting() {
            return HostExit::Quit;
        }
        HostExit::Exited
    }

    /// Boot (R2 bloco 6): a aba de host que voltou desligada espera a volta
    /// como a de uma queda — o pane que anexar antes dela entra nas janelas
    /// que a volta herda ([`Self::attach`]). O tamanho fica desconhecido até
    /// o primeiro resize do pane: sem ele, a volta não muda o de lá.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn await_host(&self, id: PtyId) {
        if self.ptys.lock().contains_key(&id) {
            return;
        }
        self.dropped_screens
            .lock()
            .entry(id)
            .or_insert_with(|| Inherited {
                size: (100, 30),
                sized: false,
                attachers: HashMap::new(),
            });
    }

    /// A sonda da volta religou `id`, mas a aba já não está aqui (R2): a
    /// aba fechada encerra lá (decisão 5); a desanexada (`detached`) só
    /// solta, e a sessão segue viva na lista do daemon.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn settle_late_back(&self, id: PtyId, detached: bool) {
        if detached {
            self.detach_on_host(id);
        } else {
            let _ = self.kill(id);
        }
    }

    /// "Desanexar" a sessão de host `id` (decisão 5 do R2): o handle sai do
    /// pool SEM matar nada lá, como no ⌘Q — corte, a thread emissora acaba
    /// sem `on_exit`, e o `Detach` leva o `processed` e o prazo de escrita.
    /// `false`: `id` não é sessão de host deste pool.
    /// O handle cai fora da trava `ptys` (a fila larga o link).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn detach_on_host(&self, id: PtyId) -> bool {
        // A tela herdada de uma queda (`release_dropped`) não vale para o
        // próximo "Abrir": nasceria com o tamanho e as janelas de antes.
        self.dropped_screens.lock().remove(&id);
        let handle = {
            let mut ptys = self.ptys.lock();
            if ptys.get(&id).is_none_or(|h| h.on_host.is_none()) {
                return false;
            }
            ptys.remove(&id)
        };
        let Some(handle) = handle else {
            return false;
        };
        // Com `processed`, como o ⌘Q: o histórico daqui fica (o Desanexar
        // não apaga a linha), e o que não chegou a ser processado volta no
        // próximo "Abrir" em vez de sumir.
        detach_handles(std::slice::from_ref(&handle), DETACH_ON_HOST_WAIT);
        drop(handle);
        true
    }

    /// A tela que a volta de `id` herdaria (só testes).
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn has_dropped_screen(&self, id: PtyId) -> bool {
        self.dropped_screens.lock().contains_key(&id)
    }

    pub fn is_alive(&self, id: PtyId) -> bool {
        self.ptys.lock().contains_key(&id)
    }

    /// A sessão mora no daemon (D4): sobrevive ao ⌘Q em vez de morrer no
    /// `kill_all`.
    pub fn in_daemon(&self, id: PtyId) -> bool {
        self.ptys.lock().get(&id).is_some_and(|h| h.in_daemon)
    }

    /// A sessão segue viva no daemon depois do ⌘Q. As do Orbit também (o
    /// agente, o shell do Terminal, o processo): o run delas fica aberto e o
    /// boot as religa ao nó (D5).
    pub fn survives_quit(&self, id: PtyId) -> bool {
        self.ptys.lock().get(&id).is_some_and(|h| h.in_daemon)
    }

    /// Boot (D5 fatia 3): mata pelo daemon, com a varredura com que nasceu, o
    /// PTY do Orbit que ficou vivo lá e que o boot não religa (nenhum nó o
    /// reclama, ou o run dele não volta). Sem religar: nada passa pela tela.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn kill_unclaimed(&self, id: PtyId) -> Result<(), String> {
        let daemon = self.daemon.lock().clone().ok_or("sem daemon")?;
        daemon.kill(id)
    }

    /// Pausa (SIGSTOP) ou retoma (SIGCONT) o process group do líder — o
    /// agente inteiro, com os filhos dele. Só o líder original: pid morto ou
    /// reusado não recebe sinal.
    #[cfg(unix)]
    pub fn pause_group(&self, id: PtyId, paused: bool) -> std::io::Result<()> {
        let pid = self
            .leader_pid(id)
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
        let sig = if paused { libc::SIGSTOP } else { libc::SIGCONT };
        signal_process_group(pid, sig)
    }

    /// Para (`stop`) ou retoma a sessão POSIX inteira do pane — o shell e o
    /// job na frente dele (o `claude` digitado), cada um no próprio grupo: o
    /// "Desfazer" do fechamento. Só o líder confirmado: não colhido (o lock
    /// de `reaped`, como no [`kill_handle`]) e com o mesmo início do spawn.
    /// Sem dar para confirmar (sem pid ou início, sessão de host), recusa e
    /// quem fecha fecha como sempre.
    #[cfg(unix)]
    pub fn hold(&self, id: PtyId, stop: bool) -> std::io::Result<()> {
        self.with_confirmed_leader(id, |pid| match session_kill::session_of_leader(pid) {
            Some(sid) => {
                session_kill::signal_session(sid, stop);
                Ok(())
            }
            None => signal_process_group(pid, if stop { libc::SIGSTOP } else { libc::SIGCONT }),
        })
    }

    /// `SIGKILL` direto na sessão POSIX do pane, sem tirar o handle do pool:
    /// o descarte do guardado falhou no meio e ele não pode ficar retomado e
    /// vivo. Sem líder confirmado, nada.
    #[cfg(unix)]
    pub fn kill_session_now(&self, id: PtyId) {
        let _ = self.with_confirmed_leader(id, |pid| {
            match session_kill::session_of_leader(pid) {
                Some(sid) => session_kill::kill_session(sid),
                None => {
                    let _ = kill_process_group(pid);
                }
            }
            Ok(())
        });
    }

    /// Roda `f` com o pid do líder segurando o lock de `reaped`: enquanto
    /// ele está preso e falso, ninguém colhe o líder aqui. O início do
    /// processo tem de bater com o do spawn (no daemon local, quem colhe é
    /// ele: o início é o que garante que o pid não voltou para outro).
    #[cfg(unix)]
    fn with_confirmed_leader(
        &self,
        id: PtyId,
        f: impl FnOnce(u32) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let gone = || std::io::Error::from(std::io::ErrorKind::NotFound);
        let (reaped, pid, start) = {
            let ptys = self.ptys.lock();
            let handle = ptys.get(&id).ok_or_else(gone)?;
            if handle.on_host.is_some() {
                return Err(gone());
            }
            (
                Arc::clone(&handle.reaped),
                handle.leader_pid.ok_or_else(gone)?,
                handle.leader_start.ok_or_else(gone)?,
            )
        };
        let reaped = reaped.lock();
        if *reaped || crate::repo::process_start_time(pid) != Some(start) {
            return Err(gone());
        }
        f(pid)
    }

    /// O PTY mora no daemon local (não no app nem num host): o processo
    /// guardado sobrevive a uma queda do app e o boot o encerra.
    pub fn in_local_daemon(&self, id: PtyId) -> bool {
        self.ptys.lock().get(&id).is_some_and(|h| {
            h.in_daemon && h.on_host.is_none() && matches!(h.transport, Transport::Raw)
        })
    }
}

fn kill_handle(handle: PtyHandle) {
    let _ = try_kill_handle(handle);
}

/// O kill de sempre; o erro é o do sinal que não saiu (o do grupo, senão o do
/// processo). Quem já tinha saído não é erro.
fn try_kill_handle(mut handle: PtyHandle) -> std::io::Result<()> {
    let reaped = Arc::clone(&handle.reaped);
    let mut reaped = reaped.lock();
    // Já colhido (um `terminate` antes): o pid do líder pode ser de outro
    // processo agora. Nem varredura, nem `killpg`.
    if *reaped {
        return Ok(());
    }
    // Sessão efêmera: cada job do shell interativo tem grupo próprio e
    // escaparia do `killpg` do líder logo abaixo (princípio #9).
    // Sessão de host: o kill vai à fila da aba, que sai pelo link depois
    // (a main thread não espera a rede).
    if let Some(host) = &handle.on_host {
        host.kill();
        *reaped = true;
        return Ok(());
    }
    if let Some(sid) = handle.sweep_session {
        sweep_if_ours(sid, handle.leader_start, false);
    }
    let group = match handle.leader_pid.filter(|_| !handle.in_daemon) {
        Some(pid) => kill_process_group(pid),
        None => Ok(()),
    };
    let child = handle.child.kill();
    #[cfg(unix)]
    let child = child.or_else(|e| match e.raw_os_error() {
        Some(libc::ESRCH) => Ok(()),
        _ => Err(e),
    });
    *reaped = true;
    group.and(child)
}

/// Varre a sessão `sid` só se o líder ainda é o NOSSO. Quem chama segura o
/// lock de `reaped` e já viu `false`: ninguém colheu o líder, e enquanto ele
/// não é colhido o número dele — o SID — não volta para processo nenhum. Por
/// cima, o `waitid` sem colher confirma que o pid é filho nosso e o início do
/// processo bate com o do spawn (zumbi não tem início legível: passa).
/// `exited_only`: a varredura do `exit` não roda com o líder vivo.
fn sweep_if_ours(sid: u32, leader_start: Option<u64>, exited_only: bool) {
    use session_kill::{leader_state, Leader};
    match leader_state(sid) {
        Leader::Gone => return,
        Leader::Running if exited_only => return,
        Leader::Running | Leader::ExitedUnreaped => {}
    }
    if let (Some(spawned), Some(now)) = (leader_start, crate::repo::process_start_time(sid)) {
        if spawned != now {
            return;
        }
    }
    session_kill::kill_session(sid);
}

/// A varredura do `exit` pelo EOF do PTY (o caminho do macOS, que revoga o
/// tty quando o líder sai). O EOF pode chegar um instante antes de o líder
/// virar zumbi, daí a espera curta.
fn sweep_after_exit(sid: u32, leader_start: Option<u64>, reaped: &Mutex<bool>) {
    use session_kill::{leader_state, Leader};
    let deadline = Instant::now() + Duration::from_millis(500);
    while leader_state(sid) == Leader::Running && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let reaped = reaped.lock();
    if !*reaped {
        sweep_if_ours(sid, leader_start, true);
    }
}

/// O vigia da saída do líder, sem depender do EOF. No Linux o tty NÃO é
/// revogado quando o líder sai: o job que herdou o slave segura o master
/// aberto e o EOF nunca vem — nem a varredura, nem o `on_exit`. Esta thread
/// espera o líder sair (sem colher) e varre; com os jobs mortos o slave
/// fecha, vem o EOF e o resto segue pelo caminho normal. No macOS ela só
/// chega primeiro ou acha a sessão já vazia.
fn watch_leader_exit(id: PtyId, sid: u32, leader_start: Option<u64>, reaped: Arc<Mutex<bool>>) {
    let _ = std::thread::Builder::new()
        .name(format!("pty-leader-{id}"))
        .spawn(move || {
            if session_kill::wait_leader_exit(sid) {
                let reaped = reaped.lock();
                if !*reaped {
                    sweep_if_ours(sid, leader_start, true);
                }
            }
        });
}

pub(crate) use tyba_ptyd::process_group::kill_process_group;
#[cfg(unix)]
use tyba_ptyd::process_group::signal_process_group;

pub type SharedPtyPool = Arc<PtyPool>;

#[cfg(test)]
mod screen_state_tests {
    use super::ScreenState;

    #[test]
    fn detached_screen_never_queues_bytes() {
        let mut state = ScreenState::new(24, 80);
        state.parser.process(b"hello");
        assert!(state.take_pending().is_none());
    }

    #[test]
    fn bytes_queued_while_detached_are_discarded() {
        let mut state = ScreenState::new(24, 80);
        state.pending.extend_from_slice(b"stale");
        assert!(state.take_pending().is_none());
        assert!(state.pending.is_empty());
    }

    #[test]
    fn attached_screen_hands_over_queued_bytes_once() {
        let mut state = ScreenState::new(24, 80);
        state.attach("main");
        state.pending.extend_from_slice(b"live");
        assert_eq!(state.take_pending().as_deref(), Some(&b"live"[..]));
        assert!(state.take_pending().is_none());
    }

    #[test]
    fn taking_pending_keeps_the_buffer_reusable() {
        let mut state = ScreenState::new(24, 80);
        state.attach("main");
        state.pending.extend_from_slice(b"a");
        state.take_pending();
        state.pending.extend_from_slice(b"b");
        assert_eq!(state.take_pending().as_deref(), Some(&b"b"[..]));
    }

    #[test]
    fn a_second_window_keeps_the_stream_alive_after_the_first_detaches() {
        let mut state = ScreenState::new(24, 80);
        state.attach("main");
        state.attach("tyba-2");
        state.detach("main");
        state.pending.extend_from_slice(b"still live");
        assert_eq!(state.take_pending().as_deref(), Some(&b"still live"[..]));
    }

    #[test]
    fn detaching_an_unknown_window_is_a_noop() {
        let mut state = ScreenState::new(24, 80);
        state.detach("ghost");
        assert!(!state.attached());
    }

    #[test]
    fn last_detach_of_a_window_discards_pending_bytes() {
        let mut state = ScreenState::new(24, 80);
        state.attach("main");
        state.pending.extend_from_slice(b"stale");
        state.detach("main");
        assert!(!state.attached());
        assert!(state.pending.is_empty());
    }

    #[test]
    fn dropping_a_window_clears_every_attachment_it_held() {
        let mut state = ScreenState::new(24, 80);
        state.attach("main");
        state.attach("main");
        state.pending.extend_from_slice(b"orphaned");
        state.drop_window("main");
        assert!(!state.attached());
        assert!(state.pending.is_empty());
    }

    #[test]
    fn dropping_one_window_keeps_the_other_attached() {
        let mut state = ScreenState::new(24, 80);
        state.attach("main");
        state.attach("tyba-2");
        state.drop_window("tyba-2");
        state.pending.extend_from_slice(b"live");
        assert_eq!(state.take_pending().as_deref(), Some(&b"live"[..]));
    }
}

#[cfg(test)]
mod ingest_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use parking_lot::Mutex;

    use super::capture::CaptureMachine;
    use super::{apply_screen, ingest_chunk, LineEditorGate, ScreenState, SCROLLBACK_LINES};

    /// O que uma janela recebe ao anexar, na ordem de `PtyPool::attach`: o que
    /// estava na fila (que sai em broadcast, e ela já está ouvindo) e depois a
    /// foto da tela. A foto começa limpando o destino — por isso o que veio
    /// antes dela não conta, e o que vier depois conta duas vezes.
    fn attach_bytes(state: &mut ScreenState, window: &str) -> Vec<u8> {
        let mut seen = state.take_pending().unwrap_or_default();
        seen.extend_from_slice(&state.parser.screen().contents_formatted());
        state.attach(window);
        seen
    }

    /// A tela que esses bytes desenham num terminal virgem — é o que o webview
    /// mostra, e a única unidade em que "desenhou duas vezes" é afirmável.
    fn rendered(bytes: &[u8]) -> String {
        let mut parser = vt100::Parser::new(24, 80, SCROLLBACK_LINES);
        parser.process(bytes);
        parser.screen().contents()
    }

    /// A detecção do `ssh` digitado vista pela máquina de verdade: quem
    /// decide o que é saída do comando são os marcadores, não o teste.
    /// Fixtures sintéticas, no formato do hook de `tyba-zsh-rc.sh`.
    fn typed_ssh_run(chunks: &[String]) -> Vec<crate::ssh::typed::Detected> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let mut pipe = super::TypedSshPipe {
            tracker: Default::default(),
            on_detect: Box::new(move |d| sink.lock().push(d)),
        };
        let mut machine = CaptureMachine::new("s1".into());
        for (at, chunk) in chunks.iter().enumerate() {
            let now = 1_000 + at as i64;
            let actions = machine.on_chunk(chunk.as_bytes(), now, false);
            super::observe_typed_ssh(&mut pipe, &actions, chunk.as_bytes(), now);
        }
        let out = seen.lock().clone();
        out
    }

    fn typed_start(command: &str) -> String {
        use base64::Engine as _;
        format!(
            "\x1b]633;E;{}\x07\x1b]133;C\x07",
            base64::engine::general_purpose::STANDARD.encode(command)
        )
    }

    const LOCAL_PROMPT: &str = "\x1b]133;A\x07me@laptop:~$ \x1b]133;B\x07";

    #[test]
    fn a_typed_ssh_that_logs_in_is_detected_once() {
        let got = typed_ssh_run(&[
            format!("{LOCAL_PROMPT}{}", typed_start("ssh -p 2222 deploy@web")),
            "deploy@web's password: ".into(),
            "\r\nLast login: Mon Nov  9 from 192.0.2.1\r\n".into(),
            "deploy@web:~$ ".into(),
        ]);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].destination.host, "web");
        assert_eq!(got[0].destination.user.as_deref(), Some("deploy"));
        assert_eq!(got[0].destination.port, Some(2222));
        assert_eq!(got[0].block_started_at_ms, Some(1_000));
    }

    #[test]
    fn the_local_prompt_around_a_failed_ssh_is_not_a_login() {
        // Prompt local antes do marcador, no mesmo chunk, e depois do fim.
        let got = typed_ssh_run(&[
            format!("{LOCAL_PROMPT}{}", typed_start("ssh web")),
            format!(
                "ssh: connect to host web port 22: Connection refused\r\n\x1b]133;D;255\x07{LOCAL_PROMPT}"
            ),
        ]);
        assert!(got.is_empty(), "{got:?}");
        // Tudo num chunk só.
        let got = typed_ssh_run(&[format!(
            "{LOCAL_PROMPT}{}refused\r\n\x1b]133;D;255\x07{LOCAL_PROMPT}",
            typed_start("ssh web")
        )]);
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn other_commands_never_reach_the_login_watch() {
        let got = typed_ssh_run(&[
            typed_start("ssh web uptime"),
            "Last login: x\r\nweb$ ".into(),
            format!("\x1b]133;D;0\x07{LOCAL_PROMPT}{}", typed_start("bash")),
            "laptop$ ".into(),
        ]);
        assert!(got.is_empty(), "{got:?}");
    }

    /// O portão nasce fechado: sem isso a espera passaria direto e a linha
    /// voltaria a ser escrita num shell que ainda não lê.
    #[test]
    fn the_line_editor_gate_starts_closed() {
        let gate = LineEditorGate::default();
        assert!(!gate.wait_open(Duration::from_millis(10)));
    }

    /// O `633;P` é o sinal, e ele vale em QUALQUER modo — é o editor de linha
    /// que abre o portão, não o modo prompt. Um shell em modo clássico também
    /// tem `bindkey '\e='` e também aceita a injeção; exigir `tyba-prompt=1`
    /// aqui deixaria a submissão pendurada até o teto justamente nele.
    #[test]
    fn any_prompt_report_opens_the_line_editor_gate() {
        for report in [
            b"\x1b]633;P;tyba-prompt=1\x07".as_slice(),
            b"\x1b]633;P;tyba-prompt=0\x07",
        ] {
            let mut state = ScreenState::new(24, 80);
            let gate = Arc::clone(&state.line_editor);
            let mut machine = CaptureMachine::new("s1".into());
            assert!(!gate.wait_open(Duration::from_millis(0)));
            ingest_chunk(&mut state, &mut machine, report, 1_000);
            assert!(
                gate.wait_open(Duration::from_millis(0)),
                "o `633;P` não abriu o portão: {report:?}"
            );
        }
    }

    /// Saída comum não abre o portão. É o teste que dá sentido aos outros: o rc
    /// do usuário IMPRIME enquanto carrega — `Last login`, banner de nvm, OSC 7
    /// —, e um portão que abrisse com byte qualquer abriria no primeiro deles,
    /// deixando a espera valendo zero justamente na janela que ela cobre.
    #[test]
    fn output_during_startup_does_not_open_the_line_editor_gate() {
        let mut state = ScreenState::new(24, 80);
        let gate = Arc::clone(&state.line_editor);
        let mut machine = CaptureMachine::new("s1".into());
        for chunk in [
            b"Last login: Fri Aug 22\r\n".as_slice(),
            b"\x1b]7;file:///Users/tester\x07",
            b"nvm carregando...\r\n",
        ] {
            ingest_chunk(&mut state, &mut machine, chunk, 1_000);
        }
        assert!(!gate.wait_open(Duration::from_millis(0)));
    }

    /// Quem já esperava acorda — a espera não pode depender de o portão já
    /// estar aberto na hora de perguntar.
    #[test]
    fn a_waiter_wakes_when_the_shell_reaches_its_line_editor() {
        let state = Arc::new(Mutex::new(ScreenState::new(24, 80)));
        let gate = Arc::clone(&state.lock().line_editor);
        let opener = Arc::clone(&state);
        let waiter = std::thread::spawn(move || gate.wait_open(Duration::from_secs(5)));
        let mut machine = CaptureMachine::new("s1".into());
        std::thread::sleep(Duration::from_millis(30));
        ingest_chunk(
            &mut opener.lock(),
            &mut machine,
            b"\x1b]633;P;tyba-prompt=1\x07",
            1_000,
        );
        assert!(waiter.join().unwrap());
    }

    #[test]
    fn ingesting_a_chunk_queues_it_for_an_attached_screen() {
        let mut state = ScreenState::new(24, 80);
        state.attach("main");
        let mut machine = CaptureMachine::new("s1".into());
        ingest_chunk(&mut state, &mut machine, b"tyba", 1_000);
        assert_eq!(state.take_pending().as_deref(), Some(&b"tyba"[..]));
        assert!(state.parser.screen().contents().contains("tyba"));
    }

    #[test]
    fn ingesting_a_chunk_queues_nothing_for_a_detached_screen() {
        let mut state = ScreenState::new(24, 80);
        let mut machine = CaptureMachine::new("s1".into());
        ingest_chunk(&mut state, &mut machine, b"tyba", 1_000);
        assert!(state.pending.is_empty());
        assert!(state.parser.screen().contents().contains("tyba"));
    }

    /// O achado do review no nível do encanamento. Num comando incompleto o
    /// `133;C` nunca chega, então nada repunha o eco engolido: o core, que vê o
    /// chunk inteiro, ficava com a linha submetida, e a janela anexada só com o
    /// `PS2`. Trocar de aba e voltar consertava — a foto vem do core —, ficar
    /// olhando não.
    #[test]
    fn an_incomplete_command_leaves_the_window_with_the_screen_the_core_has() {
        let mut state = ScreenState::new(24, 80);
        state.attach("main");
        let mut machine = CaptureMachine::new("s1".into());
        let mut seen = Vec::new();
        for chunk in [
            b"\x1b]633;P;tyba-prompt=1\x07".as_slice(),
            b"\x1b]133;B\x07",
            b"for i in 1 2 3; do\r\nfor> ",
        ] {
            ingest_chunk(&mut state, &mut machine, chunk, 1_000);
            seen.extend(state.take_pending().unwrap_or_default());
        }
        assert!(
            rendered(&seen).contains("for i in 1 2 3; do"),
            "a janela ficou sem a linha que o `PS2` espera terminar: {:?}",
            rendered(&seen)
        );
        assert_eq!(rendered(&seen), state.parser.screen().contents());
    }

    /// A invariante que o lock único sustenta: só existem duas ordens em que um
    /// `attach` pode cair em relação a um chunk — antes dele e depois dele —, e
    /// as duas têm de deixar a janela com a mesma tela do core. É por não haver
    /// uma terceira ordem que a duplicação some.
    #[test]
    fn an_attacher_sees_the_same_screen_on_either_side_of_a_chunk() {
        let chunk = b"tyba\r\n";

        let mut before = ScreenState::new(24, 80);
        let mut machine = CaptureMachine::new("s1".into());
        let mut seen_before = attach_bytes(&mut before, "main");
        ingest_chunk(&mut before, &mut machine, chunk, 1_000);
        seen_before.extend(before.take_pending().unwrap_or_default());

        let mut after = ScreenState::new(24, 80);
        let mut machine = CaptureMachine::new("s1".into());
        ingest_chunk(&mut after, &mut machine, chunk, 1_000);
        let mut seen_after = attach_bytes(&mut after, "main");
        seen_after.extend(after.take_pending().unwrap_or_default());

        assert_eq!(rendered(&seen_before), rendered(&seen_after));
        assert_eq!(rendered(&seen_before), before.parser.screen().contents());
    }

    /// A terceira ordem, executada à mão: parse num lock, `attach` na fresta,
    /// `apply_screen` noutro. A foto já traz o chunk e o `attached()` do segundo
    /// lock manda o mesmo chunk para a fila — a janela desenha a saída duas
    /// vezes.
    ///
    /// O teste existe porque a corrida em si não é testável: ela mora no
    /// entrelaçamento de duas threads e some ao olhar. Isto é o mais perto que
    /// dá de deixá-la executável, e é o que torna verificável o motivo de
    /// `ingest_chunk` ser um bloco só.
    #[test]
    fn splitting_the_step_draws_the_chunk_twice() {
        let chunk = b"tyba\r\n";
        let mut state = ScreenState::new(24, 80);
        let mut machine = CaptureMachine::new("s1".into());

        state.parser.process(chunk);
        let alt_screen = state.parser.screen().alternate_screen();
        let actions = machine.on_chunk(chunk, 1_000, alt_screen);

        let mut seen = attach_bytes(&mut state, "main");

        apply_screen(&mut state, chunk, &actions);
        seen.extend(state.take_pending().unwrap_or_default());

        assert_eq!(rendered(&seen).matches("tyba").count(), 2);
        assert_eq!(state.parser.screen().contents().matches("tyba").count(), 1);
    }
}

/// A prova de que o produtor está LIGADO — um PTY de verdade, um app mock, e o
/// palpite chegando ao sink.
///
/// Existe porque o resto da fiação é invisível ao teste unitário: com o `spawn`
/// resolvendo o observador por dentro, trocar a resolução por `None` deixaria
/// toda a suíte verde e o produtor desligado em campo. É a diferença entre
/// "compila" e "funciona".
#[cfg(all(test, unix))]
mod spawn_observed_tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use parking_lot::Mutex;
    use portable_pty::CommandBuilder;

    use super::{PtyId, PtyPool};
    use crate::session::{AgentRunnerKind, ObservedAgent, ObservedState, SessionKind};
    use crate::status::observer::ScreenObserver;
    use crate::status::registry::ManifestRegistry;

    const CODEX: &str = r#"
id = "codex"
match = { title = ["Codex"] }

[[rules]]
id = "working"
state = "running"
region = { bottom_lines = 3 }
contains = ["esc to interrupt"]
"#;

    /// Manifesto que só reconhece pelo BINÁRIO. É o caso que a cutucada existe
    /// para servir: nada na tela identifica, e a identidade chega pelo poll.
    const CODEX_POR_PROCESSO: &str = r#"
id = "codex"
match = { process = ["codex"] }
"#;

    type Visto = Arc<Mutex<Vec<Option<ObservedAgent>>>>;

    /// O que a sonda de processo devolve, trocável no meio do teste — é assim
    /// que o poll de 2 s se comporta em campo.
    type Sonda = Arc<Mutex<Option<String>>>;

    fn pool_com_manifesto() -> (PtyPool, Visto) {
        let pool = PtyPool::new();
        let visto: Visto = Arc::new(Mutex::new(Vec::new()));
        let da_fabrica = Arc::clone(&visto);
        pool.set_screen_observers(Arc::new(move |_id, kind| {
            let do_sink = Arc::clone(&da_fabrica);
            ScreenObserver::for_session(
                kind,
                Arc::new(ManifestRegistry::from_sources(&[CODEX])),
                Box::new(|| None),
                Box::new(move |observed| do_sink.lock().push(observed)),
                crate::status::observed_notify::ObservedNotifier::silent(),
            )
        }));
        (pool, visto)
    }

    fn pool_com_sonda() -> (PtyPool, Visto, Sonda) {
        let pool = PtyPool::new();
        let visto: Visto = Arc::new(Mutex::new(Vec::new()));
        let sonda: Sonda = Arc::new(Mutex::new(None));
        let da_fabrica = Arc::clone(&visto);
        let sonda_da_fabrica = Arc::clone(&sonda);
        pool.set_screen_observers(Arc::new(move |_id, kind| {
            let do_sink = Arc::clone(&da_fabrica);
            let do_probe = Arc::clone(&sonda_da_fabrica);
            ScreenObserver::for_session(
                kind,
                Arc::new(ManifestRegistry::from_sources(&[CODEX_POR_PROCESSO])),
                Box::new(move || do_probe.lock().clone()),
                Box::new(move |observed| do_sink.lock().push(observed)),
                crate::status::observed_notify::ObservedNotifier::silent(),
            )
        }));
        (pool, visto, sonda)
    }

    /// Uma rajada com a tela do agente no FIM: o primeiro `printf` chega bem
    /// depois do último flush (vira quadro na hora), e o segundo chega 5 ms
    /// atrás dele — dentro da janela, portanto sem quadro próprio. Só o
    /// assentamento vê essa segunda tela.
    fn tela_de_codex_no_fim_da_rajada() -> CommandBuilder {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(
            "sleep 0.1; printf 'inicio\\n'; sleep 0.005; \
             printf '\\033]0;Codex\\007. Working (2s . esc to interrupt)\\n'; sleep 0.2",
        );
        cmd
    }

    fn espera(visto: &Visto, o_que: impl Fn(&[Option<ObservedAgent>]) -> bool) -> bool {
        espera_ate(visto, Duration::from_secs(10), o_que)
    }

    /// Para afirmar que algo NÃO acontece, o teto é curto de propósito: o
    /// processo do teste vive ~0,3 s, e esperar dez segundos por um palpite que
    /// não vem é só suíte lenta.
    fn espera_ate(
        visto: &Visto,
        teto: Duration,
        o_que: impl Fn(&[Option<ObservedAgent>]) -> bool,
    ) -> bool {
        let prazo = Instant::now() + teto;
        while Instant::now() < prazo {
            if o_que(&visto.lock()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn a_sessao_de_shell_recebe_o_palpite_do_pty_de_verdade() {
        let app = tauri::test::mock_app();
        let (pool, visto) = pool_com_manifesto();

        pool.spawn(
            app.handle().clone(),
            PtyId::new_v4(),
            tela_de_codex_no_fim_da_rajada(),
            None,
            None,
            80,
            24,
            &SessionKind::Shell,
            Box::new(|| {}),
        )
        .unwrap();

        assert!(
            espera(&visto, |publicados| publicados.iter().flatten().any(|o| {
                o.agent == "codex" && o.state == Some(ObservedState::Running)
            })),
            "o palpite nunca chegou ao sink: publicados={:?}",
            visto.lock()
        );

        // E o fim do processo leva o palpite junto — senão o quadro fica
        // apontando um agente que morreu com o terminal.
        assert!(
            espera(&visto, |publicados| publicados.last() == Some(&None)),
            "o palpite sobreviveu à morte do PTY: publicados={:?}",
            visto.lock()
        );
    }

    /// A cutucada do poll de processo, ponta a ponta.
    ///
    /// O caso real: o dono digita `claude` num shell, a tela assenta, e dois
    /// segundos depois o poll descobre o binário. Nesse instante a thread
    /// emissora está parada no `recv` e não há mais saída nenhuma vindo do
    /// PTY — sem `nudge_screen`, ninguém reavalia e o agente jamais entra na
    /// lista, por mais que a faixa âmbar (que nasce do mesmo poll) já esteja
    /// na tela dizendo que ele existe.
    ///
    /// Sem o teste a fiação seria invisível: trocar o corpo de `nudge_screen`
    /// por `false` deixa a suíte inteira verde.
    #[test]
    fn o_poll_de_processo_acorda_a_reavaliacao_com_a_tela_parada() {
        let app = tauri::test::mock_app();
        let (pool, visto, sonda) = pool_com_sonda();
        let id = PtyId::new_v4();

        // Fala uma vez e cala a boca: depois do `printf` não há mais flush
        // nenhum, que é a condição em que o bug aparecia.
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("printf 'prompt\n'; sleep 3");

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
        .unwrap();

        // Deixa a rajada inicial passar: é ela que fecha o portão de sequência.
        std::thread::sleep(Duration::from_millis(400));
        assert!(
            visto.lock().iter().flatten().next().is_none(),
            "identificou um agente antes de a sonda saber de algum: {:?}",
            visto.lock()
        );

        *sonda.lock() = Some("codex".to_string());
        assert!(pool.nudge_screen(id), "a cutucada não achou a sessão");

        assert!(
            espera_ate(&visto, Duration::from_secs(2), |publicados| {
                publicados.iter().flatten().any(|o| o.agent == "codex")
            }),
            "o agente descoberto pelo poll nunca chegou ao sink: {:?}",
            visto.lock()
        );
    }

    /// A mesma fiação, do outro lado: onde há hook, a tela não opina — e a
    /// recusa acontece antes de qualquer recorte.
    #[test]
    fn a_sessao_de_agente_gerenciada_nao_recebe_palpite_nenhum() {
        let app = tauri::test::mock_app();
        let (pool, visto) = pool_com_manifesto();

        pool.spawn(
            app.handle().clone(),
            PtyId::new_v4(),
            tela_de_codex_no_fim_da_rajada(),
            None,
            None,
            80,
            24,
            &SessionKind::Agent {
                runner: AgentRunnerKind::Codex,
            },
            Box::new(|| {}),
        )
        .unwrap();

        assert!(
            !espera_ate(&visto, Duration::from_secs(2), |publicados| {
                !publicados.is_empty()
            }),
            "sessão com hook recebeu palpite de tela: publicados={:?}",
            visto.lock()
        );
    }

    /// OSC 7501 ponta a ponta: o programa pergunta, o core responde na
    /// entrada do PTY ANTES do DA, e o relato vira estado da sessão.
    #[test]
    fn osc_7501_responde_a_deteccao_e_vira_estado() {
        let app = tauri::test::mock_app();
        let (pool, visto) = pool_com_manifesto();
        let id = PtyId::new_v4();

        // Modo cru para a resposta não esperar Enter nem ecoar. Lê exatamente
        // os 10 bytes de `ESC ] 7501 ; ? ESC \` e mostra o que veio; sem
        // resposta, o `time 20` desiste em 2 s e o teste falha em vez de travar.
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(
            "stty raw -echo min 0 time 20; printf '\\033]7501;?\\033\\\\'; \
             r=$(dd bs=1 count=10 2>/dev/null | od -An -c | tr -d ' \\n'); \
             stty sane; printf 'RESP[%s]\\n' \"$r\"; \
             printf '\\033]7501;state=blocked:kind=permission:app=meu-app\\007'; sleep 1",
        );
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
        .unwrap();

        let screen = pool.screen_of(id).unwrap();
        let prazo = Instant::now() + Duration::from_secs(10);
        let tela = loop {
            let tela = screen.lock().parser.screen().contents();
            if tela.contains("RESP[") || Instant::now() >= prazo {
                break tela;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            tela.contains(r"RESP[033]7501;?033\]"),
            "a resposta à detecção não chegou como devia: {tela:?}"
        );
        assert!(
            espera(&visto, |publicados| publicados.iter().flatten().any(|o| {
                o.agent == "meu-app"
                    && o.state == Some(ObservedState::AwaitingInput)
                    && o.kind == Some(crate::session::ObservedWait::Permission)
            })),
            "o relato não virou estado: {:?}",
            visto.lock()
        );
    }

    /// Sessão com hook: o relato do programa não vira estado nenhum.
    #[test]
    fn osc_7501_nao_mexe_em_sessao_com_hook() {
        let app = tauri::test::mock_app();
        let (pool, visto) = pool_com_manifesto();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("printf '\\033]7501;state=blocked:kind=permission\\007'; sleep 0.3");
        pool.spawn(
            app.handle().clone(),
            PtyId::new_v4(),
            cmd,
            None,
            None,
            80,
            24,
            &SessionKind::Agent {
                runner: AgentRunnerKind::ClaudeCode,
            },
            Box::new(|| {}),
        )
        .unwrap();

        assert!(
            !espera_ate(&visto, Duration::from_secs(1), |p| !p.is_empty()),
            "OSC 7501 mexeu em sessão com hook: {:?}",
            visto.lock()
        );
    }
}

#[cfg(all(test, unix))]
mod cano_tests {
    use super::*;
    use crate::session::cano::{CanoOutcome, CanoWatch};
    use crate::ssh::tmux::login_marker;

    const NONCE: &str = "0123456789abcdef0123456789abcdef";

    fn ssh_kind() -> SessionKind {
        SessionKind::Ssh {
            host_id: "h".into(),
        }
    }

    fn shell(script: &str) -> CommandBuilder {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(script);
        cmd
    }

    type Events = Arc<Mutex<Vec<String>>>;

    fn spawn_cano(pool: &PtyPool, id: PtyId, script: &str, events: &Events) {
        let app = tauri::test::mock_app();
        let (on_login, on_finish, on_exit) =
            (Arc::clone(events), Arc::clone(events), Arc::clone(events));
        pool.spawn_cano(
            app.handle().clone(),
            id,
            shell(script),
            100,
            30,
            &ssh_kind(),
            LoginPipe {
                watch: CanoWatch::new(NONCE),
                on_login: Box::new(move || on_login.lock().push("login".into())),
                on_finish: Box::new(move |outcome| {
                    let label = match outcome {
                        CanoOutcome::LoggedIn => "finish:logged_in".to_string(),
                        CanoOutcome::NotLoggedIn { tail } => {
                            format!("finish:{}", String::from_utf8_lossy(&tail).trim())
                        }
                    };
                    on_finish.lock().push(label);
                }),
            },
            Box::new(move || on_exit.lock().push("exit".into())),
        )
        .unwrap();
    }

    fn wait_for(events: &Events, what: &str) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if events.lock().iter().any(|e| e == what) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        events.lock().clone()
    }

    #[test]
    fn marco_do_cano_avisa_o_login_e_a_saida_chega_depois_do_desfecho() {
        let pool = PtyPool::new();
        let events: Events = Arc::default();
        let marker = String::from_utf8(login_marker(NONCE)).unwrap();
        let script = format!("printf 'Last login\\r\\n'; printf '%s' '{marker}'; sleep 0.1");
        spawn_cano(&pool, PtyId::new_v4(), &script, &events);
        let seen = wait_for(&events, "exit");
        assert_eq!(seen, ["login", "finish:logged_in", "exit"]);
    }

    #[test]
    fn saida_sem_marco_entrega_o_que_o_ssh_escreveu() {
        let pool = PtyPool::new();
        let events: Events = Arc::default();
        spawn_cano(
            &pool,
            PtyId::new_v4(),
            "echo 'root@vps.example.test: Permission denied (publickey).'; exit 255",
            &events,
        );
        let seen = wait_for(&events, "exit");
        assert_eq!(
            seen,
            [
                "finish:root@vps.example.test: Permission denied (publickey).",
                "exit"
            ]
        );
    }

    #[test]
    fn religar_o_cano_no_mesmo_id_herda_janelas_e_tamanho() {
        let pool = PtyPool::new();
        let events: Events = Arc::default();
        let id = PtyId::new_v4();
        spawn_cano(&pool, id, "sleep 0.3", &events);
        pool.screen_of(id).unwrap().lock().attach("main");
        pool.resize(id, 132, 41).unwrap();
        wait_for(&events, "exit");

        let again: Events = Arc::default();
        spawn_cano(&pool, id, "stty size; sleep 0.3", &again);
        let screen = pool.screen_of(id).unwrap();
        assert!(
            screen.lock().attached(),
            "o pane que mostrava o Cano antigo continua recebendo a saída"
        );
        assert_eq!(pool.ptys.lock().get(&id).unwrap().size, (132, 41));
        wait_for(&again, "exit");
        let contents = screen.lock().parser.screen().contents();
        assert!(
            contents.contains("41 132"),
            "o PTY novo nasce no tamanho do pane: {contents:?}"
        );
    }
}

#[cfg(all(test, unix))]
mod transport_tests {
    use tauri::Listener;

    use super::tmux_control::{capture_pane, refresh_client, send_keys, CAPTURE_LINES};
    use super::*;

    const MARKER: &str = "\x1b]633;P;tyba-ctl=0123456789abcdef0123456789abcdef\x07";
    const TARGET: &str = "tyba-teste";

    fn kind() -> SessionKind {
        SessionKind::Ssh {
            host_id: "h".into(),
        }
    }

    /// Um tmux de mentira: escreve o prelúdio cru, troca para o protocolo e
    /// devolve cada comando recebido como saída do pane — é assim que o teste
    /// vê o que o transporte escreveu.
    fn fake_tmux() -> CommandBuilder {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(format!(
            "printf 'Last login\\r\\n'; printf '{MARKER}'; \
             printf '%%output %%0 pronto\\\\015\\\\012\\n'; \
             while IFS= read -r linha; do \
               printf '%%output %%0 [%s]\\\\015\\\\012\\n' \"$linha\"; \
             done"
        ));
        cmd
    }

    fn control() -> Transport {
        Transport::TmuxControl {
            pane: TARGET.into(),
            session: TARGET.into(),
            control_marker: Some(MARKER.into()),
        }
    }

    fn spawn(pool: &PtyPool, id: PtyId, transport: Transport, cmd: CommandBuilder) {
        let app = tauri::test::mock_app();
        spawn_em(app.handle(), pool, id, transport, cmd);
    }

    /// O mesmo spawn com o app na mão de quem chama — é o que permite escutar
    /// os eventos da sessão.
    fn spawn_em(
        app: &tauri::AppHandle<tauri::test::MockRuntime>,
        pool: &PtyPool,
        id: PtyId,
        transport: Transport,
        cmd: CommandBuilder,
    ) {
        pool.spawn_with_transport(
            app.clone(),
            id,
            cmd,
            None,
            None,
            100,
            30,
            &kind(),
            None,
            transport,
            Box::new(|| {}),
        )
        .unwrap();
    }

    type Anuncios = Arc<Mutex<Vec<String>>>;

    /// Tudo que a sessão anunciar sobre o transporte, na ordem — assinado
    /// ANTES do spawn, que é a única forma de ouvir o estado inicial.
    fn escutar_transporte(app: &tauri::AppHandle<tauri::test::MockRuntime>, id: PtyId) -> Anuncios {
        let anuncios: Anuncios = Arc::default();
        let sink = Arc::clone(&anuncios);
        app.listen(format!("session://transport/{id}"), move |event| {
            let payload: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
            sink.lock()
                .push(payload["transport"].as_str().unwrap().to_string());
        });
        anuncios
    }

    fn esperar_anuncios(anuncios: &Anuncios, quantos: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while anuncios.lock().len() < quantos && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        anuncios.lock().clone()
    }

    fn wait_for_screen(pool: &PtyPool, id: PtyId, what: &str) -> String {
        let screen = pool.screen_of(id).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let contents = screen.lock().parser.screen().contents();
            if contents.contains(what) || Instant::now() >= deadline {
                return contents;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn escrever_no_pane_anula_o_negar_do_aviso() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("printf 'pronto\\r\\n'; read -r l");
        spawn(&pool, id, Transport::Raw, cmd);
        wait_for_screen(&pool, id, "pronto");
        let token = crate::notifications::deny::tokens().issue(id);
        pool.write(id, b"1\r").unwrap();
        assert_eq!(crate::notifications::deny::tokens().redeem(token), None);
        let _ = pool.kill(id);
    }

    #[test]
    fn o_transporte_cru_entrega_o_byte_como_sempre() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("printf 'cru\\r\\n'; while IFS= read -r l; do printf '[%s]\\r\\n' \"$l\"; done");
        spawn(&pool, id, Transport::Raw, cmd);
        wait_for_screen(&pool, id, "cru");
        pool.write(id, b"oi\r").unwrap();
        let contents = wait_for_screen(&pool, id, "[oi]");
        assert!(contents.contains("cru"), "{contents:?}");
        assert!(
            contents.contains("[oi]"),
            "o byte escrito chega inteiro ao processo: {contents:?}"
        );
        pool.kill(id).unwrap();
    }

    #[test]
    fn o_preludio_cru_aparece_e_o_protocolo_nao() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        spawn(&pool, id, control(), fake_tmux());
        let contents = wait_for_screen(&pool, id, "pronto");
        assert!(
            contents.contains("Last login"),
            "o banner do ssh é byte cru: {contents:?}"
        );
        assert!(
            contents.contains("pronto"),
            "depois do marco, o %output vira tela: {contents:?}"
        );
        assert!(
            !contents.contains("%output"),
            "o protocolo nunca chega à tela: {contents:?}"
        );
        pool.kill(id).unwrap();
    }

    #[test]
    fn ao_trocar_de_protocolo_o_transporte_declara_o_tamanho() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        spawn(&pool, id, control(), fake_tmux());
        let contents = wait_for_screen(&pool, id, &refresh_client(100, 30));
        assert!(
            contents.contains(&refresh_client(100, 30)),
            "o cliente de controle não herda tamanho de tty: {contents:?}"
        );
        pool.kill(id).unwrap();
    }

    #[test]
    fn escrita_em_modo_de_controle_vira_send_keys() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        spawn(&pool, id, control(), fake_tmux());
        wait_for_screen(&pool, id, "pronto");
        pool.write(id, "é\r".as_bytes()).unwrap();
        let esperado = send_keys(TARGET, "é\r".as_bytes());
        let contents = wait_for_screen(&pool, id, &esperado);
        assert!(contents.contains(&esperado), "{contents:?}");
        pool.kill(id).unwrap();
    }

    #[test]
    fn redimensionar_em_modo_de_controle_vira_refresh_client() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        spawn(&pool, id, control(), fake_tmux());
        wait_for_screen(&pool, id, "pronto");
        pool.resize(id, 90, 25).unwrap();
        let contents = wait_for_screen(&pool, id, &refresh_client(90, 25));
        assert!(contents.contains(&refresh_client(90, 25)), "{contents:?}");
        assert_eq!(
            pool.ptys.lock().get(&id).unwrap().size,
            (90, 25),
            "o tamanho que o core guarda acompanha o pane"
        );
        pool.kill(id).unwrap();
    }

    #[test]
    fn redesenhar_pede_a_captura_ao_tmux() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        spawn(&pool, id, control(), fake_tmux());
        wait_for_screen(&pool, id, "pronto");
        pool.redraw_from_capture(id).unwrap();
        let esperado = capture_pane(TARGET, CAPTURE_LINES);
        let contents = wait_for_screen(&pool, id, &esperado);
        assert!(contents.contains(&esperado), "{contents:?}");
        pool.kill(id).unwrap();
    }

    /// Reatar chama o redesenho antes de o tmux existir: o pedido espera a
    /// troca de protocolo em vez de virar lixo no meio do prelúdio do ssh.
    #[test]
    fn redesenho_pedido_antes_do_marco_espera_o_protocolo_comecar() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(format!(
            "printf 'Last login\\r\\n'; sleep 0.5; printf '{MARKER}'; \
             while IFS= read -r linha; do \
               printf '%%output %%0 [%s]\\\\015\\\\012\\n' \"$linha\"; \
             done"
        ));
        spawn(&pool, id, control(), cmd);
        wait_for_screen(&pool, id, "Last login");
        pool.redraw_from_capture(id).unwrap();
        let esperado = capture_pane(TARGET, CAPTURE_LINES);
        let contents = wait_for_screen(&pool, id, &esperado);
        assert!(
            contents.contains(&esperado),
            "a captura sai depois do marco, nunca antes: {contents:?}"
        );
        pool.kill(id).unwrap();
    }

    /// O transporte contra um tmux de verdade, na máquina local e numa sessão
    /// descartável com socket próprio — nunca contra host remoto.
    ///
    /// `cargo test --lib pty::transport_tests::contra_o_tmux_de_verdade -- --ignored`
    #[test]
    #[ignore = "precisa do binário do tmux; não roda na suíte padrão"]
    fn contra_o_tmux_de_verdade_a_tela_vem_do_output_e_o_redesenho_da_captura() {
        let tmux = "/opt/homebrew/bin/tmux";
        assert!(
            std::path::Path::new(tmux).exists(),
            "sem tmux em {tmux} este teste não tem o que exercitar"
        );
        /// Servidor de tmux descartável: morre mesmo se o teste estourar no
        /// meio, para não deixar um `sh` pendurado na máquina do dono.
        struct ServidorDescartavel {
            tmux: &'static str,
            socket: String,
        }
        impl Drop for ServidorDescartavel {
            fn drop(&mut self) {
                let _ = std::process::Command::new(self.tmux)
                    .args(["-L", &self.socket, "kill-server"])
                    .status();
            }
        }

        let socket = format!("tyba-blk1-{}", Uuid::new_v4().simple());
        let _servidor = ServidorDescartavel {
            tmux,
            socket: socket.clone(),
        };
        let name = format!("tyba-blk1-{}", Uuid::new_v4().simple());

        let mut cmd = CommandBuilder::new(tmux);
        for arg in ["-L", &socket, "-C", "new-session", "-A", "-s", &name] {
            cmd.arg(arg);
        }
        cmd.arg("/bin/sh");
        cmd.env("TERM", "xterm-256color");

        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        spawn(
            &pool,
            id,
            Transport::TmuxControl {
                pane: name.clone(),
                session: name.clone(),
                // Sem prelúdio de ssh: o primeiro byte já é protocolo.
                control_marker: None,
            },
            cmd,
        );

        let prompt = wait_for_screen(&pool, id, "$");
        assert!(
            !prompt.contains("%output") && !prompt.contains("%begin"),
            "o protocolo não chega à tela: {prompt:?}"
        );
        pool.write(id, b"printf 'OLA-DO-TMUX\\n'\r").unwrap();
        let depois = wait_for_screen(&pool, id, "OLA-DO-TMUX");
        assert!(
            depois.matches("OLA-DO-TMUX").count() >= 2,
            "o eco do comando e a saída dele: {depois:?}"
        );

        // Reatar: o `capture-pane` é o único jeito de a tela voltar.
        pool.kill(id).unwrap();
        let id = PtyId::new_v4();
        let mut cmd = CommandBuilder::new(tmux);
        for arg in ["-L", &socket, "-C", "new-session", "-A", "-s", &name] {
            cmd.arg(arg);
        }
        cmd.arg("/bin/sh");
        spawn(
            &pool,
            id,
            Transport::TmuxControl {
                pane: name.clone(),
                session: name.clone(),
                control_marker: None,
            },
            cmd,
        );
        pool.redraw_from_capture(id).unwrap();
        let reatado = wait_for_screen(&pool, id, "OLA-DO-TMUX");
        assert!(
            reatado.contains("OLA-DO-TMUX"),
            "o redesenho traz o que a sessão já tinha: {reatado:?}"
        );
        assert!(
            !reatado.contains("%begin"),
            "o embrulho do bloco fica fora da tela: {reatado:?}"
        );

        pool.kill(id).unwrap();
    }

    #[test]
    fn a_senha_digitada_antes_do_marco_vai_crua_ao_ssh() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(format!(
            "printf 'Password: '; IFS= read -r senha; printf '<%s>\\r\\n' \"$senha\"; \
             printf '{MARKER}'; sleep 0.3"
        ));
        spawn(&pool, id, control(), cmd);
        wait_for_screen(&pool, id, "Password:");
        pool.write(id, b"segredo\r").unwrap();
        let contents = wait_for_screen(&pool, id, "<segredo>");
        assert!(
            contents.contains("<segredo>"),
            "antes do marco o transporte é cru — send-keys aqui seria lixo: {contents:?}"
        );
        pool.kill(id).unwrap();
    }

    /// O par de escrita de `prompt_mode`. Quem reata uma sessão integrada sabe
    /// que ela era integrada, mas o `capture-pane` devolve só o texto do pane:
    /// nenhum `633;P` volta com ele, e sem esta marca a aparência integrada só
    /// reapareceria depois do próximo prompt de verdade.
    #[test]
    fn marcar_o_modo_prompt_mexe_so_na_sessao_pedida() {
        let pool = PtyPool::new();
        let (um, outro) = (PtyId::new_v4(), PtyId::new_v4());
        spawn(&pool, um, control(), fake_tmux());
        spawn(&pool, outro, control(), fake_tmux());

        pool.set_prompt_mode(um, true);

        assert_eq!(pool.prompt_mode(um), Some(true));
        assert_eq!(
            pool.prompt_mode(outro),
            Some(false),
            "a marca é de uma sessão, não do pool"
        );
        pool.kill(um).unwrap();
        pool.kill(outro).unwrap();
    }

    /// Ligar o modo prompt é dizer que o `633;P` aconteceu — e é ele que abre o
    /// portão do editor de linha (ver [`LineEditorGate`]). Sem isso a primeira
    /// submissão numa sessão reatada esperaria o teto inteiro de
    /// `LINE_EDITOR_WAIT` antes de sair, num shell que já está no prompt há
    /// minutos.
    #[test]
    fn ligar_o_modo_prompt_abre_o_portao_do_editor_de_linha() {
        let pool = PtyPool::new();
        let (aberto, fechado) = (PtyId::new_v4(), PtyId::new_v4());
        spawn(&pool, aberto, control(), fake_tmux());
        spawn(&pool, fechado, control(), fake_tmux());

        pool.set_prompt_mode(aberto, true);
        pool.set_prompt_mode(fechado, false);

        assert!(pool
            .line_editor_gate(aberto)
            .unwrap()
            .wait_open(Duration::from_millis(10)));
        assert!(
            !pool
                .line_editor_gate(fechado)
                .unwrap()
                .wait_open(Duration::from_millis(10)),
            "desligar o modo prompt não afirma nada sobre o editor de linha"
        );
        pool.kill(aberto).unwrap();
        pool.kill(fechado).unwrap();
    }

    /// Critério novo: o religar NÃO repõe mais o modo prompt — quem repõe é o
    /// `SessionManager`, no marco de LOGIN, via [`PtyPool::set_prompt_mode`].
    ///
    /// Armadilha que mudou o critério: todo religar nasce cru, e a fase crua
    /// vem ANTES do login — banner do ssh, chave do host, pedido de senha. Com
    /// o modo prompt reposto já no spawn, o teclado pertence à linha de comando
    /// do TYBA, e num Host com senha o dono digitaria a senha numa caixa que a
    /// segura em vez de no prompt do `ssh`.
    #[test]
    fn religar_em_modo_de_controle_nao_repoe_o_modo_prompt() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        spawn(&pool, id, control(), fake_tmux());
        wait_for_screen(&pool, id, "pronto");
        pool.set_prompt_mode(id, true);
        pool.terminate(id).unwrap();

        spawn(&pool, id, control(), fake_tmux());

        assert_eq!(
            pool.prompt_mode(id),
            Some(false),
            "o modo prompt do religar volta no login, não no spawn"
        );
        assert!(
            !pool
                .line_editor_gate(id)
                .unwrap()
                .wait_open(Duration::from_millis(10)),
            "sem modo prompt reposto, o portão do editor de linha nasce fechado"
        );
        pool.kill(id).unwrap();
    }

    /// O mesmo critério pelo transporte cru: a sessão que volta COMUM também
    /// não herda a aparência integrada da anterior. Ali nasce shell novo, sem
    /// tmux nem hook, e um modo prompt herdado pintaria blocos de uma sessão
    /// que já não existe.
    #[test]
    fn religar_cru_nao_herda_o_modo_prompt_da_sessao_anterior() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        spawn(&pool, id, control(), fake_tmux());
        wait_for_screen(&pool, id, "pronto");
        pool.set_prompt_mode(id, true);
        pool.terminate(id).unwrap();

        let mut cru = CommandBuilder::new("/bin/sh");
        cru.arg("-c");
        cru.arg("printf 'comum\\r\\n'; sleep 0.3");
        spawn(&pool, id, Transport::Raw, cru);

        assert_eq!(pool.prompt_mode(id), Some(false));
        pool.kill(id).unwrap();
    }

    /// Quem responde consulta do terminal (DA, DSR, DECRQM) precisa saber por
    /// onde a sessão fala: em modo de controle o tmux remoto já responde
    /// sozinho E ainda encaminha a consulta crua ao cliente, então uma segunda
    /// resposta só pode voltar como `send-keys` — ou seja, vira digitação no
    /// pane. O front não tem como descobrir isso; o core anuncia.
    #[test]
    fn a_sessao_crua_anuncia_o_transporte_no_spawn() {
        let app = tauri::test::mock_app();
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let anuncios = escutar_transporte(app.handle(), id);

        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("printf 'cru\\r\\n'; sleep 0.3");
        spawn_em(app.handle(), &pool, id, Transport::Raw, cmd);

        assert_eq!(esperar_anuncios(&anuncios, 1), ["raw"]);
        pool.kill(id).unwrap();
    }

    /// A sessão integrada nasce crua — banner do ssh, pedido de senha — e só
    /// vira modo de controle no marco. O anúncio acompanha as duas fases.
    #[test]
    fn a_troca_de_protocolo_anuncia_o_modo_de_controle() {
        let app = tauri::test::mock_app();
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let anuncios = escutar_transporte(app.handle(), id);

        spawn_em(app.handle(), &pool, id, control(), fake_tmux());

        assert_eq!(esperar_anuncios(&anuncios, 2), ["raw", "tmux_control"]);
        pool.kill(id).unwrap();
    }
}

#[cfg(test)]
mod screen_tests {
    #[test]
    fn parser_rastreia_o_estado_de_bracketed_paste_do_programa() {
        let mut parser = vt100::Parser::new(24, 80, super::SCROLLBACK_LINES);
        assert!(!parser.screen().bracketed_paste());
        parser.process(b"\x1b[?2004h");
        assert!(parser.screen().bracketed_paste());
        parser.process(b"\x1b[?2004l");
        assert!(!parser.screen().bracketed_paste());
    }

    #[test]
    fn snapshot_preserves_visible_text() {
        let mut parser = vt100::Parser::new(24, 80, super::SCROLLBACK_LINES);
        parser.process(b"hello \x1b[31mred\x1b[0m world");
        let dump = parser.screen().contents_formatted();
        let text = String::from_utf8_lossy(&dump);
        assert!(text.contains("hello"));
        assert!(text.contains("red"));
        assert!(text.contains("world"));
    }
}

/// A tela alternativa atravessando o transporte de controle inteiro: protocolo
/// do tmux → retenção de OSC → máquina de captura → fila do webview.
///
/// O fluxo é o do `tmux -C` de verdade, gravado contra o VPS do dono em
/// 2026-09-18 com um cliente de controle puro (sem o app no meio) enquanto um
/// tmux ANINHADO subia e saía dentro da sessão integrada. Os marcadores `133`
/// são da integração local — o cliente da gravação rodava sem o rc do TYBA.
#[cfg(test)]
mod alt_screen_tests {
    use super::*;

    const COLS: u16 = 100;
    const ROWS: u16 = 38;

    /// O tmux aninhado entrando em tela alternativa. Repare no `\033[1;24r`:
    /// a região de rolagem que ele declara é a do tamanho que ELE conhece.
    const ENTRA_ALT: &str = "%output %0 \\033[?1049h\\033[?1h\\033=\\033[H\\033[J\\033[34h\\033[?25h\\033[?1000l\\033[?1002l\\033[?1003l\\033[?1006l\\033[?1005l\\033[?2004h\\033[m\\017\\033[34h\\033[?25h\\033[?1006l\\033[?1000l\\033[?1002l\\033[?1003l\\033[1;1H\\033[1;24r\\033[c\\033[>c\\033[>q\\033]10;?\\033\\134\\033]11;?\\033\\134\\033[1;1H\\033[?25l\\033[K\\015\\012\\033[K\\015\\012\\033[K\\015\\012\\033[K\\015\\012\\033[K\\015\\012\\033[K\\015\\012\\033[K\\015\\012\\033[K\\033[30m\\033[42m\\015\\012[1] 0:bash*                                         \"srv1084118\" 14:06 18-Sep-26\\033[m\\017\\033[34h\\033[?25h\\033[1;1H\n";

    /// A saída dele — `\033[1;24r` de novo e o `\033[?1049l` no fim.
    const SAI_ALT: &str = "%output %0 \\033[1;24r\\033[m\\017\\033[?1l\\033>\\033[H\\033[J\\033[34h\\033[?25h\\033[?1000l\\033[?1002l\\033[?1003l\\033[?1006l\\033[?1005l\\033[?2004l\\033[?7727l\\033[?1004l\\033[?1049l\n";

    /// O que o tmux imprime ao fechar, e o prompt do servidor logo atrás.
    const VOLTA_O_PROMPT: &str =
        "%output %0 [exited]\\015\\012\\033[?2004hroot@srv1084118:~# \\033]133;D;0\\007\\033]133;A\\007\n";

    /// O caminho de leitura de uma sessão integrada, do byte do socket até o
    /// que o webview desenha — o xterm.js do front modelado por um `vt100` do
    /// mesmo tamanho do pane.
    struct Pane {
        decoder: tmux_control::ControlDecoder,
        hold_back: holdback::HoldBack,
        state: ScreenState,
        machine: capture::CaptureMachine,
        webview: vt100::Parser,
    }

    impl Pane {
        fn new() -> Self {
            let mut state = ScreenState::new(ROWS, COLS);
            state.attach("janela");
            Self {
                decoder: tmux_control::ControlDecoder::new(),
                hold_back: holdback::HoldBack::new(),
                state,
                machine: capture::CaptureMachine::new("sessao".into()),
                webview: vt100::Parser::new(ROWS, COLS, 0),
            }
        }

        /// Uma leitura do PTY, exatamente como a thread leitora a trata.
        fn read(&mut self, bytes: &[u8]) {
            let mut decoded = Vec::new();
            for event in self.decoder.feed(bytes) {
                if let tmux_control::ControlEvent::Output(chunk) = event {
                    decoded.extend_from_slice(&chunk);
                }
            }
            if decoded.is_empty() {
                return;
            }
            let ready = self.hold_back.feed(&decoded);
            if ready.is_empty() {
                return;
            }
            ingest_chunk(&mut self.state, &mut self.machine, &ready, 0);
            if let Some(pending) = self.state.take_pending() {
                self.webview.process(&pending);
            }
        }

        /// O que o webview vê, linha a linha.
        fn linhas(&self) -> Vec<String> {
            self.webview
                .screen()
                .contents()
                .lines()
                .map(str::to_string)
                .collect()
        }
    }

    /// Sessão integrada com o modo prompt ligado, o dono no prompt do servidor
    /// e o `tmux` aninhado submetido — o estado de onde o defeito parte.
    fn no_tmux_aninhado() -> Pane {
        let mut pane = Pane::new();
        pane.read(b"%output %0 \\033]633;P;tyba-prompt=1\\007\\033]133;A\\007root@srv1084118:~# \\033]133;B\\007\n");
        pane.read(b"%output %0 tmux\\015\\012\n");
        pane.read(b"%output %0 \\033]633;E;dG11eA==\\007\\033]133;C\\007\n");
        pane.read(ENTRA_ALT.as_bytes());
        assert!(
            pane.webview.screen().alternate_screen(),
            "o aninhado subiu: o webview está em tela alternativa"
        );
        pane
    }

    /// O critério em jogo: o tmux do dono aninhado dentro da sessão integrada
    /// continua funcionando — sair dele devolve a tela normal ao webview.
    ///
    /// O `?1049l` e o `133;D` chegam na MESMA leitura de propósito: é o que o
    /// transporte de controle produz (uma leitura do socket carrega vários
    /// `%output`), e é onde o defeito mora.
    #[test]
    fn sair_do_tmux_aninhado_tira_o_webview_da_tela_alternativa() {
        let mut pane = no_tmux_aninhado();
        pane.read(format!("{SAI_ALT}{VOLTA_O_PROMPT}").as_bytes());
        assert!(
            !pane.webview.screen().alternate_screen(),
            "o webview ficou preso na tela alternativa: teclado do app, tela em branco"
        );
    }

    /// O mesmo, com a leitura partida NO MEIO da sequência de saída — o corte
    /// que uma leitura de socket produz naturalmente e que some em teste.
    #[test]
    fn a_saida_partida_no_meio_ainda_devolve_a_tela_normal() {
        let saida = SAI_ALT.as_bytes();
        let corte = saida.len() / 2;
        let mut pane = no_tmux_aninhado();
        pane.read(&saida[..corte]);
        pane.read(format!("{}{VOLTA_O_PROMPT}", &SAI_ALT[corte..]).as_bytes());
        assert!(
            !pane.webview.screen().alternate_screen(),
            "o payload partido não pode perder a volta da tela alternativa"
        );
    }

    /// Não basta o booleano virar: a região de rolagem que o aninhado deixou
    /// (`1;24` num pane de 38 linhas) tem de voltar a cobrir o pane inteiro,
    /// senão a saída seguinte rola dentro de uma janela de 24 linhas e as de
    /// baixo ficam congeladas.
    #[test]
    fn depois_da_saida_a_rolagem_cobre_o_pane_inteiro() {
        let mut pane = no_tmux_aninhado();
        pane.read(format!("{SAI_ALT}{VOLTA_O_PROMPT}").as_bytes());

        // Sem quebra de linha no fim: a última escrita tem de ficar na última
        // LINHA do pane, e uma quebra sobrando deixaria o cursor numa linha
        // vazia que o `contents()` apara.
        let ultima = ROWS + 1;
        let mut leitura = b"%output %0 ".to_vec();
        for i in 0..=ultima {
            leitura.extend_from_slice(format!("L{i}").as_bytes());
            if i < ultima {
                leitura.extend_from_slice(b"\\015\\012");
            }
        }
        leitura.push(b'\n');
        pane.read(&leitura);

        let linhas = pane.linhas();
        assert_eq!(
            linhas.last().map(String::as_str),
            Some(format!("L{ultima}").as_str()),
            "a última linha escrita fica na última linha do pane: {linhas:?}"
        );
        assert_eq!(
            linhas.len(),
            usize::from(ROWS),
            "o pane rolou inteiro, sem linhas congeladas fora da região: {linhas:?}"
        );
    }
}

#[cfg(all(test, unix))]
mod echo_tests {
    use portable_pty::{native_pty_system, PtySize};

    /// Lê o `ECHO` como `PtyPool::line_echo` lê, mas de um fd solto — o pool
    /// exige uma sessão inteira, e o que está sob teste é a leitura da flag.
    fn echo_of(fd: std::os::unix::io::RawFd) -> Option<bool> {
        let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
        if unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) } != 0 {
            return None;
        }
        let termios = unsafe { termios.assume_init() };
        Some(termios.c_lflag & libc::ECHO != 0)
    }

    fn set_echo(fd: std::os::unix::io::RawFd, on: bool) {
        let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
        assert_eq!(unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) }, 0);
        let mut termios = unsafe { termios.assume_init() };
        if on {
            termios.c_lflag |= libc::ECHO;
        } else {
            termios.c_lflag &= !libc::ECHO;
        }
        assert_eq!(unsafe { libc::tcsetattr(fd, libc::TCSANOW, &termios) }, 0);
    }

    /// O sinal que decide para onde vai a seta precisa acompanhar a troca de
    /// modo em tempo real: o `npm create` começa canônico (`Ok to proceed?`) e
    /// vira raw quando abre o menu, dentro do MESMO comando. Um valor lido uma
    /// vez no início mandaria a seta para o lado errado da metade em diante.
    #[test]
    fn line_echo_acompanha_o_modo_do_tty() {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let fd = pair.master.as_raw_fd().expect("master fd");

        // Um pty nasce canônico com eco — é o estado em que o shell espera
        // comando, e aquele em que a seta vira `^[[A` na saída.
        assert_eq!(echo_of(fd), Some(true), "pty novo nasce com eco");

        // Raw: quem lê tecla a tecla desliga o eco justamente para tratar as
        // setas por conta própria.
        set_echo(fd, false);
        assert_eq!(echo_of(fd), Some(false));

        set_echo(fd, true);
        assert_eq!(echo_of(fd), Some(true), "volta ao canônico ao fim");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::kill_process_group;
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    fn is_alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    fn wait_dead(pid: i32, within: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < within {
            if !is_alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        !is_alive(pid)
    }

    #[test]
    fn kills_entire_process_group() {
        let mut leader = unsafe {
            Command::new("sh")
                .arg("-c")
                .arg("sleep 60 & echo $$ $!; wait")
                .stdout(Stdio::piped())
                .pre_exec(|| {
                    libc::setsid();
                    Ok(())
                })
                .spawn()
                .expect("spawn leader")
        };

        let stdout = leader.stdout.take().expect("piped stdout");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read pids");

        let mut ids = line.split_whitespace();
        let leader_pid: i32 = ids.next().unwrap().parse().unwrap();
        let child_pid: i32 = ids.next().unwrap().parse().unwrap();

        assert!(is_alive(leader_pid));
        assert!(is_alive(child_pid));

        kill_process_group(leader_pid as u32).expect("kill group");

        assert!(
            wait_dead(child_pid, Duration::from_secs(2)),
            "child survived group kill"
        );

        let status = leader.wait().expect("reap leader");
        assert_eq!(
            status.signal(),
            Some(libc::SIGKILL),
            "leader not killed by SIGKILL"
        );
    }

    fn pooled_session(pool: &super::PtyPool) -> (i32, i32) {
        use portable_pty::native_pty_system;
        use std::sync::Arc;

        let pair = native_pty_system()
            .openpty(super::PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");

        let mut cmd = super::CommandBuilder::new("sh");
        cmd.arg("-c");
        cmd.arg(r#"(trap "" HUP; sleep 60) & echo $$ $!; wait"#);
        let child = pair.slave.spawn_command(cmd).expect("spawn in pty");
        drop(pair.slave);

        let reader = pair.master.try_clone_reader().expect("reader");
        let mut line = String::new();
        BufReader::new(reader).read_line(&mut line).expect("pids");
        let mut ids = line.split_whitespace();
        let leader_pid: i32 = ids.next().unwrap().parse().unwrap();
        let child_pid: i32 = ids.next().unwrap().parse().unwrap();

        let writer = pair.master.take_writer().expect("writer");
        let handle = super::PtyHandle {
            master: pair.master,
            writer: Arc::new(parking_lot::Mutex::new(writer)),
            leader_pid: child.process_id(),
            child,
            leader_start: None,
            screen: Arc::new(parking_lot::Mutex::new(super::ScreenState::new(24, 80))),
            size: (80, 24),
            // Sem thread emissora nesta fixture: ponta fraca sem dono, que
            // nunca sobe — é o que se quer aqui, porque o teste é de derrubar
            // árvore de processo, não de tela.
            nudge: std::sync::Weak::new(),
            transport: super::Transport::Raw,
            control: None,
            sweep_session: None,
            in_daemon: false,
            on_host: None,
            detach: Default::default(),
            reaped: Arc::default(),
            first_prompt: Default::default(),
        };
        pool.ptys.lock().insert(uuid::Uuid::new_v4(), handle);

        (leader_pid, child_pid)
    }

    /// Uma sessão no pool cujo líder roda `script` num `sh`. Mesma montagem
    /// do `pooled_session`, sem a leitura dos pids.
    fn pooled_script(pool: &super::PtyPool, script: &str) -> super::PtyId {
        use portable_pty::native_pty_system;
        use std::sync::Arc;

        let pair = native_pty_system()
            .openpty(super::PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let mut cmd = super::CommandBuilder::new("sh");
        cmd.arg("-c");
        cmd.arg(script);
        let child = pair.slave.spawn_command(cmd).expect("spawn in pty");
        drop(pair.slave);
        let writer = pair.master.take_writer().expect("writer");
        let id = uuid::Uuid::new_v4();
        let handle = super::PtyHandle {
            master: pair.master,
            writer: Arc::new(parking_lot::Mutex::new(writer)),
            leader_pid: child.process_id(),
            child,
            leader_start: None,
            screen: Arc::new(parking_lot::Mutex::new(super::ScreenState::new(24, 80))),
            size: (80, 24),
            nudge: std::sync::Weak::new(),
            transport: super::Transport::Raw,
            control: None,
            sweep_session: None,
            in_daemon: false,
            on_host: None,
            detach: Default::default(),
            reaped: Arc::default(),
            first_prompt: Default::default(),
        };
        pool.ptys.lock().insert(id, handle);
        id
    }

    /// D6 fatia 2: o líder de uma sessão do daemon é colhido LÁ, e o pid
    /// pode já ser de outro processo quando o app o lê. Sem o início lido no
    /// spawn, o pool não adota o do processo que está no pid agora: a pausa
    /// (SIGSTOP no grupo) nunca vai a um estranho.
    #[cfg(unix)]
    #[test]
    fn a_daemon_leader_without_its_start_is_never_adopted() {
        let pool = super::PtyPool::new();
        let local = pooled_script(&pool, "sleep 60");
        let remote = pooled_script(&pool, "sleep 60");
        pool.ptys.lock().get_mut(&remote).unwrap().in_daemon = true;

        assert!(
            pool.leader_pid(local).is_some(),
            "o local adota (o app colhe)"
        );
        assert_eq!(pool.leader_pid(remote), None);
        assert!(pool.pause_group(remote, true).is_err());
        pool.kill_all();
    }

    #[test]
    fn shell_at_prompt_sabe_quando_um_programa_tomou_o_terminal() {
        let pool = super::PtyPool::new();
        // Shell sozinho no terminal: é o grupo em primeiro plano.
        let idle = pooled_script(&pool, "sleep 60");
        // Sem OSC 133 nenhum, nem o shell parado serve: falha fechado.
        assert_eq!(pool.shell_at_prompt(idle), Some(false));
        // A integração disse "prompt pintado" (o que a máquina de captura
        // copia para a tela depois de cada chunk).
        pool.screen_of(idle).unwrap().lock().prompt_ready = true;
        // Com controle de job, o `sleep` ganha grupo próprio e o terminal —
        // é o `vim`/`less` aberto em cima do prompt.
        let busy = pooled_script(&pool, "set -m; sleep 60; sleep 60");
        // Mesmo com o prompt dado como pintado, o grupo em primeiro plano não é
        // o do shell.
        pool.screen_of(busy).unwrap().lock().prompt_ready = true;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while pool.shell_at_prompt(busy) != Some(false) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(pool.shell_at_prompt(idle), Some(true));
        assert_eq!(pool.shell_at_prompt(busy), Some(false));
        assert_eq!(pool.shell_at_prompt(super::PtyId::new_v4()), None);
        pool.kill_all();
    }

    #[test]
    fn foreground_group_e_o_shell_ate_um_job_tomar_o_terminal() {
        let pool = super::PtyPool::new();
        let idle = pooled_script(&pool, "sleep 60");
        assert_eq!(pool.foreground_group(idle), pool.leader_pid(idle));
        // Com controle de job, o `sleep` vira o grupo da frente: é o claude
        // digitado no shell.
        let busy = pooled_script(&pool, "set -m; sleep 60; sleep 60");
        let leader = pool.leader_pid(busy);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while pool.foreground_group(busy) == leader && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(pool.foreground_group(busy).is_some());
        assert_ne!(pool.foreground_group(busy), leader);
        assert_eq!(pool.foreground_group(super::PtyId::new_v4()), None);
        pool.kill_all();
    }

    #[test]
    fn shell_boot_guarda_o_shell_e_o_rc_do_spawn() {
        let pool = super::PtyPool::new();
        let (_leader, _child) = pooled_session(&pool);
        let id = *pool.ptys.lock().keys().next().expect("sessão no pool");
        assert_eq!(pool.shell_boot(id), None);
        let boot = super::ShellBoot {
            shell: "zsh".into(),
            rc: Some("~/.zshrc".into()),
            started_at_ms: 42,
        };
        pool.set_shell_boot(id, boot.clone());
        assert_eq!(pool.shell_boot(id), Some(boot));
        assert_eq!(pool.shell_boot(super::PtyId::new_v4()), None);
    }

    #[test]
    fn rc_label_mostra_o_rc_com_til_e_so_para_shell_integrado() {
        use super::ShellBoot;
        let home = Some("/Users/ana");
        assert_eq!(
            ShellBoot::rc_label("zsh", None, home).as_deref(),
            Some("~/.zshrc")
        );
        assert_eq!(
            ShellBoot::rc_label("zsh", Some("/Users/ana/.config/zsh/"), home).as_deref(),
            Some("~/.config/zsh/.zshrc")
        );
        // ZDOTDIR fora da home fica absoluto; prefixo parecido não vira `~`.
        assert_eq!(
            ShellBoot::rc_label("zsh", Some("/etc/zsh"), home).as_deref(),
            Some("/etc/zsh/.zshrc")
        );
        assert_eq!(
            ShellBoot::rc_label("zsh", Some("/Users/anabela"), home).as_deref(),
            Some("/Users/anabela/.zshrc")
        );
        assert_eq!(ShellBoot::rc_label("zsh", Some(""), None), None);
        assert_eq!(
            ShellBoot::rc_label("bash", None, home).as_deref(),
            Some("~/.bashrc")
        );
        assert_eq!(ShellBoot::rc_label("fish", None, home), None);
    }

    #[test]
    fn hook_expected_distingue_sem_pty_de_sem_hook() {
        // `false` sozinho é ambíguo, e é por isso que este campo existe: sem
        // ele a interface não separa um `zsh` que ainda está carregando o `rc`
        // de um `fish` que jamais vai reportar `633;P`.
        let pool = super::PtyPool::new();
        let (_leader, _child) = pooled_session(&pool);
        let id = *pool.ptys.lock().keys().next().expect("sessão no pool");

        // Nasce falso: quem sabe qual shell subiu é o SessionManager.
        assert_eq!(pool.hook_expected(id), Some(false));

        pool.set_hook_expected(id, true);
        assert_eq!(pool.hook_expected(id), Some(true));

        pool.set_hook_expected(id, false);
        assert_eq!(pool.hook_expected(id), Some(false));

        // Sessão que não existe é `None`, e não `Some(false)`: o comando de IPC
        // achata os dois em `false`, mas aqui a diferença tem de sobreviver.
        let ausente = super::PtyId::new_v4();
        assert_eq!(pool.hook_expected(ausente), None);

        pool.kill_all();
    }

    #[test]
    fn kill_all_takes_every_session_tree_down() {
        let pool = super::PtyPool::new();
        let (first_leader, first_child) = pooled_session(&pool);
        let (second_leader, second_child) = pooled_session(&pool);

        for pid in [first_leader, first_child, second_leader, second_child] {
            assert!(is_alive(pid), "session {pid} not alive before kill_all");
        }

        pool.kill_all();

        for pid in [first_child, second_child] {
            assert!(
                wait_dead(pid, Duration::from_secs(2)),
                "agent tree survived kill_all: {pid}"
            );
        }
        assert!(
            pool.ptys.lock().is_empty(),
            "pool kept handles after kill_all"
        );
    }

    /// "Encerrar todas as sessões" (D6): a árvore inteira de cada sessão
    /// morre, como no `kill_all`, mas as abas ficam (o handle segue no pool).
    #[test]
    fn terminate_all_takes_every_tree_down_and_keeps_the_tabs() {
        let pool = super::PtyPool::new();
        let (first_leader, first_child) = pooled_session(&pool);
        let (second_leader, second_child) = pooled_session(&pool);
        let (kept_leader, kept_child) = pooled_session(&pool);
        let kept = pool
            .ptys
            .lock()
            .iter()
            .find(|(_, h)| h.leader_pid == Some(kept_leader as u32))
            .map(|(id, _)| *id)
            .unwrap();

        let counted: std::collections::HashSet<_> =
            pool.ids().into_iter().filter(|id| *id != kept).collect();
        pool.terminate_these(&counted);

        // O filho que ignora o SIGHUP é a prova do grupo inteiro; o líder,
        // colhido como no `terminate`, não fica zumbi (gate do #490).
        for pid in [first_leader, first_child, second_leader, second_child] {
            assert!(
                wait_dead(pid, Duration::from_secs(2)),
                "a árvore sobreviveu ao terminate_all: {pid}"
            );
        }
        assert_eq!(pool.ptys.lock().len(), 3, "as abas sumiram");
        assert!(
            is_alive(kept_leader) && is_alive(kept_child),
            "a de fora da conta (SSH, ou aberta depois) fica"
        );
        pool.kill_all();
        assert!(wait_dead(kept_child, Duration::from_secs(2)));
    }
}

#[cfg(test)]
mod ephemeral_tests {
    use super::{capture, ActionSink, PtyId, PtyPool, PERSISTED};
    use crate::session::SessionKind;
    use base64::Engine;
    use portable_pty::CommandBuilder;
    use std::time::{Duration, Instant};
    use tauri::test::MockRuntime;

    fn sink(app: &tauri::AppHandle<MockRuntime>, persist: bool) -> ActionSink<MockRuntime> {
        ActionSink {
            app: app.clone(),
            session_id: PtyId::new_v4(),
            pane_cwd: std::sync::Arc::default(),
            command_event: "c".into(),
            cwd_event: "w".into(),
            prompt_mode_event: "p".into(),
            prompt_mode_memo: Default::default(),
            persist,
            first_prompt: Default::default(),
        }
    }

    /// Um comando que acaba (histórico + bloco) e um longo em voo
    /// (checkpoint), passados pela sessão como a thread emissora passa.
    fn store_writes(persist: bool) -> Vec<&'static str> {
        let app = tauri::test::mock_app();
        let sink = sink(app.handle(), persist);
        PERSISTED.with(|log| log.borrow_mut().clear());
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let chunk = format!(
            "\x1b]633;P;tyba-prompt=1\x07\
             \x1b]633;E;{}\x07\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07\x1b]133;A\x07\
             \x1b]633;E;{}\x07\x1b]133;C\x07TOKEN=sk-cru-no-checkpoint\r\n",
            b64("echo hi"),
            b64("sleep 60"),
        );
        let mut machine = capture::CaptureMachine::new("s".into());
        let actions = machine.on_chunk(chunk.as_bytes(), 2_000, false);
        sink.run(actions, 80, 24);
        sink.checkpoint(&machine, 80, 24);
        PERSISTED.with(|log| std::mem::take(&mut *log.borrow_mut()))
    }

    /// O `OSC 7` sai a cada prompt; quem segura a repetição é o `PaneCwd`.
    /// O mesmo prompt de novo não vira IPC (`session://cwd/<id>`) nem cutuca o
    /// `reconcile_repo_watchers` (que escuta o `EVENT_CWD_CHANGED`).
    #[test]
    fn o_osc7_repetido_nao_vira_ipc_nem_reconcile() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tauri::Listener;
        let app = tauri::test::mock_app();
        let sink = sink(app.handle(), false);
        let count = |event: &str| {
            let n = Arc::new(AtomicUsize::new(0));
            let seen = Arc::clone(&n);
            app.listen_any(event, move |_| {
                seen.fetch_add(1, Ordering::SeqCst);
            });
            n
        };
        let ipc = count("w");
        let reconcile = count(super::EVENT_CWD_CHANGED);
        let mut machine = capture::CaptureMachine::new("s".into());
        machine.on_chunk(b"\x1b]633;P;tyba-prompt=1\x07", 1_000, false);
        let mut prompt = |dir: &str, at: i64| {
            let osc7 = format!("\x1b]7;file://host{dir}\x07");
            let actions = machine.on_chunk(osc7.as_bytes(), at, false);
            assert!(actions.iter().any(|a| matches!(a, capture::Action::Cwd(_))));
            sink.run(actions, 80, 24);
            (ipc.load(Ordering::SeqCst), reconcile.load(Ordering::SeqCst))
        };
        assert_eq!(prompt("/repos/api", 2_000), (1, 1));
        assert_eq!(prompt("/repos/api", 3_000), (1, 1));
        assert_eq!(prompt("/repos/api", 4_000), (1, 1));
        assert_eq!(prompt("/repos/web", 5_000), (2, 2));
    }

    #[test]
    fn a_sessao_da_grade_grava_historico_bloco_e_checkpoint() {
        assert_eq!(store_writes(true), ["history", "block", "checkpoint"]);
    }

    /// O mesmo comando acabado (histórico + bloco) passado pela sessão da
    /// grade em cada modo do replay do D4.
    fn replay_writes(mode: super::Mode) -> Vec<&'static str> {
        let app = tauri::test::mock_app();
        let sink = sink(app.handle(), true);
        PERSISTED.with(|log| log.borrow_mut().clear());
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let chunk = format!(
            "\x1b]633;P;tyba-prompt=1\x07\
             \x1b]633;E;{}\x07\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07\x1b]133;A\x07",
            b64("echo hi"),
        );
        let mut machine = capture::CaptureMachine::new("s".into());
        let actions = machine.on_chunk(chunk.as_bytes(), 2_000, false);
        sink.run_as(actions, 80, 24, mode);
        PERSISTED.with(|log| std::mem::take(&mut *log.borrow_mut()))
    }

    #[test]
    fn o_replay_do_que_ja_foi_visto_nao_grava_de_novo() {
        assert_eq!(replay_writes(super::Mode::Seen), Vec::<&str>::new());
    }

    #[test]
    fn o_replay_do_que_veio_com_o_app_fechado_grava_o_bloco() {
        assert_eq!(replay_writes(super::Mode::Unseen), ["history", "block"]);
        assert_eq!(replay_writes(super::Mode::Live), ["history", "block"]);
    }

    #[test]
    fn a_sessao_efemera_nao_grava_nada_no_banco() {
        // Princípio #10 e a promessa do nó Terminal: o checkpoint são bytes
        // CRUS do PTY e o dreno do boot os vira bloco sem redação.
        assert_eq!(store_writes(false), Vec::<&str>::new());
    }

    /// O `set_ephemeral` abre a memória da sessão (blocos e histórico), e o
    /// comando que acaba na sessão efêmera vai ao histórico EM MEMÓRIA dela,
    /// redigido — é o que o ↑ da linha do TYBA lê no nó Terminal.
    #[test]
    fn a_sessao_efemera_guarda_o_historico_em_memoria() {
        let app = tauri::test::mock_app();
        let sink = sink(app.handle(), false);
        let id = sink.session_id.to_string();
        PtyPool::new().set_ephemeral(sink.session_id);
        assert_eq!(crate::blocks::LIVE.list(&id).map(|l| l.len()), Some(0));
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let chunk = format!(
            "\x1b]633;P;tyba-prompt=1\x07\
             \x1b]633;E;{}\x07\x1b]133;C\x07ok\r\n\x1b]133;D;0\x07\x1b]133;A\x07",
            b64("echo sk-abcdef1234567890ABCDEFghijkl"),
        );
        let mut machine = capture::CaptureMachine::new(id.clone());
        let actions = machine.on_chunk(chunk.as_bytes(), 2_000, false);
        sink.run(actions, 80, 24);
        let got = crate::history::LIVE.list(&id).expect("sessão aberta");
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].command, "echo [REDACTED]");
        crate::history::LIVE.close(&id);
        crate::blocks::LIVE.close(&id);
    }

    #[cfg(unix)]
    fn alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// O job dos testes, com o início do processo: o pid sozinho pode voltar
    /// para outro processo da suíte, e um SIGKILL de limpeza num pid já
    /// reusado derrubaria o job de outro teste rodando em paralelo.
    #[cfg(unix)]
    #[derive(Clone, Copy, Debug)]
    pub(super) struct Job {
        pid: i32,
        start: Option<u64>,
    }

    #[cfg(unix)]
    impl Job {
        pub(super) fn of(pid: i32) -> Self {
            let start = crate::repo::process_start_time(pid as u32);
            Job { pid, start }
        }

        /// Vivo E o mesmo processo. Zumbi conta como morto.
        pub(super) fn alive(&self) -> bool {
            let now = crate::repo::process_start_time(self.pid as u32);
            alive(self.pid) && now.is_some() && now == self.start
        }

        /// Limpeza: só mata se ainda é o mesmo processo.
        pub(super) fn reap(&self) {
            if self.alive() {
                unsafe { libc::kill(self.pid, libc::SIGKILL) };
            }
        }

        pub(super) fn wait_dead(&self, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if !self.alive() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        }
    }

    /// Um shell com controle de job (`set -m`, como todo shell interativo) e
    /// um `sleep` em segundo plano — no grupo PRÓPRIO dele, que é o que fazia
    /// o job escapar do `killpg` do líder. Devolve o pid do `sleep`.
    #[cfg(unix)]
    fn shell_with_background_job(pool: &PtyPool, id: PtyId, ephemeral: bool) -> Job {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("job.pid");
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(format!(
            "set -m; sleep 300 & echo $! > '{}'; wait",
            pid_file.display()
        ));
        if ephemeral {
            pool.set_ephemeral(id);
        }
        let app = tauri::test::mock_app();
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
        let deadline = Instant::now() + Duration::from_secs(5);
        let job = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "o job nunca subiu");
            std::thread::sleep(Duration::from_millis(20));
        };
        let leader = pool.leader_pid(id).expect("líder vivo") as i32;
        assert_ne!(
            unsafe { libc::getpgid(job) },
            unsafe { libc::getpgid(leader) },
            "o job precisa de grupo próprio para o teste medir alguma coisa"
        );
        Job::of(job)
    }

    #[cfg(unix)]
    #[test]
    fn fechar_a_sessao_efemera_mata_os_jobs_do_shell() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let job = shell_with_background_job(&pool, id, true);

        pool.kill(id).expect("kill");

        let died = job.wait_dead(Duration::from_secs(3));
        job.reap();
        assert!(
            died,
            "o job em segundo plano sobreviveu ao fechar do nó: {job:?}"
        );
    }

    /// A aba da grade não passa pelo caminho novo: o job com grupo próprio
    /// segue sobrevivendo ao fechar (decisão de produto à parte).
    #[cfg(unix)]
    #[test]
    fn a_sessao_da_grade_segue_com_o_killpg_do_lider() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let job = shell_with_background_job(&pool, id, false);
        assert!(pool.ptys.lock()[&id].sweep_session.is_none());

        pool.kill(id).expect("kill");
        std::thread::sleep(Duration::from_millis(300));
        let survived = job.alive();
        job.reap();

        assert!(survived, "a grade mudou de comportamento");
    }

    /// Guarda de reuso no kill: depois de um `terminate` o líder já foi
    /// colhido e o pid dele pode ser de outro processo. O kill seguinte não
    /// varre a sessão nem dá `killpg` naquele número.
    #[cfg(unix)]
    #[test]
    fn kill_depois_de_terminate_nao_varre_o_pid_colhido() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let job = shell_with_background_job(&pool, id, true);

        pool.terminate(id).expect("terminate");
        assert!(*pool.ptys.lock()[&id].reaped.lock(), "terminate colhe");
        pool.kill(id).expect("kill");
        std::thread::sleep(Duration::from_millis(300));
        let survived = job.alive();
        job.reap();

        assert!(survived, "o kill varreu um SID cujo líder já foi colhido");
    }

    /// Que sessão o teste abre: a da grade, a efêmera de um nó Processo ou
    /// Agente, ou a do nó Terminal (efêmera e com varredura no `exit`).
    #[cfg(unix)]
    #[derive(Clone, Copy)]
    enum Node {
        Grid,
        Process,
        Terminal,
    }

    /// O shell que dá `exit` com um job de fundo vivo (o bug do nó Terminal):
    /// devolve o job e o SID depois que o `on_exit` da sessão rodou.
    #[cfg(unix)]
    fn shell_exits_leaving_a_job(pool: &PtyPool, id: PtyId, node: Node, job: &str) -> (Job, u32) {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("job.pid");
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(format!(
            "set -m; {job} & echo $! > '{}'; exit 0",
            pid_file.display()
        ));
        if matches!(node, Node::Process | Node::Terminal) {
            pool.set_ephemeral(id);
        }
        if matches!(node, Node::Terminal) {
            pool.set_sweep_on_exit(id);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let app = tauri::test::mock_app();
        pool.spawn(
            app.handle().clone(),
            id,
            cmd,
            None,
            None,
            80,
            24,
            &SessionKind::Shell,
            Box::new(move || {
                let _ = tx.send(());
            }),
        )
        .expect("spawn");
        let sid = pool.ptys.lock()[&id].leader_pid.expect("líder") as i32;
        let sid = unsafe { libc::getsid(sid) };
        rx.recv_timeout(Duration::from_secs(10))
            .expect("o shell saiu e o on_exit nunca rodou");
        let pid = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .expect("o job nunca subiu");
        (Job::of(pid), sid as u32)
    }

    #[cfg(unix)]
    #[test]
    fn exit_no_no_terminal_mata_os_jobs_do_shell() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let (job, sid) = shell_exits_leaving_a_job(&pool, id, Node::Terminal, "sleep 300");

        let died = job.wait_dead(Duration::from_secs(3));
        job.reap();
        let _ = pool.kill(id);

        assert!(died, "o job sobreviveu ao exit do nó Terminal: {job:?}");
        assert!(
            super::session_kill::pids_in_session(sid).is_empty(),
            "sobrou processo na sessão {sid}"
        );
    }

    /// Escopo: só o nó Terminal varre no `exit`. O nó Processo (efêmero
    /// também) cujo script sobe um servidor com `nohup … &` e sai deixa o
    /// servidor de pé — o Navegador ligado nele precisa da porta viva.
    #[cfg(unix)]
    #[test]
    fn exit_no_no_processo_deixa_o_nohup_vivo() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let (job, _) = shell_exits_leaving_a_job(
            &pool,
            id,
            Node::Process,
            "nohup sleep 300 >/dev/null 2>&1 </dev/null",
        );
        std::thread::sleep(Duration::from_millis(300));
        let survived = job.alive();
        job.reap();
        let _ = pool.kill(id);

        assert!(survived, "o exit do nó Processo derrubou o nohup");
    }

    /// A aba da grade fica como terminal comum: o job que o shell não
    /// derrubou no `exit` segue vivo (decisão de produto à parte).
    #[cfg(unix)]
    #[test]
    fn exit_na_aba_da_grade_deixa_o_job_vivo() {
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let (job, _) = shell_exits_leaving_a_job(
            &pool,
            id,
            Node::Grid,
            "sleep 300 >/dev/null 2>&1 </dev/null",
        );
        std::thread::sleep(Duration::from_millis(300));
        let survived = job.alive();
        job.reap();
        let _ = pool.kill(id);

        assert!(survived, "a grade mudou de comportamento no exit");
    }

    /// A guarda contra SID reusado: só um filho que já saiu e AINDA não foi
    /// colhido segura o número. Colhido, processo alheio ou vivo: não varre.
    #[cfg(unix)]
    #[test]
    fn so_varre_lider_morto_e_ainda_nao_colhido() {
        use super::session_kill::{leader_state, Leader};
        let leader_exited_unreaped = |pid: u32| leader_state(pid) == Leader::ExitedUnreaped;
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("300")
            .spawn()
            .expect("spawn");
        let pid = child.id();
        assert_eq!(leader_state(pid), Leader::Running);
        child.kill().expect("kill");
        let deadline = Instant::now() + Duration::from_secs(3);
        while !leader_exited_unreaped(pid) {
            assert!(Instant::now() < deadline, "o zumbi nunca apareceu");
            std::thread::sleep(Duration::from_millis(10));
        }
        child.wait().expect("reap");
        assert_eq!(
            leader_state(pid),
            Leader::Gone,
            "colhido não segura o número"
        );
        assert_eq!(leader_state(1), Leader::Gone, "processo alheio");
        assert_eq!(leader_state(std::process::id()), Leader::Gone, "o app");
    }

    /// O flake do `exit_no_no_terminal_mata_os_jobs_do_shell`: o shell saiu
    /// antes do `spawn` ler o SID dele. Zumbi não colhido segue dando o SID
    /// (no macOS o `getsid` dele falha), senão o `exit` não varre nada.
    #[cfg(unix)]
    #[test]
    fn lider_que_ja_saiu_ainda_da_o_sid() {
        use super::session_kill::{leader_state, session_of_leader, Leader};
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize::default())
            .expect("openpty");
        let mut child = pair
            .slave
            .spawn_command(CommandBuilder::new("/usr/bin/true"))
            .expect("spawn");
        let pid = child.process_id().expect("pid");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while leader_state(pid) != Leader::ExitedUnreaped {
            assert!(std::time::Instant::now() < deadline, "o líder não saiu");
            std::thread::sleep(Duration::from_millis(10));
        }
        let sid = session_of_leader(pid);
        let _ = child.wait();

        assert_eq!(sid, Some(pid));
    }

    #[cfg(unix)]
    #[test]
    fn nunca_varre_a_sessao_do_proprio_app() {
        let own_pid = std::process::id();
        assert_eq!(super::session_kill::session_of_leader(own_pid), None);
        // Se a guarda falhar, o processo de teste se mata e a suíte acusa.
        let own_sid = unsafe { libc::getsid(0) } as u32;
        super::session_kill::kill_session(own_sid);
        super::session_kill::kill_session(1);
        super::session_kill::kill_session(0);
    }
}

/// D2: a sessão da grade nasce no daemon e o resto do pool não percebe —
/// tela, `line_echo`, grupo em primeiro plano e kill do grupo inteiro.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod daemon_pool_tests {
    use super::*;

    struct Daemon {
        dir: std::path::PathBuf,
        client: Arc<crate::daemon::client::DaemonClient>,
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn daemon() -> Daemon {
        // Pasta curta: socket unix tem teto de ~104 bytes no caminho.
        let dir =
            std::env::temp_dir().join(format!("tdp-{}", &Uuid::new_v4().simple().to_string()[..8]));
        let socket = dir.join("daemon.sock");
        let published = crate::daemon::endpoint::publish(&socket).expect("publica");
        let server = crate::daemon::server::Server::new(Arc::new(crate::daemon::host::Host::new()));
        std::thread::spawn(move || server.serve(&published.listener));
        let client = crate::daemon::client::DaemonClient::connect(&socket).expect("conecta");
        Daemon { dir, client }
    }

    fn wait_screen(pool: &PtyPool, id: PtyId, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let lines = pool.screen_lines(id, 24).unwrap_or_default().join("\n");
            if lines.contains(what) {
                return;
            }
            assert!(Instant::now() < deadline, "sem {what:?} na tela: {lines:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// O que o daemon tem na tabela agora, por uma conexão nova.
    fn table(daemon: &Daemon) -> Vec<crate::daemon::protocol::PtyInfo> {
        crate::daemon::client::DaemonClient::connect(&daemon.dir.join("daemon.sock"))
            .expect("conecta")
            .list()
            .expect("lista")
    }

    fn grid_shell(
        pool: &PtyPool,
        app: &tauri::App<tauri::test::MockRuntime>,
        script: &str,
    ) -> (PtyId, std::sync::mpsc::Receiver<()>) {
        let id = PtyId::new_v4();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(script);
        let (exited, exit_seen) = std::sync::mpsc::channel();
        pool.spawn(
            app.handle().clone(),
            id,
            cmd,
            None,
            None,
            80,
            24,
            &SessionKind::Shell,
            Box::new(move || {
                let _ = exited.send(());
            }),
        )
        .expect("spawn");
        (id, exit_seen)
    }

    /// O shell reserva mora no daemon, que sobrevive ao app: entregue, é uma
    /// sessão como as outras; se a ponta de escrita do core some antes, sai
    /// sozinho pelo EOF do FIFO, mesmo com um job do rc em segundo plano.
    #[test]
    fn a_warm_reserve_in_the_daemon_is_handed_over_or_dies_with_the_core() {
        use crate::session::warm::Reserve;
        if std::process::Command::new("zsh")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let app = tauri::test::mock_app();
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let _jobs = crate::session::warm::tests::KillJobs(home.join("jobs"));
        let zdot = home.join("zdot");
        crate::session::create_private_dir(&zdot).unwrap();
        crate::session::write_zsh_integration_in(&zdot).unwrap();
        std::fs::write(
            home.join(".zshrc"),
            "PS1='%# '\nsleep 60 &\nprint $! >> ~/jobs\n",
        )
        .unwrap();
        std::fs::write(home.join(".zlogin"), "print -r -- \"em $PWD\"\n").unwrap();
        let reserve = || {
            let mut cmd = CommandBuilder::new("zsh");
            cmd.arg("-l");
            cmd.cwd(&home);
            cmd.env_clear();
            cmd.env("PATH", "/usr/bin:/bin");
            cmd.env("HOME", &home);
            cmd.env("ZDOTDIR", &zdot);
            cmd.env("TYBA_USER_ZDOTDIR", &home);
            let id = PtyId::new_v4();
            let app = app.handle().clone();
            Reserve::spawn(app, &pool, id, cmd, &home, &home, (200, 24)).expect("sobe")
        };

        let handed = reserve();
        let id = handed.id;
        assert!(pool.in_daemon(id));
        let deadline = Instant::now() + Duration::from_secs(20);
        while !handed.reached() {
            assert!(Instant::now() < deadline, "não chegou ao FIFO");
            std::thread::sleep(Duration::from_millis(5));
        }
        let listed = |id| table(&daemon).iter().any(|p| p.id == id);
        assert!(!listed(id), "outro aparelho não vê a reserva");
        // A ordem da entrega de verdade: o nome, depois a pasta.
        pool.relabel(id, Some("api".into())).unwrap();
        assert!(listed(id), "com nome, é uma sessão como as outras");
        assert!(handed.release(&zdot).is_ok());
        wait_screen(&pool, id, &format!("em {}", zdot.display()));
        pool.kill(id).unwrap();

        let orphan = reserve();
        let id = orphan.id;
        let pid = pool.leader_pid(id).expect("pid do daemon local") as libc::pid_t;
        drop(orphan);
        let deadline = Instant::now() + Duration::from_secs(20);
        // SAFETY: sinal 0 só confere.
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(Instant::now() < deadline, "a reserva ficou órfã");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!listed(id), "morta, segue fora da lista");
        pool.kill_all();
    }

    /// Gate do bloco 6: todo PTY da grade no daemon leva o token do pane como
    /// `meta` — o boot só mata como órfão o PTY sem dono que tem `meta` (o
    /// sem `meta` é de um TYBA de outra máquina). Vale também para o spawn
    /// com o env inteiro na mão (`env: Some`).
    #[test]
    fn every_grid_pty_in_the_daemon_carries_the_pane_token() {
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let app = tauri::test::mock_app();
        let env = HashMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]);
        let ids = [PtyId::new_v4(), PtyId::new_v4()];
        for (id, env) in [(ids[0], None), (ids[1], Some(&env))] {
            let mut cmd = CommandBuilder::new("/bin/sh");
            cmd.args(["-c", "sleep 300"]);
            cmd.env(PANE_TOKEN_ENV, "token-sintetico");
            pool.spawn(
                app.handle().clone(),
                id,
                cmd,
                env,
                None,
                80,
                24,
                &SessionKind::Shell,
                Box::new(|| {}),
            )
            .expect("spawn");
        }
        let listed = table(&daemon);
        for id in ids {
            let info = listed.iter().find(|p| p.id == id).expect("no daemon");
            assert!(info.meta.is_some(), "PTY da grade sem meta");
            let _ = pool.kill(id);
        }
    }

    /// Decisão 13 do R2: o nome posto com `set_label` vai no spawn ao daemon
    /// e é consumido por ele (o mapa esvazia); o `relabel` troca depois.
    #[test]
    fn the_label_goes_with_the_spawn_to_the_daemon_once() {
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let app = tauri::test::mock_app();
        let id = PtyId::new_v4();
        pool.set_label(id, "api · dev".into());
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "sleep 300"]);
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
        let (other, _) = grid_shell(&pool, &app, "sleep 300");
        let label = |id| {
            table(&daemon)
                .into_iter()
                .find(|p| p.id == id)
                .and_then(|p| p.label)
        };
        assert_eq!(label(id).as_deref(), Some("api · dev"));
        assert_eq!(label(other), None);
        assert!(pool.labels.lock().is_empty(), "consumido pelo spawn");
        // v7: o nome da aba mudou (pasta, renomear) e o daemon acompanha.
        pool.relabel(other, Some("tyba-terminal".into())).unwrap();
        assert_eq!(label(other).as_deref(), Some("tyba-terminal"));
        for id in [id, other] {
            daemon.client.kill(id).expect("mata");
        }
    }

    /// D6 (gate do #488): a aba da grade cujo processo saiu com o app aberto
    /// (o `/exit` do agente, a aba ainda aberta) sai da tabela do daemon no
    /// ⌘Q, em vez de ficar lá para sempre — senão o daemon nunca fica sem
    /// PTY e nunca sai sozinho. A aba viva só desliga, como antes.
    #[test]
    fn a_grid_tab_that_exited_leaves_the_daemon_table_on_cmd_q() {
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let app = tauri::test::mock_app();
        let (gone, exit_seen) = grid_shell(&pool, &app, "exit 0");
        let (alive, _) = grid_shell(&pool, &app, "sleep 300");
        exit_seen
            .recv_timeout(Duration::from_secs(10))
            .expect("a aba saiu");
        assert!(
            table(&daemon).iter().any(|p| p.id == gone),
            "a que saiu segue na tabela até o ⌘Q"
        );

        pool.detach_daemon(Duration::from_millis(500));

        let left: Vec<PtyId> = table(&daemon).iter().map(|p| p.id).collect();
        assert_eq!(left, vec![alive], "a que saiu não pode segurar o daemon");
        daemon.client.kill(alive).expect("mata a viva");
        assert!(table(&daemon).is_empty(), "sem PTY: o daemon pode sair");
    }

    /// D6: o "Encerrar todas as sessões" também tira da tabela do daemon a
    /// aba da grade que já tinha saído com o app aberto (o kill dela vai ao
    /// daemon, que esquece a entrada), além de matar a viva.
    #[test]
    fn terminate_all_also_clears_the_grid_tab_that_already_exited() {
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let app = tauri::test::mock_app();
        let (_, exit_seen) = grid_shell(&pool, &app, "exit 0");
        let (_, alive_exit) = grid_shell(&pool, &app, "sleep 300");
        exit_seen
            .recv_timeout(Duration::from_secs(10))
            .expect("a aba saiu");
        assert_eq!(table(&daemon).len(), 2);

        pool.terminate_these(&pool.ids());

        alive_exit
            .recv_timeout(Duration::from_secs(10))
            .expect("a viva morreu");
        assert!(table(&daemon).is_empty(), "sem PTY: o daemon pode sair");
        assert_eq!(pool.ptys.lock().len(), 2, "as abas ficam");
    }

    /// D6 (gate do #488): o shell da grade que sai com o app fechado fica na
    /// tabela como `exited`; o boot não o religa (aba morta) e o tira de lá.
    #[test]
    fn the_boot_clears_a_grid_tab_that_exited_with_the_app_closed() {
        let daemon = daemon();
        let go = daemon.dir.join("go");
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let app = tauri::test::mock_app();
        let (id, _) = grid_shell(
            &pool,
            &app,
            &format!("while [ ! -e '{}' ]; do sleep 0.05; done", go.display()),
        );
        pool.detach_daemon(Duration::from_millis(500));
        assert!(table(&daemon)
            .iter()
            .any(|p| p.id == id && p.exited.is_none()));

        // Com o app fechado, o shell sai.
        std::fs::write(&go, b"").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !table(&daemon)
            .iter()
            .any(|p| p.id == id && p.exited.is_some())
        {
            assert!(Instant::now() < deadline, "o shell não saiu");
            std::thread::sleep(Duration::from_millis(20));
        }

        // O boot: a aba é do banco, saiu, ninguém está ligado.
        let boot = PtyPool::new();
        boot.set_daemon(Arc::clone(&daemon.client));
        let sorted = crate::sort_boot_ptys(boot.daemon_list().expect("lista"), |s| s == id);
        assert!(sorted.grid.is_empty());
        crate::forget_gone_tabs(&boot, &sorted.grid_gone);
        assert!(table(&daemon).is_empty(), "sem PTY: o daemon pode sair");
    }

    #[test]
    fn a_sessao_da_grade_roda_no_daemon_sem_o_pool_perceber() {
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let id = PtyId::new_v4();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("printf 'pronto\\n'; read x; printf 'eco:%s\\n' \"$x\"; sleep 300 & sleep 300");
        let (exited, exit_seen) = std::sync::mpsc::channel();
        let app = tauri::test::mock_app();
        pool.spawn(
            app.handle().clone(),
            id,
            cmd,
            None,
            None,
            80,
            24,
            &SessionKind::Shell,
            Box::new(move || {
                let _ = exited.send(());
            }),
        )
        .expect("spawn");
        assert!(pool.ptys.lock()[&id].in_daemon, "nasceu no daemon");

        wait_screen(&pool, id, "pronto");
        let leader = pool.leader_pid(id).expect("líder vivo");
        assert_eq!(pool.foreground_group(id), Some(leader));
        assert_eq!(pool.line_echo(id), Some(true));

        pool.write(id, b"abc\n").expect("write");
        wait_screen(&pool, id, "eco:abc");
        pool.resize(id, 100, 30).expect("resize");

        let group = unsafe { libc::getpgid(leader as libc::pid_t) };
        pool.kill(id).expect("kill");
        let deadline = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::killpg(group, 0) } == 0 {
            assert!(Instant::now() < deadline, "o grupo {group} continua vivo");
            std::thread::sleep(Duration::from_millis(50));
        }
        exit_seen
            .recv_timeout(Duration::from_secs(5))
            .expect("o on_exit roda quando o daemon avisa a saída");
    }

    /// Desfazer fechamento: `hold` para a sessão inteira do pane (o shell e
    /// o job em grupo próprio, como o `claude` digitado), com o PTY no app e
    /// no daemon local; retomar solta; o kill de sempre derruba o parado.
    fn hold_stops_the_whole_session(daemon: Option<&Daemon>) {
        let pool = PtyPool::new();
        if let Some(daemon) = daemon {
            pool.set_daemon(Arc::clone(&daemon.client));
        }
        let id = PtyId::new_v4();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("set -m; sleep 300 & printf 'pronto\\n'; sleep 300");
        let app = tauri::test::mock_app();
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
        assert_eq!(pool.ptys.lock()[&id].in_daemon, daemon.is_some());
        // Só o do daemon local é guardado; o do app fecha como sempre.
        assert_eq!(pool.in_local_daemon(id), daemon.is_some());
        wait_screen(&pool, id, "pronto");
        let leader = pool.leader_pid(id).expect("líder vivo");
        let stat = |pid: libc::pid_t| {
            let out = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let all = |stopped: bool| {
            let pids = session_kill::pids_in_session(leader);
            pids.len() >= 3 && pids.iter().all(|p| stat(*p).starts_with('T') == stopped)
        };
        let until = |what: &str, ok: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !ok() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        until("o shell e os dois sleeps rodando", &|| all(false));

        pool.hold(id, true).expect("para");
        until("todos parados (T)", &|| all(true));
        pool.hold(id, false).expect("retoma");
        until("todos rodando de novo", &|| all(false));

        pool.hold(id, true).expect("para de novo");
        until("parados antes do kill", &|| all(true));
        let group = unsafe { libc::getpgid(leader as libc::pid_t) };
        pool.kill(id).expect("kill");
        until("o grupo do shell parado morre no kill", &|| unsafe {
            libc::killpg(group, 0) != 0
        });
    }

    /// Shell interativo de verdade com um job em primeiro plano (`sleep`,
    /// como o `claude` digitado): parar e retomar na ordem do `hold` deixa o
    /// job na frente do terminal, e o shell não anuncia "Stopped" nem
    /// "suspended" (ele nunca viu o job parar).
    #[test]
    fn hold_deixa_o_job_na_frente_sem_o_shell_anunciar_parada() {
        let shells: Vec<Vec<&str>> = [
            vec!["/bin/sh", "-i"],
            vec!["/bin/bash", "--norc", "--noprofile", "-i"],
            vec!["/bin/zsh", "-f", "-i"],
        ]
        .into_iter()
        .filter(|argv| std::path::Path::new(argv[0]).exists())
        .collect();
        assert!(!shells.is_empty());
        for argv in shells {
            let pool = PtyPool::new();
            let id = PtyId::new_v4();
            let mut cmd = CommandBuilder::new(argv[0]);
            cmd.args(&argv[1..]);
            let app = tauri::test::mock_app();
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
            pool.write(id, b"printf 'pron''to\\n'\n").unwrap();
            wait_screen(&pool, id, "pronto");
            let leader = pool.leader_pid(id).expect("líder vivo");
            pool.write(id, b"sleep 300\n").unwrap();
            let until = |what: &str, ok: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !ok() {
                    assert!(Instant::now() < deadline, "{}: {what}", argv[0]);
                    std::thread::sleep(Duration::from_millis(20));
                }
            };
            until("o sleep na frente", &|| {
                pool.foreground_group(id).is_some_and(|g| g != leader)
            });
            let job = pool.foreground_group(id).unwrap();
            let stopped = |want: bool| {
                session_kill::pids_in_session(leader).iter().all(|p| {
                    let out = std::process::Command::new("ps")
                        .args(["-o", "stat=", "-p", &p.to_string()])
                        .output()
                        .unwrap();
                    String::from_utf8_lossy(&out.stdout).trim().starts_with('T') == want
                })
            };

            pool.hold(id, true).expect("para");
            until("parados", &|| stopped(true));
            pool.hold(id, false).expect("retoma");
            until("rodando", &|| stopped(false));
            std::thread::sleep(Duration::from_millis(500));

            assert_eq!(
                pool.foreground_group(id),
                Some(job),
                "{}: o job segue na frente",
                argv[0]
            );
            let screen = pool.screen_lines(id, 24).unwrap_or_default().join("\n");
            let lower = screen.to_lowercase();
            assert!(
                !lower.contains("stopped") && !lower.contains("suspended"),
                "{}: o shell anunciou a parada: {screen:?}",
                argv[0]
            );
            pool.kill(id).expect("kill");
        }
    }

    #[test]
    fn hold_para_a_sessao_do_pane_no_app() {
        hold_stops_the_whole_session(None);
    }

    #[test]
    fn hold_para_a_sessao_do_pane_no_daemon_local() {
        let daemon = daemon();
        hold_stops_the_whole_session(Some(&daemon));
    }

    /// Um "daemon" que demora a responder o `spawn` além do teto do cliente
    /// e depois diz que criou. Devolve o id de cada `Kill` que receber.
    fn slow_daemon(socket: &std::path::Path, delay: Duration) -> std::sync::mpsc::Receiver<Uuid> {
        use crate::daemon::protocol::{read_frame, write_frame, Frame, Reply, Request};
        let published = crate::daemon::endpoint::publish(socket).expect("publica");
        let (killed, kills) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = published.listener.accept().unwrap();
            let mut input = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut out = stream;
            while let Ok(Some(frame)) = read_frame::<Request>(&mut input) {
                let reply = match frame.header {
                    Request::Hello { v } => Reply::HelloOk { v, pid: 1 },
                    Request::Spawn { seq, .. } => {
                        std::thread::sleep(delay);
                        Reply::Spawned { seq, pid: None }
                    }
                    Request::Kill { seq, id } => {
                        let _ = killed.send(id);
                        Reply::Ok { seq }
                    }
                    _ => continue,
                };
                let _ = write_frame(&mut out, &Frame::new(reply));
            }
            drop(published);
        });
        kills
    }

    #[test]
    fn um_spawn_que_responde_tarde_morre_no_daemon_e_nao_sobe_no_app() {
        let dir =
            std::env::temp_dir().join(format!("tdp-{}", &Uuid::new_v4().simple().to_string()[..8]));
        let socket = dir.join("daemon.sock");
        let kills = slow_daemon(&socket, Duration::from_millis(600));
        let client =
            crate::daemon::client::DaemonClient::connect_with(&socket, Duration::from_millis(150))
                .expect("conecta");
        let pool = PtyPool::new();
        pool.set_daemon(client);
        let id = PtyId::new_v4();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("sleep 30");
        let app = tauri::test::mock_app();
        let spawned = pool.spawn(
            app.handle().clone(),
            id,
            cmd,
            None,
            None,
            80,
            24,
            &SessionKind::Shell,
            Box::new(|| {}),
        );

        assert!(spawned.is_err(), "sem resposta a tempo, a sessão falha");
        assert!(!pool.is_alive(id), "e o mesmo comando não sobe no app");
        assert_eq!(
            kills.recv_timeout(Duration::from_secs(5)),
            Ok(id),
            "o PTY que nasceu tarde é morto no daemon"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// D4: um comando longo começa com o app aberto e o app sai (⌘Q). Devolve
    /// o id e o pid do líder, vivo no daemon. O comando só acaba (`fim`,
    /// `133;D`) depois de `gate` (um trecho de shell que espera), e roda
    /// `after` logo depois.
    fn command_then_cmd_q(daemon: &Daemon, gate: &str, after: &str) -> (PtyId, u32) {
        command_then_cmd_q_as(daemon, COMMAND, gate, after)
    }

    /// [`command_then_cmd_q`] com o comando que o shell anuncia.
    fn command_then_cmd_q_as(
        daemon: &Daemon,
        command: &str,
        gate: &str,
        after: &str,
    ) -> (PtyId, u32) {
        use tauri::Listener;
        let id = PtyId::new_v4();
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        // O shell integrado, à mão: prompt, o comando começa, escreve `meio`
        // e espera `gate` para acabar.
        let script = format!(
            "printf '\\033]633;P;tyba-prompt=1\\007antes\\n\\033]633;E;{}\\007\\033]133;C\\007'; \
             sleep 0.2; printf 'meio\\n'; {gate}; \
             printf 'fim\\n\\033]133;D;0\\007\\033]133;A\\007'; {after}; sleep 300",
            b64(command),
        );
        let (exited, exit_seen) = std::sync::mpsc::channel();
        let app = tauri::test::mock_app();
        let (running, running_seen) = std::sync::mpsc::channel::<()>();
        app.handle()
            .listen_any(format!("session://command/{id}"), move |event| {
                if event.payload().contains("\"running\":true") {
                    let _ = running.send(());
                }
            });
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(&script);
        pool.spawn(
            app.handle().clone(),
            id,
            cmd,
            None,
            None,
            80,
            24,
            &SessionKind::Shell,
            Box::new(move || {
                let _ = exited.send(());
            }),
        )
        .expect("spawn");
        // O cartão do comando limpa a tela do core no `133;C`: o que fica
        // nela é a saída do comando.
        running_seen
            .recv_timeout(Duration::from_secs(10))
            .expect("o comando começou com o app aberto");
        wait_screen(&pool, id, "meio");
        let leader = pool.leader_pid(id).expect("líder vivo");

        pool.detach_daemon(Duration::from_secs(5));
        assert!(!pool.is_alive(id), "a sessão saiu do pool");
        assert!(
            exit_seen.recv_timeout(Duration::from_millis(300)).is_err(),
            "desligar não é a sessão acabar"
        );
        assert_eq!(
            unsafe { libc::kill(leader as libc::pid_t, 0) },
            0,
            "o processo segue vivo"
        );
        pool.kill_all();
        assert_eq!(
            unsafe { libc::kill(leader as libc::pid_t, 0) },
            0,
            "e o kill_all não o alcança"
        );
        (id, leader)
    }

    /// O boot: outro app, outro cliente, outro pool. Devolve o pool e por onde
    /// chegam os estados de comando da sessão.
    fn boot(
        daemon: &Daemon,
        id: PtyId,
        started_at_ms: Option<i64>,
    ) -> (
        PtyPool,
        tauri::App<tauri::test::MockRuntime>,
        std::sync::mpsc::Receiver<String>,
    ) {
        boot_with(daemon, id, started_at_ms, ShellMemory::default())
    }

    /// [`boot`] com o que o banco guardou do shell da sessão.
    fn boot_with(
        daemon: &Daemon,
        id: PtyId,
        started_at_ms: Option<i64>,
        shell: ShellMemory,
    ) -> (
        PtyPool,
        tauri::App<tauri::test::MockRuntime>,
        std::sync::mpsc::Receiver<String>,
    ) {
        use tauri::Listener;
        let client = crate::daemon::client::DaemonClient::connect(&daemon.dir.join("daemon.sock"))
            .expect("conecta");
        let app = tauri::test::mock_app();
        let (states, state_seen) = std::sync::mpsc::channel::<String>();
        app.handle()
            .listen_any(format!("session://command/{id}"), move |event| {
                let _ = states.send(event.payload().to_string());
            });
        let pool = PtyPool::new();
        pool.set_daemon(client);
        let alive = pool.daemon_alive();
        let info = alive.iter().find(|p| p.id == id).expect("listado vivo");
        pool.reattach(
            app.handle().clone(),
            info,
            &SessionKind::Shell,
            started_at_ms,
            shell,
            Box::new(|| {}),
        )
        .expect("reattach");
        assert!(pool.ptys.lock()[&id].in_daemon);
        (pool, app, state_seen)
    }

    fn wait_command_end(states: &std::sync::mpsc::Receiver<String>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let payload = states
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("o bloco fecha");
            if payload.contains("\"running\":false") {
                return;
            }
        }
    }

    /// O comando dos testes do D4, como o shell o anuncia no `633;E`.
    const COMMAND: &str = "sleep 60; echo fim";

    /// O que a thread emissora gravou para a sessão `id`, esperando até
    /// aparecerem `kinds` (histórico, bloco, checkpoint).
    fn wait_persisted(id: PtyId, kinds: &[&str]) -> Vec<(&'static str, String, i64)> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let rows: Vec<_> = super::PERSISTED_ROWS
                .lock()
                .unwrap()
                .iter()
                .filter(|(session, ..)| *session == id.to_string())
                .map(|(_, kind, command, started)| (*kind, command.clone(), *started))
                .collect();
            if kinds
                .iter()
                .all(|k| rows.iter().any(|(kind, ..)| kind == k))
            {
                return rows;
            }
            assert!(Instant::now() < deadline, "sem {kinds:?}: {rows:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_file(path: &std::path::Path) {
        // Teto folgado: quem grava o arquivo é um `sh` de teste, e sob carga
        // os ~800 forks do transbordo do anel passavam de 10 s.
        let deadline = Instant::now() + Duration::from_secs(60);
        while !path.exists() {
            assert!(Instant::now() < deadline, "{path:?} não apareceu");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// O teste do plano: comando longo, ⌘Q, o comando acaba SOZINHO com o app
    /// fechado — ninguém inscrito no daemon, então o fim é `Unseen` no anel —,
    /// abrir: o mesmo id e processo, e o replay grava o bloco e o histórico.
    #[test]
    fn o_cmd_q_desliga_e_o_replay_fecha_o_bloco_que_acabou_com_o_app_fechado() {
        let daemon = daemon();
        let go = daemon.dir.join("go");
        let done = daemon.dir.join("done");
        let (id, leader) = command_then_cmd_q(
            &daemon,
            &format!("while [ ! -e '{}' ]; do sleep 0.05; done", go.display()),
            &format!(": > '{}'", done.display()),
        );

        // Com o app fechado (sem cliente nenhum no PTY), o comando acaba.
        std::fs::write(&go, b"").unwrap();
        wait_file(&done);
        // O daemon lê o `fim` do PTY para o anel logo depois.
        std::thread::sleep(Duration::from_millis(200));

        // O checkpoint do comando, gravado com o app aberto.
        const STARTED: i64 = 1_000;
        let (pool, _app, states) = boot(&daemon, id, Some(STARTED));
        assert_eq!(pool.leader_pid(id), Some(leader), "o mesmo processo");
        wait_command_end(&states);
        let rows = wait_persisted(id, &["checkpoint-clear", "history", "block"]);
        assert!(
            !rows.iter().any(|(k, ..)| *k == "checkpoint-drain"),
            "a captura retomou o comando: o replay refaz o bloco: {rows:?}"
        );
        let rows: Vec<_> = rows
            .into_iter()
            .filter(|(k, ..)| *k == "history" || *k == "block")
            .collect();
        // Começou antes do ⌘Q: a hora é a do checkpoint, não a do boot.
        assert!(
            rows.iter().all(|(_, _, started)| *started == STARTED),
            "{rows:?}"
        );
        for kind in ["history", "block"] {
            assert_eq!(
                rows.iter().filter(|(k, ..)| *k == kind).count(),
                1,
                "um {kind} só: {rows:?}"
            );
        }
        assert!(
            rows.iter().all(|(_, command, _)| command == COMMAND),
            "{rows:?}"
        );
        pool.kill(id).expect("kill");
    }

    /// O segredo de um snippet num comando que acaba com o app fechado: o
    /// boot é outro processo, que nunca viu o valor, e o replay grava bloco e
    /// histórico. Só a impressão da pasta de dados ([`crate::session::prints`])
    /// o redige — no comando e na saída que o ecoa (`curl -v`).
    #[test]
    fn o_replay_redige_o_segredo_de_snippet_que_o_app_anterior_rodou() {
        let _global = crate::session::prints::TEST_LOCK.lock();
        // Sintético, por partes.
        let token = format!("{}_{}", "tok_falso_replay", "7c1d9e2a4b6f");
        let command =
            format!("curl -v -H 'Authorization: Bearer {token}' https://api.exemplo.test/v1");
        let data = tempfile::tempdir().unwrap();
        // O app de antes roda o snippet: o segredo entra na redação.
        crate::session::prints::load(data.path());
        crate::session::prints::remember(&token);

        let daemon = daemon();
        let go = daemon.dir.join("go");
        let done = daemon.dir.join("done");
        let (id, _leader) = command_then_cmd_q_as(
            &daemon,
            &command,
            &format!(
                "printf '> Authorization: Bearer {token}\\n'; while [ ! -e '{}' ]; do sleep 0.05; done",
                go.display()
            ),
            &format!(": > '{}'", done.display()),
        );
        std::fs::write(&go, b"").unwrap();
        wait_file(&done);
        std::thread::sleep(Duration::from_millis(200));

        // Outro processo: a memória do app de antes sumiu. Uma pasta sem
        // impressões não redige nada…
        let other = tempfile::tempdir().unwrap();
        crate::session::prints::load(other.path());
        assert!(crate::session::redact::redact(&command).contains(&token));
        // …e a pasta de dados do app é o que o arranque carrega.
        crate::session::prints::load(data.path());

        let (pool, _app, states) = boot(&daemon, id, Some(1_000));
        wait_command_end(&states);
        let rows = wait_persisted(id, &["history", "block"]);
        for (kind, stored, _) in rows
            .iter()
            .filter(|(k, ..)| *k == "history" || *k == "block")
        {
            assert!(stored.contains(&token), "o comando cru chega ao persist");
            let disk = crate::session::redact::redact(stored);
            assert!(!disk.contains(&token), "{kind}: {disk}");
        }
        let output: Vec<_> = super::PERSISTED_OUTPUT
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, ..)| *s == id.to_string())
            .cloned()
            .collect();
        assert_eq!(output.len(), 1, "um bloco");
        let (_, bytes, cols, rows) = &output[0];
        let (lines, _) = crate::blocks::extract_lines(bytes, *cols, *rows);
        assert!(
            lines.iter().any(|l| l.text.contains(&token)),
            "a saída ecoa o segredo"
        );
        for line in crate::blocks::redact_lines(lines) {
            assert!(!line.text.contains(&token), "{}", line.text);
        }
        pool.kill(id).expect("kill");
    }

    /// Comando ainda rodando no boot: a tela volta do anel (`meio`, que o app
    /// anterior já tinha mostrado) e a sessão segue ao vivo no mesmo id.
    #[test]
    fn o_boot_religa_um_comando_em_curso_com_a_tela_do_anel() {
        let daemon = daemon();
        let (id, leader) = command_then_cmd_q(&daemon, "read x", ":");
        let (pool, _app, states) = boot(&daemon, id, None);
        wait_screen(&pool, id, "meio");
        assert_eq!(pool.leader_pid(id), Some(leader), "o mesmo processo");
        pool.write(id, b"\n").expect("write");
        wait_command_end(&states);
        pool.kill(id).expect("kill");
    }

    /// O `claude` deixado aberto no ⌘Q: o replay do anel anuncia o comando em
    /// curso no boot, antes de o front assinar o `session://command` — o
    /// evento se perde, e o pane voltava como shell ocioso, com a linha do
    /// TYBA ativa por cima do agente. O estado tem de poder ser CONSULTADO.
    #[test]
    fn o_comando_religado_no_boot_pode_ser_consultado_sem_o_evento() {
        let daemon = daemon();
        let (id, _leader) = command_then_cmd_q(&daemon, "read x", ":");
        let (pool, _app, _states) = boot(&daemon, id, None);
        wait_screen(&pool, id, "meio");
        let state = pool.command_state(id).expect("sessão viva");
        assert!(state.running, "{state:?}");
        assert_eq!(state.command.as_deref(), Some(COMMAND));
        assert!(!state.continuation);
        pool.kill(id).expect("kill");
    }

    /// O claude torto do religar: um TUI (sintético, à mão) que pinta a tela
    /// principal inteira num pane largo — réguas de largura cheia e texto
    /// depois da coluna 80 e da linha 24. O xterm de uma aba escondida ainda
    /// está nos 80×24 de fábrica quando a foto do `attach` chega: pintada ali,
    /// o `CUP`/`CUF` param na borda (tudo numa faixa de 80 colunas, o rodapé
    /// empilhado na linha 24) e o fit depois não conserta. Pintada na grade
    /// que o `attach` devolve, ela é a tela do core.
    #[test]
    fn a_foto_do_religar_so_fica_certa_na_grade_que_o_attach_devolve() {
        use tauri::Listener;
        const COLS: u16 = 160;
        const ROWS: u16 = 40;
        let daemon = daemon();
        let id = PtyId::new_v4();
        let rule = "─".repeat(usize::from(COLS));
        let script = format!(
            "printf '\\033[2J\\033[1;1Htitulo-sintetico\\033[36;1H{rule}\
             \\033[37;1H> rascunho\\033[37;120Hlado-direito\\033[38;1H{rule}\
             \\033[40;100Hrodape-sintetico\\033[37;12H'; sleep 300"
        );
        let app = tauri::test::mock_app();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(&script);
        pool.spawn(
            app.handle().clone(),
            id,
            cmd,
            None,
            None,
            COLS,
            ROWS,
            &SessionKind::Shell,
            Box::new(|| {}),
        )
        .expect("spawn");
        wait_screen(&pool, id, "rodape-sintetico");
        pool.detach_daemon(Duration::from_secs(5));

        let (pool, app, _states) = boot(&daemon, id, None);
        wait_screen(&pool, id, "rodape-sintetico");
        let core = pool.screen_lines(id, usize::from(ROWS)).expect("tela");

        let (photo_tx, photo_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        app.handle()
            .listen_any(format!("pty://output/{id}"), move |event| {
                let payload: serde_json::Value =
                    serde_json::from_str(event.payload()).expect("json");
                let data = payload["data"].as_str().expect("data");
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .expect("base64");
                let _ = photo_tx.send(bytes);
            });
        let grid = pool.attach(app.handle(), "main", id).expect("attach");
        assert_eq!(
            grid,
            PtyGrid {
                cols: COLS,
                rows: ROWS
            },
            "a grade da foto"
        );
        let photo = photo_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("a foto chega");

        let paint = |rows: u16, cols: u16| {
            let mut xterm = vt100::Parser::new(rows, cols, 0);
            xterm.process(&photo);
            xterm.screen_mut().set_size(ROWS, COLS);
            let mut lines: Vec<String> = xterm
                .screen()
                .rows(0, COLS)
                .map(|r| r.trim_end().to_string())
                .collect();
            while lines.last().is_some_and(|r| r.is_empty()) {
                lines.pop();
            }
            lines
        };
        assert_ne!(paint(24, 80), core, "nos 80×24 de fábrica a foto sai torta");
        assert_eq!(
            paint(grid.rows, grid.cols),
            core,
            "na grade devolvida, a tela"
        );
        pool.kill(id).expect("kill");
    }

    /// Comando que começou E acabou com o app fechado: a hora é a do boot
    /// (a do checkpoint é de outro comando, o que rodava no ⌘Q).
    #[test]
    fn o_comando_que_comecou_com_o_app_fechado_fica_com_a_hora_do_boot() {
        let daemon = daemon();
        let id = PtyId::new_v4();
        let go = daemon.dir.join("go");
        let done = daemon.dir.join("done");
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let script = format!(
            "printf '\\033]633;P;tyba-prompt=1\\007antes\\n'; \
             while [ ! -e '{}' ]; do sleep 0.05; done; \
             printf '\\033]633;E;{}\\007\\033]133;C\\007fim\\n\\033]133;D;0\\007\\033]133;A\\007'; \
             : > '{}'; sleep 300",
            go.display(),
            b64(COMMAND),
            done.display(),
        );
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(&script);
        let first = tauri::test::mock_app();
        pool.spawn(
            first.handle().clone(),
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
        wait_screen(&pool, id, "antes");
        pool.detach_daemon(Duration::from_secs(5));
        std::fs::write(&go, b"").unwrap();
        wait_file(&done);
        std::thread::sleep(Duration::from_millis(200));

        let before_boot = now_ms();
        let (pool, _app, states) = boot(&daemon, id, Some(1_000));
        wait_command_end(&states);
        let rows = wait_persisted(id, &["history", "block"]);
        assert!(
            rows.iter()
                .filter(|(k, ..)| *k == "history" || *k == "block")
                .all(|(_, _, started)| *started >= before_boot),
            "{rows:?}"
        );
        pool.kill(id).expect("kill");
    }

    /// A foto do `attach` leva os mesmos modos que a do fim do anel.
    #[test]
    fn a_foto_do_attach_leva_tela_alternativa_e_modos() {
        use tauri::Listener;
        let pool = PtyPool::new();
        let id = PtyId::new_v4();
        let app = tauri::test::mock_app();
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("printf '\\033[?1049h\\033[?1h\\033[?1000h\\033[?1006hvim-aberto'; sleep 300");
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
        wait_screen(&pool, id, "vim-aberto");
        let sent = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&sent);
        app.handle()
            .listen_any(format!("pty://output/{id}"), move |event| {
                let payload: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(payload["data"].as_str().unwrap())
                    .unwrap();
                sink.lock().extend(bytes);
            });
        pool.attach(app.handle(), "main", id).expect("attach");
        let sent = sent.lock().clone();
        for seq in [
            &b"\x1b[?1049h"[..],
            b"\x1b[?1h",
            b"\x1b[?1000h",
            b"\x1b[?1006h",
        ] {
            assert!(
                sent.windows(seq.len()).any(|w| w == seq),
                "sem {seq:?}: {:?}",
                String::from_utf8_lossy(&sent)
            );
        }
        pool.kill(id).expect("kill");
    }

    /// Achado da re-revisão do D4: com o app fechado o comando escreve mais
    /// que o anel, e o anel aparado chega sem o `133;C`. A captura não retoma
    /// o comando, o replay não refaz o bloco — e o checkpoint não pode sumir:
    /// vira o bloco "sem fim" do dreno, como numa sessão morta.
    #[test]
    fn o_anel_aparado_sem_o_comeco_do_comando_drena_o_checkpoint() {
        let daemon = daemon();
        let go = daemon.dir.join("go");
        let done = daemon.dir.join("done");
        let (id, _leader) = command_then_cmd_q(
            &daemon,
            &format!(
                "while [ ! -e '{}' ]; do sleep 0.05; done; \
                 awk 'BEGIN {{ for (i = 0; i < 60000; i++) printf \"saida %06d ..........\\n\", i }}'; \
                 : > '{}'; sleep 300",
                go.display(),
                done.display()
            ),
            ":",
        );
        std::fs::write(&go, b"").unwrap();
        wait_file(&done);
        std::thread::sleep(Duration::from_millis(300));

        let (pool, _app, _states) = boot(&daemon, id, Some(1_000));
        let rows = wait_persisted(id, &["checkpoint-drain"]);
        assert!(
            !rows.iter().any(|(k, ..)| *k == "checkpoint-clear"),
            "{rows:?}"
        );
        pool.kill(id).expect("kill");
    }

    /// O `tail -f` deixado aberto: com o app ABERTO o programa escreve mais que
    /// o anel, e no religar o anel aparado chega sem o `633;P` nem o `133;C`.
    /// A sessão voltava sem estado nenhum (nem modo prompt, nem comando), e o
    /// front a mostrava como shell abrindo, por cima do terminal funcionando.
    /// O job na frente do terminal diz que há comando em curso; nada diz que
    /// há shell subindo; e o fim do comando devolve a sessão ao ocioso.
    #[test]
    fn o_anel_aparado_religa_como_comando_em_curso_e_nunca_como_shell_abrindo() {
        let daemon = daemon();
        let go = daemon.dir.join("go");
        let done = daemon.dir.join("done");
        let job = daemon.dir.join("job.sh");
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        // O shell integrado, à mão, como um job do shell interativo: é o
        // grupo dele, e não o do líder, que fica na frente do terminal.
        std::fs::write(
            &job,
            format!(
                "printf '\\033]633;P;tyba-prompt=1\\007antes\\n\\033]633;E;{}\\007\\033]133;C\\007'\n\
                 awk 'BEGIN {{ for (i = 0; i < 60000; i++) printf \"saida %06d ..........\\n\", i }}'\n\
                 : > '{}'\n\
                 while [ ! -e '{}' ]; do sleep 0.05; done\n\
                 printf 'fim\\n\\033]133;D;0\\007\\033]133;A\\007'\n",
                b64(COMMAND),
                done.display(),
                go.display(),
            ),
        )
        .unwrap();
        let id = PtyId::new_v4();
        let first = tauri::test::mock_app();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-i");
        pool.spawn(
            first.handle().clone(),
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
        pool.write(id, format!("/bin/sh '{}'\n", job.display()).as_bytes())
            .expect("write");
        wait_file(&done);
        let leader = pool.leader_pid(id).expect("líder vivo");
        assert_ne!(pool.foreground_group(id), Some(leader), "o job na frente");
        pool.detach_daemon(Duration::from_secs(5));

        let (pool, _app, states) = boot(&daemon, id, None);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !pool.command_state(id).is_some_and(|c| c.running) {
            assert!(Instant::now() < deadline, "o comando em curso não voltou");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            pool.command_state(id),
            Some(SessionCommandPayload {
                running: true,
                ..Default::default()
            }),
            "sem texto nem hora: ficaram fora do anel"
        );
        assert_eq!(pool.prompt_mode(id), Some(false), "o `633;P` saiu do anel");
        assert!(pool.shell_boot(id).is_none(), "nenhum shell subindo");

        std::fs::write(&go, b"").unwrap();
        wait_command_end(&states);
        assert_eq!(
            pool.command_state(id),
            Some(SessionCommandPayload::default())
        );
        pool.kill(id).expect("kill");
    }

    /// Um `/bin/sh -i` no daemon que rodou `script` como job e foi desligado
    /// (⌘Q) quando `ready` apareceu. `in_front` diz quem tem de estar na frente
    /// do terminal no desligar: o job (`true`) ou o shell, de volta ao prompt.
    /// Devolve o id e o que o gravador de modo prompt recebeu.
    fn shell_job_then_cmd_q(
        daemon: &Daemon,
        script: &str,
        ready: &std::path::Path,
        in_front: bool,
    ) -> (PtyId, Vec<(PtyId, bool)>) {
        let job = daemon.dir.join("job.sh");
        std::fs::write(&job, script).unwrap();
        let id = PtyId::new_v4();
        let app = tauri::test::mock_app();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&recorded);
        pool.set_prompt_mode_recorder(Arc::new(move |id, on| {
            log.lock().push((id, on));
            true
        }));
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-i");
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
        pool.write(id, format!("/bin/sh '{}'\n", job.display()).as_bytes())
            .expect("write");
        wait_file(ready);
        let leader = pool.leader_pid(id).expect("líder vivo");
        let deadline = Instant::now() + Duration::from_secs(10);
        while (pool.foreground_group(id) != Some(leader)) != in_front {
            assert!(Instant::now() < deadline, "a frente do terminal não mudou");
            std::thread::sleep(Duration::from_millis(20));
        }
        // O daemon lê o resto do PTY para o anel logo depois.
        std::thread::sleep(Duration::from_millis(300));
        pool.detach_daemon(Duration::from_secs(5));
        let recorded = recorded.lock().clone();
        (id, recorded)
    }

    /// O job de [`shell_job_then_cmd_q`] que deixa o shell OCIOSO com o anel
    /// sem marcador: reporta o modo prompt duas vezes, como o hook a cada
    /// prompt, e escreve mais que o anel antes de devolver o terminal.
    fn idle_past_the_ring(done: &std::path::Path) -> String {
        format!(
            "printf '\\033]633;P;tyba-prompt=1\\007\\033]633;P;tyba-prompt=1\\007antes\\n'\n\
             awk 'BEGIN {{ for (i = 0; i < 60000; i++) printf \"fundo %06d ..........\\n\", i }}'\n\
             : > '{}'\n",
            done.display(),
        )
    }

    /// Caso (A): shell ocioso cujo anel perdeu o `633;P` (escreveram mais de
    /// 1 MiB depois do último prompt). O modo prompt guardado no banco volta,
    /// com o portão do editor de linha aberto — a linha do TYBA sabe que está
    /// no prompt e o primeiro Enter não espera o teto do portão.
    #[test]
    fn o_shell_ocioso_religado_sem_marcador_no_anel_recupera_o_modo_prompt() {
        let daemon = daemon();
        let done = daemon.dir.join("done");
        let (id, recorded) =
            shell_job_then_cmd_q(&daemon, &idle_past_the_ring(&done), &done, false);
        assert_eq!(
            recorded,
            [(id, true)],
            "o modo vai ao banco na troca, não a cada `633;P`"
        );

        let (pool, _app, _states) = boot_with(
            &daemon,
            id,
            None,
            ShellMemory {
                hook_expected: Some(true),
                prompt_mode: Some(true),
            },
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while pool.prompt_mode(id) != Some(true) {
            assert!(Instant::now() < deadline, "o modo prompt não voltou");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(pool.hook_expected(id), Some(true));
        assert!(
            pool.line_editor_gate(id)
                .expect("sessão viva")
                .wait_open(Duration::ZERO),
            "o editor de linha já tinha assumido o terminal antes do ⌘Q"
        );
        assert_eq!(
            pool.command_state(id),
            Some(SessionCommandPayload::default()),
            "shell ocioso: nenhum comando em curso"
        );
        pool.kill(id).expect("kill");
    }

    /// A sessão de antes de a memória do shell existir (nada no banco) religa
    /// como religava: sem modo prompt, portão fechado, sem pânico.
    #[test]
    fn o_shell_ocioso_religado_sem_memoria_fica_como_era() {
        let daemon = daemon();
        let done = daemon.dir.join("done");
        let (id, _) = shell_job_then_cmd_q(&daemon, &idle_past_the_ring(&done), &done, false);

        let (pool, _app, _states) = boot(&daemon, id, None);
        wait_screen(&pool, id, "fundo 059999");
        // O fim do anel é aplicado logo depois de a tela o mostrar.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(pool.prompt_mode(id), Some(false));
        assert_eq!(
            pool.hook_expected(id),
            Some(false),
            "quem palpita é a sessão"
        );
        assert!(!pool
            .line_editor_gate(id)
            .expect("sessão viva")
            .wait_open(Duration::ZERO));
        assert_eq!(
            pool.command_state(id),
            Some(SessionCommandPayload::default())
        );
        pool.kill(id).expect("kill");
    }

    /// Caso (B): shell que nasceu SEM o hook (fish, integração desligada) com
    /// um programa na frente no religar. O hook volta como o do spawn, e o
    /// comando em curso NÃO é anunciado: marcador nenhum o fecharia, e o
    /// "rodando" ficaria preso depois de o programa acabar.
    #[test]
    fn o_shell_sem_hook_religado_nao_prende_um_comando_em_curso() {
        let daemon = daemon();
        let go = daemon.dir.join("go");
        let done = daemon.dir.join("done");
        let script = format!(
            "awk 'BEGIN {{ for (i = 0; i < 60000; i++) printf \"saida %06d ..........\\n\", i }}'\n\
             : > '{}'\n\
             while [ ! -e '{}' ]; do sleep 0.05; done\n\
             printf 'acabou-o-programa\\n'\n",
            done.display(),
            go.display(),
        );
        let (id, recorded) = shell_job_then_cmd_q(&daemon, &script, &done, true);
        assert!(
            recorded.is_empty(),
            "sem hook, nada a guardar: {recorded:?}"
        );

        let (pool, _app, _states) = boot_with(
            &daemon,
            id,
            None,
            ShellMemory {
                hook_expected: Some(false),
                prompt_mode: None,
            },
        );
        wait_screen(&pool, id, "saida 059999");
        // O fim do anel é aplicado logo depois de a tela o mostrar.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(pool.hook_expected(id), Some(false));
        assert_eq!(
            pool.command_state(id),
            Some(SessionCommandPayload::default()),
            "nenhum comando anunciado no shell sem hook"
        );
        assert_eq!(pool.prompt_mode(id), Some(false));

        std::fs::write(&go, b"").unwrap();
        wait_screen(&pool, id, "acabou-o-programa");
        assert_eq!(
            pool.command_state(id),
            Some(SessionCommandPayload::default()),
            "e nada fica preso depois que o programa termina"
        );
        pool.kill(id).expect("kill");
    }

    /// Achado do gate do D4: a janela que anexa enquanto o anel ainda passa
    /// pela thread emissora não recebe byte cru dele — senão o xterm.js
    /// responderia ao `CSI 6n` do passado como se fosse digitação. O anel é
    /// grande de propósito, para o `attach` cair no meio do replay.
    #[test]
    fn a_janela_que_anexa_no_replay_nao_recebe_o_anel_cru() {
        use tauri::Listener;
        let daemon = daemon();
        let id = PtyId::new_v4();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(
            "awk 'BEGIN { for (i = 0; i < 20000; i++) printf \"linha %d\\033[6n\\007\\n\", i }'; \
             printf 'fim-do-anel\\n'; sleep 300",
        );
        let first = tauri::test::mock_app();
        pool.spawn(
            first.handle().clone(),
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
        wait_screen(&pool, id, "fim-do-anel");
        pool.detach_daemon(Duration::from_secs(5));

        let client = crate::daemon::client::DaemonClient::connect(&daemon.dir.join("daemon.sock"))
            .expect("conecta");
        let app = tauri::test::mock_app();
        let sent = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&sent);
        app.handle()
            .listen_any(format!("pty://output/{id}"), move |event| {
                let payload: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
                let data = payload["data"].as_str().unwrap();
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .unwrap();
                sink.lock().extend(bytes);
            });
        let boot = PtyPool::new();
        boot.set_daemon(client);
        let info = boot
            .daemon_alive()
            .into_iter()
            .find(|p| p.id == id)
            .expect("vivo");
        boot.reattach(
            app.handle().clone(),
            &info,
            &SessionKind::Shell,
            None,
            ShellMemory::default(),
            Box::new(|| {}),
        )
        .expect("reattach");
        boot.attach(app.handle(), "main", id).expect("attach");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = String::from_utf8_lossy(&sent.lock()).into_owned();
            if text.contains("fim-do-anel") {
                break;
            }
            assert!(Instant::now() < deadline, "a tela do anel não chegou");
            std::thread::sleep(Duration::from_millis(20));
        }
        // O que ainda estiver na fila sai em ~16 ms.
        std::thread::sleep(Duration::from_millis(300));
        let sent = sent.lock().clone();
        assert!(
            !sent.windows(4).any(|w| w == b"\x1b[6n"),
            "`CSI 6n` do anel chegou cru à janela"
        );
        boot.kill(id).expect("kill");
    }

    /// D5, fatia 2: a sessão do Orbit (`set_ephemeral`) com um job de fundo
    /// em grupo próprio (`set -m`), nascida no pool ligado ao daemon. Devolve
    /// o job; `exit` decide se o shell sai logo depois de subi-lo.
    fn orbit_shell_with_job(
        pool: &PtyPool,
        id: PtyId,
        dir: &std::path::Path,
        sweep_on_exit: bool,
        exit: bool,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> super::ephemeral_tests::Job {
        orbit_with_job(
            pool,
            id,
            dir,
            sweep_on_exit,
            exit,
            &SessionKind::Shell,
            on_exit,
        )
    }

    /// O nó de agente do Orbit (D5 fatia 3): o mesmo processo sintético, como
    /// sessão de agente.
    fn orbit_agent_with_job(
        pool: &PtyPool,
        id: PtyId,
        dir: &std::path::Path,
    ) -> super::ephemeral_tests::Job {
        let kind = SessionKind::Agent {
            runner: crate::session::AgentRunnerKind::ClaudeCode,
        };
        orbit_with_job(pool, id, dir, false, false, &kind, Box::new(|| {}))
    }

    fn orbit_with_job(
        pool: &PtyPool,
        id: PtyId,
        dir: &std::path::Path,
        sweep_on_exit: bool,
        exit: bool,
        kind: &SessionKind,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> super::ephemeral_tests::Job {
        let pid_file = dir.join(format!("{id}.pid"));
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        // Nó Processo que sai (gate da D5 fatia 2): o job solta o terminal,
        // como um `nohup … &`, e o EOF vem também no Linux.
        let job = if exit && !sweep_on_exit {
            "nohup sleep 300 >/dev/null 2>&1 </dev/null &"
        } else {
            "sleep 300 &"
        };
        cmd.arg(format!(
            "set -m; {job} echo $! > '{}'; {}",
            pid_file.display(),
            if exit { "exit 0" } else { "wait" }
        ));
        cmd.env_clear();
        cmd.env("PATH", "/usr/bin:/bin");
        pool.set_ephemeral(id);
        if sweep_on_exit {
            pool.set_sweep_on_exit(id);
        }
        let app = tauri::test::mock_app();
        pool.spawn(
            app.handle().clone(),
            id,
            cmd,
            None,
            None,
            80,
            24,
            kind,
            on_exit,
        )
        .expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(5);
        let pid = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "o job nunca subiu");
            std::thread::sleep(Duration::from_millis(20));
        };
        super::ephemeral_tests::Job::of(pid)
    }

    #[test]
    fn a_sessao_do_orbit_nasce_no_daemon_e_o_kill_leva_os_jobs_do_shell() {
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let id = PtyId::new_v4();
        let job = orbit_shell_with_job(&pool, id, &daemon.dir, false, false, Box::new(|| {}));
        {
            let ptys = pool.ptys.lock();
            assert!(ptys[&id].in_daemon, "nasceu no daemon");
            assert!(ptys[&id].sweep_session.is_none(), "quem varre é o daemon");
        }

        pool.kill(id).expect("kill");

        let died = job.wait_dead(Duration::from_secs(5));
        job.reap();
        assert!(died, "o job de fundo sobreviveu ao kill no daemon: {job:?}");
    }

    #[test]
    fn exit_do_no_terminal_no_daemon_mata_o_job_que_ficou() {
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let id = PtyId::new_v4();
        let (exited, exit_seen) = std::sync::mpsc::channel();
        let job = orbit_shell_with_job(
            &pool,
            id,
            &daemon.dir,
            true,
            true,
            Box::new(move || {
                let _ = exited.send(());
            }),
        );
        assert!(pool.ptys.lock()[&id].in_daemon, "nasceu no daemon");

        let died = job.wait_dead(Duration::from_secs(5));
        job.reap();
        assert!(died, "o job sobreviveu ao exit do nó Terminal: {job:?}");
        exit_seen
            .recv_timeout(Duration::from_secs(5))
            .expect("o on_exit roda quando o daemon avisa a saída");
    }

    /// Gate da D5 fatia 2: o script do nó Processo sai e deixa um `nohup`;
    /// o `exit` não varre, mas o ■/Fechar depois ainda tem de varrer.
    #[test]
    fn o_kill_depois_da_saida_do_no_processo_no_daemon_ainda_varre() {
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let id = PtyId::new_v4();
        let (exited, exit_seen) = std::sync::mpsc::channel();
        let job = orbit_shell_with_job(
            &pool,
            id,
            &daemon.dir,
            false,
            true,
            Box::new(move || {
                let _ = exited.send(());
            }),
        );
        exit_seen
            .recv_timeout(Duration::from_secs(5))
            .expect("o on_exit roda quando o daemon avisa a saída");
        assert!(job.alive(), "o exit do nó Processo não varre: {job:?}");

        pool.kill(id).expect("kill");

        let died = job.wait_dead(Duration::from_secs(5));
        job.reap();
        assert!(died, "o job sobreviveu ao kill depois da saída: {job:?}");
    }

    /// D5: o ⌘Q desliga as sessões do Orbit (agente e shell do nó
    /// Terminal/Processo) como a grade: seguem vivas no daemon, com os jobs,
    /// e o boot as religa ao nó. O diálogo as conta como "continua".
    #[test]
    fn o_cmd_q_desliga_as_sessoes_do_orbit_como_a_grade() {
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let shell = PtyId::new_v4();
        let shell_job =
            orbit_shell_with_job(&pool, shell, &daemon.dir, false, false, Box::new(|| {}));
        let agent = PtyId::new_v4();
        let agent_job = orbit_agent_with_job(&pool, agent, &daemon.dir);
        let grid = PtyId::new_v4();
        let mut cmd = CommandBuilder::new("/bin/sleep");
        cmd.arg("300");
        let app = tauri::test::mock_app();
        pool.spawn(
            app.handle().clone(),
            grid,
            cmd,
            None,
            None,
            80,
            24,
            &SessionKind::Shell,
            Box::new(|| {}),
        )
        .expect("spawn da grade");
        for id in [shell, agent, grid] {
            assert!(pool.survives_quit(id), "o diálogo conta como continua");
        }

        pool.detach_daemon(Duration::from_secs(5));

        let alive = (shell_job.alive(), agent_job.alive());
        let listed = daemon.client.list().expect("list");
        // Limpa antes de conferir: o daemon do teste não morre com ele.
        for id in [shell, agent] {
            let _ = daemon.client.kill(id);
        }
        shell_job.reap();
        agent_job.reap();
        let grid_alive = listed.iter().find(|p| p.id == grid && p.exited.is_none());
        if let Some(pid) = grid_alive.and_then(|p| p.pid) {
            unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
        }
        assert!(grid_alive.is_some(), "a sessão da grade morreu no ⌘Q");
        assert!(alive.0, "o ⌘Q matou o job do shell do Orbit: {shell_job:?}");
        assert!(
            alive.1,
            "o ⌘Q matou o job do agente do Orbit: {agent_job:?}"
        );
        for id in [shell, agent] {
            assert!(
                listed.iter().any(|p| p.id == id && p.exited.is_none()),
                "a sessão do Orbit {id} morreu no ⌘Q"
            );
        }
    }

    /// D5: o tap do processo religado (o `log.txt` do nó) recebe só o que
    /// veio com o app fechado, não o que o app de antes já tinha gravado.
    #[test]
    fn o_tap_religado_ve_so_o_que_veio_com_o_app_fechado() {
        let daemon = daemon();
        let id = PtyId::new_v4();
        let go = daemon.dir.join("go");
        let done = daemon.dir.join("done");
        let script = format!(
            "printf 'antes\\n'; while [ ! -e '{}' ]; do sleep 0.05; done; \
             printf 'depois\\n'; : > '{}'; sleep 300",
            go.display(),
            done.display(),
        );
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let first = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&first);
        pool.set_ephemeral(id);
        pool.set_tap(
            id,
            Box::new(move |b: &[u8]| sink.lock().extend_from_slice(b)),
        );
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(&script);
        let app = tauri::test::mock_app();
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
        wait_screen(&pool, id, "antes");
        pool.detach_daemon(Duration::from_secs(5));
        std::fs::write(&go, b"").unwrap();
        wait_file(&done);

        let client = crate::daemon::client::DaemonClient::connect(&daemon.dir.join("daemon.sock"))
            .expect("conecta");
        let boot = PtyPool::new();
        boot.set_daemon(client);
        let info = boot
            .daemon_alive()
            .into_iter()
            .find(|p| p.id == id)
            .expect("vivo no daemon");
        let second = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&second);
        boot.set_tap(
            id,
            Box::new(move |b: &[u8]| sink.lock().extend_from_slice(b)),
        );
        let app = tauri::test::mock_app();
        boot.reattach_ephemeral(
            app.handle().clone(),
            &info,
            &SessionKind::Shell,
            Box::new(|| {}),
        )
        .expect("reattach");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !String::from_utf8_lossy(&second.lock()).contains("depois") {
            assert!(Instant::now() < deadline, "o tap religado não viu o depois");
            std::thread::sleep(Duration::from_millis(20));
        }
        boot.kill(id).expect("kill");
        crate::blocks::LIVE.close(&id.to_string());
        crate::history::LIVE.close(&id.to_string());
        let (first, second) = (
            String::from_utf8_lossy(&first.lock()).into_owned(),
            String::from_utf8_lossy(&second.lock()).into_owned(),
        );
        assert!(first.contains("antes"), "{first:?}");
        assert!(
            !second.contains("antes"),
            "o tap regravou o que já viu: {second:?}"
        );
        assert!(
            !second.contains("perdida"),
            "nada transbordou: sem marca de perda: {second:?}"
        );
    }

    /// O que um tap ouviu, na ordem: `F` saída nova, `P` o visto (preparar),
    /// e o fim.
    type TapEvents = Arc<Mutex<Vec<(char, Vec<u8>)>>>;

    #[derive(Clone, Default)]
    struct RecordTap(TapEvents);

    impl Tap for RecordTap {
        fn feed(&mut self, bytes: &[u8]) {
            self.0.lock().push(('F', bytes.to_vec()));
        }
        fn prime(&mut self, bytes: &[u8]) {
            self.0.lock().push(('P', bytes.to_vec()));
        }
        fn end(&mut self, why: TapEnd) {
            let tag = match why {
                TapEnd::Exit => 'X',
                TapEnd::Detach => 'D',
            };
            self.0.lock().push((tag, Vec::new()));
        }
    }

    impl RecordTap {
        fn text(&self, tag: char) -> String {
            let events = self.0.lock();
            let bytes: Vec<u8> = events
                .iter()
                .filter(|(t, _)| *t == tag)
                .flat_map(|(_, b)| b.clone())
                .collect();
            String::from_utf8_lossy(&bytes).into_owned()
        }
        fn ends(&self) -> Vec<char> {
            self.0
                .lock()
                .iter()
                .map(|(t, _)| *t)
                .filter(|t| matches!(t, 'X' | 'D'))
                .collect()
        }
    }

    /// A linha aberta no ⌘Q: o tap do app que fecha ouve que foi o
    /// desligamento (não a saída), e o religado recebe o visto em `prime`
    /// para continuar a linha, não como saída nova.
    #[test]
    fn o_tap_ouve_o_desligamento_e_o_religado_prepara_com_o_visto() {
        let daemon = daemon();
        let id = PtyId::new_v4();
        let go = daemon.dir.join("go");
        let done = daemon.dir.join("done");
        let script = format!(
            "printf 'antes\\nmeio'; while [ ! -e '{}' ]; do sleep 0.05; done; \
             printf 'fim\\n'; : > '{}'; sleep 300",
            go.display(),
            done.display(),
        );
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let first = RecordTap::default();
        pool.set_ephemeral(id);
        pool.set_tap(id, Box::new(first.clone()));
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(&script);
        let app = tauri::test::mock_app();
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
        wait_screen(&pool, id, "meio");
        pool.detach_daemon(Duration::from_secs(5));
        let deadline = Instant::now() + Duration::from_secs(5);
        while first.ends().is_empty() {
            assert!(Instant::now() < deadline, "o tap do ⌘Q não acabou");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(first.ends(), vec!['D']);
        std::fs::write(&go, b"").unwrap();
        wait_file(&done);

        let client = crate::daemon::client::DaemonClient::connect(&daemon.dir.join("daemon.sock"))
            .expect("conecta");
        let boot = PtyPool::new();
        boot.set_daemon(client);
        let info = boot
            .daemon_alive()
            .into_iter()
            .find(|p| p.id == id)
            .expect("vivo no daemon");
        let second = RecordTap::default();
        boot.set_tap(id, Box::new(second.clone()));
        let app = tauri::test::mock_app();
        boot.reattach_ephemeral(
            app.handle().clone(),
            &info,
            &SessionKind::Shell,
            Box::new(|| {}),
        )
        .expect("reattach");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !second.text('F').contains("fim") {
            assert!(Instant::now() < deadline, "o tap religado não viu o fim");
            std::thread::sleep(Duration::from_millis(20));
        }
        boot.kill(id).expect("kill");
        let deadline = Instant::now() + Duration::from_secs(5);
        while second.ends().is_empty() {
            assert!(Instant::now() < deadline, "o tap religado não acabou");
            std::thread::sleep(Duration::from_millis(20));
        }
        crate::blocks::LIVE.close(&id.to_string());
        crate::history::LIVE.close(&id.to_string());
        assert!(second.text('P').ends_with("meio"), "{:?}", second.text('P'));
        assert!(!second.text('F').contains("meio"), "{:?}", second.text('F'));
        assert_eq!(second.ends(), vec!['X']);
        // O `prime` vem antes de toda saída nova.
        assert_eq!(second.0.lock().first().map(|(t, _)| *t), Some('P'));
    }

    /// Um [`RecordTap`] que trava no primeiro pedaço com `hold` até `open`:
    /// é o app lento no ⌘Q, com saída na fila que ninguém processou.
    struct GateTap {
        record: RecordTap,
        hold: &'static str,
        held: Option<std::sync::mpsc::Sender<()>>,
        open: std::sync::mpsc::Receiver<()>,
    }

    impl Tap for GateTap {
        fn feed(&mut self, bytes: &[u8]) {
            self.record.feed(bytes);
            if String::from_utf8_lossy(bytes).contains(self.hold) {
                if let Some(held) = self.held.take() {
                    let _ = held.send(());
                    let _ = self.open.recv();
                }
            }
        }
        fn prime(&mut self, bytes: &[u8]) {
            self.record.prime(bytes);
        }
        fn end(&mut self, why: TapEnd) {
            self.record.end(why);
        }
    }

    /// Decisão do dono (2026-12-02): o ⌘Q diz ao daemon até onde o app
    /// processou (`processed` no `Detach`). A saída que entrou na fila do app
    /// e não foi processada até o prazo do ⌘Q volta no religar como não
    /// vista — o bloco fecha e o `log.txt` sai inteiro —, e o que foi
    /// processado não se repete.
    #[test]
    fn a_saida_na_fila_do_app_no_cmd_q_volta_como_nao_vista() {
        use tauri::Listener;
        let daemon = daemon();
        let id = PtyId::new_v4();
        let go = daemon.dir.join("go");
        let done = daemon.dir.join("done");
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let script = format!(
            "printf '\\033]633;P;tyba-prompt=1\\007antes\\n\\033]633;E;{}\\007\\033]133;C\\007'; \
             sleep 0.2; printf 'meio\\n'; while [ ! -e '{}' ]; do sleep 0.05; done; \
             printf 'fim\\n\\033]133;D;0\\007\\033]133;A\\007'; : > '{}'; sleep 300",
            b64(COMMAND),
            go.display(),
            done.display(),
        );
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let first = RecordTap::default();
        let (held, held_seen) = std::sync::mpsc::channel();
        let (open, opened) = std::sync::mpsc::channel();
        pool.set_tap(
            id,
            Box::new(GateTap {
                record: first.clone(),
                hold: "meio",
                held: Some(held),
                open: opened,
            }),
        );
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(&script);
        let app = tauri::test::mock_app();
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
        held_seen
            .recv_timeout(Duration::from_secs(10))
            .expect("o app travou no meio");
        // O `fim` sai e entra na fila do app, que segue travado.
        std::fs::write(&go, b"").unwrap();
        wait_file(&done);
        std::thread::sleep(Duration::from_millis(300));

        // O app só destrava depois do prazo do ⌘Q: quando ele pede a parada
        // (`stop`), por sinal e não por tempo. Daí até o fim do pedaço em
        // curso há outro `wait` inteiro de folga.
        let stop = Arc::clone(&pool.ptys.lock()[&id].detach.stop);
        let wait = Duration::from_millis(500);
        let release = std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = open.send(());
        });
        pool.detach_daemon(wait);
        release.join().unwrap();

        let client = crate::daemon::client::DaemonClient::connect(&daemon.dir.join("daemon.sock"))
            .expect("conecta");
        let boot = PtyPool::new();
        boot.set_daemon(client);
        let info = boot
            .daemon_alive()
            .into_iter()
            .find(|p| p.id == id)
            .expect("vivo no daemon");
        let second = RecordTap::default();
        boot.set_tap(id, Box::new(second.clone()));
        let app = tauri::test::mock_app();
        let (states, state_seen) = std::sync::mpsc::channel::<String>();
        app.handle()
            .listen_any(format!("session://command/{id}"), move |event| {
                let _ = states.send(event.payload().to_string());
            });
        boot.reattach(
            app.handle().clone(),
            &info,
            &SessionKind::Shell,
            None,
            ShellMemory::default(),
            Box::new(|| {}),
        )
        .expect("reattach");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !second.text('F').contains("fim") {
            assert!(
                Instant::now() < deadline,
                "o religar não trouxe o fim: P={:?} F={:?}",
                second.text('P'),
                second.text('F')
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        wait_command_end(&state_seen);
        boot.kill(id).expect("kill");
        crate::blocks::LIVE.close(&id.to_string());
        crate::history::LIVE.close(&id.to_string());
        assert!(
            !first.text('F').contains("fim"),
            "o app que fechou não processa depois do ⌘Q: {:?}",
            first.text('F')
        );
        assert!(second.text('P').contains("meio"), "{:?}", second.text('P'));
        assert!(
            !second.text('F').contains("meio") && !second.text('F').contains("antes"),
            "o processado não se repete: {:?}",
            second.text('F')
        );
    }

    /// Gate do #485: com o app fechado o processo escreveu mais que o anel
    /// do daemon (`RING_BYTES`). O começo do que veio não volta; o tap
    /// religado recebe a linha que marca a perda antes do resto, e o
    /// `log.txt` não junta as pontas sem aviso.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn o_tap_religado_marca_a_saida_que_transbordou_do_anel() {
        let daemon = daemon();
        let id = PtyId::new_v4();
        let go = daemon.dir.join("go");
        let done = daemon.dir.join("done");
        // ~1,6 MiB de linhas, mais que o anel de 1 MiB.
        let script = format!(
            "printf 'antes\\n'; while [ ! -e '{}' ]; do sleep 0.05; done; \
             i=0; while [ $i -lt 400 ]; do head -c 4095 /dev/zero | tr '\\0' x; \
             printf '\\n'; i=$((i+1)); done; printf 'depois\\n'; : > '{}'; sleep 300",
            go.display(),
            done.display(),
        );
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        pool.set_ephemeral(id);
        pool.set_tap(id, Box::new(|_: &[u8]| {}));
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(&script);
        let app = tauri::test::mock_app();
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
        wait_screen(&pool, id, "antes");
        pool.detach_daemon(Duration::from_secs(5));
        std::fs::write(&go, b"").unwrap();
        wait_file(&done);

        let client = crate::daemon::client::DaemonClient::connect(&daemon.dir.join("daemon.sock"))
            .expect("conecta");
        let boot = PtyPool::new();
        boot.set_daemon(client);
        let info = boot
            .daemon_alive()
            .into_iter()
            .find(|p| p.id == id)
            .expect("vivo no daemon");
        let second = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&second);
        boot.set_tap(
            id,
            Box::new(move |b: &[u8]| sink.lock().extend_from_slice(b)),
        );
        let app = tauri::test::mock_app();
        boot.reattach_ephemeral(
            app.handle().clone(),
            &info,
            &SessionKind::Shell,
            Box::new(|| {}),
        )
        .expect("reattach");
        let deadline = Instant::now() + Duration::from_secs(60);
        while !String::from_utf8_lossy(&second.lock()).contains("depois") {
            assert!(Instant::now() < deadline, "o tap religado não viu o depois");
            std::thread::sleep(Duration::from_millis(20));
        }
        boot.kill(id).expect("kill");
        crate::blocks::LIVE.close(&id.to_string());
        crate::history::LIVE.close(&id.to_string());
        let second = second.lock().clone();
        assert!(
            second.starts_with(TAP_LOST_LINE),
            "{:?}",
            String::from_utf8_lossy(&second[..second.len().min(80)])
        );
        assert_eq!(
            second
                .windows(TAP_LOST_LINE.len())
                .filter(|w| *w == TAP_LOST_LINE)
                .count(),
            1
        );
        assert!(second.len() < 1024 * 1024 + TAP_LOST_LINE.len() + 1);
    }

    /// D5: o processo do nó que saiu com o app fechado ainda está na lista
    /// do daemon; religado, o tap recebe o fim e o `on_exit` roda — o nó
    /// fecha pela saída dele, não como "o TYBA fechou".
    #[test]
    fn o_processo_que_saiu_com_o_app_fechado_religa_e_fecha() {
        let daemon = daemon();
        let id = PtyId::new_v4();
        let go = daemon.dir.join("go");
        let script = format!(
            "printf 'antes\\n'; while [ ! -e '{}' ]; do sleep 0.05; done; printf 'fim\\n'",
            go.display(),
        );
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        pool.set_ephemeral(id);
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(&script);
        let app = tauri::test::mock_app();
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
        wait_screen(&pool, id, "antes");
        pool.detach_daemon(Duration::from_secs(5));
        std::fs::write(&go, b"").unwrap();

        let client = crate::daemon::client::DaemonClient::connect(&daemon.dir.join("daemon.sock"))
            .expect("conecta");
        let boot = PtyPool::new();
        boot.set_daemon(client);
        let deadline = Instant::now() + Duration::from_secs(5);
        let info = loop {
            let gone = boot
                .daemon_list()
                .expect("o daemon respondeu")
                .into_iter()
                .find(|p| p.id == id && p.exited.is_some());
            if let Some(info) = gone {
                break info;
            }
            assert!(Instant::now() < deadline, "o processo não saiu");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(
            boot.daemon_alive().iter().all(|p| p.id != id),
            "a grade só religa os vivos"
        );
        let seen = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&seen);
        boot.set_tap(
            id,
            Box::new(move |b: &[u8]| sink.lock().extend_from_slice(b)),
        );
        let (exited, exit_seen) = std::sync::mpsc::channel();
        let app = tauri::test::mock_app();
        boot.reattach_ephemeral(
            app.handle().clone(),
            &info,
            &SessionKind::Shell,
            Box::new(move || {
                let _ = exited.send(());
            }),
        )
        .expect("reattach");
        exit_seen
            .recv_timeout(Duration::from_secs(5))
            .expect("o on_exit roda");
        let _ = daemon.client.kill(id);
        crate::blocks::LIVE.close(&id.to_string());
        crate::history::LIVE.close(&id.to_string());
        let seen = String::from_utf8_lossy(&seen.lock()).into_owned();
        assert!(seen.contains("fim") && !seen.contains("antes"), "{seen:?}");
    }

    /// D5 fatia 3: o boot religa o agente do Orbit no mesmo id, efêmero
    /// ([`PtyPool::reattach_ephemeral`]), e o kill depois ainda varre.
    #[test]
    fn o_agente_do_orbit_religa_no_mesmo_id_e_o_kill_varre() {
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let id = PtyId::new_v4();
        let job = orbit_agent_with_job(&pool, id, &daemon.dir);
        pool.detach_daemon(Duration::from_secs(5));
        assert!(job.alive(), "o ⌘Q matou o agente: {job:?}");

        let client = crate::daemon::client::DaemonClient::connect(&daemon.dir.join("daemon.sock"))
            .expect("conecta");
        let boot = PtyPool::new();
        boot.set_daemon(client);
        let info = boot
            .daemon_alive()
            .into_iter()
            .find(|p| p.id == id)
            .expect("vivo no daemon");
        assert_eq!(
            info.sweep,
            crate::daemon::protocol::Sweep::OnKill,
            "o app religado sabe que a sessão é do Orbit"
        );
        let app = tauri::test::mock_app();
        let kind = SessionKind::Agent {
            runner: crate::session::AgentRunnerKind::ClaudeCode,
        };
        boot.reattach_ephemeral(app.handle().clone(), &info, &kind, Box::new(|| {}))
            .expect("reattach");
        assert!(boot.in_daemon(id));
        assert!(boot.survives_quit(id), "o próximo ⌘Q também o mantém");
        assert!(
            !boot.ephemeral.lock().contains(&id),
            "o religar consumiu a marca de efêmera"
        );

        boot.kill(id).expect("kill");
        let died = job.wait_dead(Duration::from_secs(5));
        job.reap();
        crate::blocks::LIVE.close(&id.to_string());
        crate::history::LIVE.close(&id.to_string());
        assert!(
            died,
            "o kill depois de religar não varreu a sessão: {job:?}"
        );
    }

    /// D5 fatia 3: o comando que o agente do Orbit roda com o app fechado
    /// volta pelo replay sem ir ao banco (princípio 10) — o
    /// [`PtyPool::reattach_ephemeral`] o marca antes de religar; um
    /// `reattach` sem a marca o gravaria.
    #[test]
    fn o_agente_do_orbit_religado_nao_grava_o_replay_no_banco() {
        let daemon = daemon();
        let id = PtyId::new_v4();
        let go = daemon.dir.join("go");
        let done = daemon.dir.join("done");
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let script = format!(
            "printf '\\033]633;P;tyba-prompt=1\\007antes\\n'; \
             while [ ! -e '{}' ]; do sleep 0.05; done; \
             printf '\\033]633;E;{}\\007\\033]133;C\\007fim\\n\\033]133;D;0\\007\\033]133;A\\007'; \
             : > '{}'; sleep 300",
            go.display(),
            b64(COMMAND),
            done.display(),
        );
        let kind = SessionKind::Agent {
            runner: crate::session::AgentRunnerKind::ClaudeCode,
        };
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(&script);
        let first = tauri::test::mock_app();
        pool.set_ephemeral(id);
        pool.spawn(
            first.handle().clone(),
            id,
            cmd,
            None,
            None,
            80,
            24,
            &kind,
            Box::new(|| {}),
        )
        .expect("spawn");
        wait_screen(&pool, id, "antes");
        pool.detach_daemon(Duration::from_secs(5));
        std::fs::write(&go, b"").unwrap();
        wait_file(&done);

        let client = crate::daemon::client::DaemonClient::connect(&daemon.dir.join("daemon.sock"))
            .expect("conecta");
        let boot = PtyPool::new();
        boot.set_daemon(client);
        let info = boot
            .daemon_alive()
            .into_iter()
            .find(|p| p.id == id)
            .expect("vivo no daemon");
        let app = tauri::test::mock_app();
        let (states, state_seen) = std::sync::mpsc::channel::<String>();
        {
            use tauri::Listener;
            app.handle()
                .listen_any(format!("session://command/{id}"), move |event| {
                    let _ = states.send(event.payload().to_string());
                });
        }
        boot.reattach_ephemeral(app.handle().clone(), &info, &kind, Box::new(|| {}))
            .expect("reattach");
        // O bloco que acabou com o app fechado fecha na tela viva...
        wait_command_end(&state_seen);
        // ...e o que a captura gravaria já teria saído junto.
        std::thread::sleep(Duration::from_millis(300));
        let rows: Vec<_> = super::PERSISTED_ROWS
            .lock()
            .unwrap()
            .iter()
            .filter(|(session, ..)| *session == id.to_string())
            .cloned()
            .collect();
        boot.kill(id).expect("kill");
        crate::blocks::LIVE.close(&id.to_string());
        crate::history::LIVE.close(&id.to_string());
        assert!(rows.is_empty(), "o replay do Orbit foi ao banco: {rows:?}");
    }

    /// D5 fatia 3: o PTY do Orbit que ninguém reclama no boot morre pelo
    /// daemon, com a varredura com que nasceu — sem religar.
    #[test]
    fn o_pty_do_orbit_sem_dono_morre_no_boot_com_varredura() {
        let daemon = daemon();
        let pool = PtyPool::new();
        pool.set_daemon(Arc::clone(&daemon.client));
        let id = PtyId::new_v4();
        let job = orbit_agent_with_job(&pool, id, &daemon.dir);
        pool.detach_daemon(Duration::from_secs(5));
        assert!(job.alive(), "o ⌘Q matou o agente: {job:?}");

        let client = crate::daemon::client::DaemonClient::connect(&daemon.dir.join("daemon.sock"))
            .expect("conecta");
        let boot = PtyPool::new();
        boot.set_daemon(client);
        boot.kill_unclaimed(id).expect("kill");

        let died = job.wait_dead(Duration::from_secs(5));
        job.reap();
        crate::blocks::LIVE.close(&id.to_string());
        crate::history::LIVE.close(&id.to_string());
        assert!(died, "o job do PTY sem dono sobreviveu: {job:?}");
    }
}
