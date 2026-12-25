//! Tailscale embutido, bloco T6b: o tailnet ligado no app, só core (a tela é
//! o T7). Junta o que os blocos anteriores deram — o nó (T2), a identidade
//! (T3), os pareamentos (T4), o portão (T5) e o cliente (T6a) — num serviço
//! que os comandos do Tauri (`tailnet::commands`) chamam e que avisa a tela
//! por [`Event`].
//!
//! ## Flag
//! Tudo atrás de `[experimental] tailnet`. Desligada: [`Service::status`]
//! responde `enabled: false` e todo o resto recusa com `disabled` **sem
//! tocar em disco** (nem chave, nem pasta, nem processo). Ligada, a primeira
//! ação abre o núcleo ([`Core`]): a chave do aparelho, a lista de pareados,
//! o sal do pid e a tabela de sessões do portão.
//!
//! ## Nó
//! [`Service::start`] sobe o nó com o portão em `Options::incoming` (o nó
//! escuta [`GATE_PORT`] ao chegar a `Running`) e liga o `on_change` ao
//! [`Gate::set_node`]. O nome no tailnet sai da chave do aparelho
//! ([`hostname_for`]): o mesmo a cada subida, sem guardar nada nem vazar o
//! nome da máquina — e o outro aparelho disca por ele. **Falha no `listen`
//! não derruba o nó** (decisão do T6b): ele segue `Running`, só discando, e
//! o [`Status::serving`] diz `failed`.
//!
//! ## Pareamento
//! Uma tentativa por vez ([`Side`]): quem atende abre a janela à mão
//! ([`Service::pair_open`], ligada ao portão por [`Gate::set_pairing`]);
//! quem disca dá o nome que a outra tela mostra ([`Service::pair_dial`]).
//! Cada fase vai à tela ([`Phase`]); toda falha aparece, inclusive a de uma
//! segunda conexão na mesma janela (`refused`, a tentativa segue). Confirmar
//! só existe depois do SAS. Cancelar antes do SAS fecha a janela ou derruba
//! a conexão.
//!
//! ## Aparelhos e "quem está aqui"
//! Revogar e "Derrubar" vão **pelo portão** ([`Gate::revoke`],
//! [`Gate::drop_device`]): a ponte cai e as sessões que o aparelho abriu
//! morrem no daemon. O cliente abre sessão num aparelho pareado pelo
//! [`TailnetDial`] de [`Service::dial_for`], no `Links::connect_tailnet` do
//! R2, com o `host_id` [`device_id`].

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::connect::{Dialer, Limits, TailnetDial};
use super::gate::{self, Gate, PAIR_PREFACE};
use super::identity::{DeviceKey, PublicKey};
use super::pairing::flow::{self, Control, Ctx, Failure, Window};
use super::pairing::{Access, Device, Direction, Pairings};
use super::state::{NodeState, PeerInfo, Serving};
use super::{Node, Options, GATE_PORT};
use crate::cli::relay_policy::RelayMode;
use crate::remote::link::TAILNET_PREFIX;

/// O que a tela recebe. O nome do evento sai de [`Event::name`].
#[derive(Debug, Clone)]
pub enum Event {
    State(Status),
    Pairing(PairingEvent),
    /// A lista de aparelhos mudou: a tela relê [`Service::devices`].
    Devices,
    /// As sessões abertas por aparelhos (ou em que um aparelho está) mudaram:
    /// a tela relê [`Service::here`].
    Here,
    /// Um aparelho entrou numa sessão deste lado (T7b, escolha 25): o aviso
    /// do SO.
    Entered(Entered),
}

/// "work-laptop entrou em claude · tyba-service".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entered {
    pub session_id: uuid::Uuid,
    /// O nome do aparelho (o que o dono deu lá, ou o do nó).
    pub device: String,
    /// O nome da sessão no daemon, se houver.
    pub label: Option<String>,
}

pub const EVENT_STATE: &str = "tailnet://state";
pub const EVENT_PAIRING: &str = "tailnet://pairing";
pub const EVENT_DEVICES: &str = "tailnet://devices";
pub const EVENT_HERE: &str = "tailnet://here";
/// Janela em que as mudanças de "Quem está aqui" vindas do portão viram um
/// só [`EVENT_HERE`] (T8).
pub const HERE_COALESCE: Duration = Duration::from_millis(250);
pub const EVENT_ENTERED: &str = "tailnet://entered";

impl Event {
    pub fn name(&self) -> &'static str {
        match self {
            Event::State(_) => EVENT_STATE,
            Event::Pairing(_) => EVENT_PAIRING,
            Event::Devices => EVENT_DEVICES,
            Event::Here => EVENT_HERE,
            Event::Entered(_) => EVENT_ENTERED,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub enabled: bool,
    pub node: NodeState,
    #[serde(flatten)]
    pub serving: Serving,
    /// O nome deste aparelho no tailnet (o que o outro digita para parear).
    pub hostname: Option<String>,
    /// Em `needsLogin`, este aparelho já esteve no tailnet com este nó (a
    /// tela diz "login expirado" em vez de "entrar"; T7).
    pub relogin: bool,
    /// A lista de aparelhos não abriu (`pairings_*`, T2c): o nó não sobe e a
    /// tela mostra o código com "Recomeçar lista" (gate do T7a, E).
    pub pairings_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Side {
    /// Este lado abriu a janela e atende.
    Respond,
    /// Este lado discou.
    Initiate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "phase", rename_all = "camelCase")]
pub enum Phase {
    /// Janela aberta, esperando o outro aparelho (só quem atende).
    #[serde(rename_all = "camelCase")]
    Waiting { expires_in_ms: u64 },
    /// O código para comparar; confirmar/cancelar valem a partir daqui.
    #[serde(rename_all = "camelCase")]
    Sas {
        code: String,
        /// O nome do nó do par no tailnet (do WhoIs).
        peer_name: Option<String>,
        /// O nome que o dono deu ao aparelho lá, vindo no `HELLO` do
        /// pareamento (T7b, escolha 4). A tela mostra este antes do do nó.
        peer_label: Option<String>,
        /// A conta do par, vinda do WhoIs (escolha 4/T3c: "nome · conta").
        peer_login: Option<String>,
    },
    /// O outro lado já confirmou o código; este ainda não (escolha 31).
    PeerConfirmed,
    /// Pareado dos dois lados. Fim.
    Paired { device: DeviceView },
    /// A tentativa acabou sem gravar. Fim.
    Failed { code: String },
    /// Uma conexão a mais foi recusada; a tentativa segue.
    Refused { code: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingEvent {
    pub attempt: u64,
    pub side: Side,
    #[serde(flatten)]
    pub phase: Phase,
}

/// Um aparelho pareado, para a tela.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    /// `tailnet:<chave>`: o `host_id` das sessões abertas nele.
    pub id: String,
    /// O nome do nó no tailnet.
    pub name: Option<String>,
    /// O nome que o dono deu ao aparelho lá (T7b); a tela mostra este
    /// primeiro.
    pub label: Option<String>,
    pub stable_node_id: String,
    pub login: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    /// Este nó saiu e voltou com outro `StableNodeID`: parear de novo.
    pub needs_repair: bool,
    /// Conexões que ele tem abertas neste portão agora.
    pub connected_here: usize,
    /// Para que lado o pareamento vale, daqui: `outgoing` ("este acessa"),
    /// `incoming` ("acessa este") ou `both` ("os dois").
    pub access: Access,
}

/// Uma sessão deste aparelho e um aparelho de fora nela: aberta por ele
/// (`opened`), com ele ligado agora (`here`), ou os dois ("aparelho X nesta
/// sessão", T4g; as que caem na revogação, T2b).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HereView {
    pub session_id: uuid::Uuid,
    pub device: String,
    /// O nome do aparelho (o que o dono deu lá, o do nó, ou o StableNodeID);
    /// nunca a chave. `None` só se ele saiu da lista no meio.
    pub name: Option<String>,
    /// A conta do aparelho ("Quem está aqui": `<conta> · desde 14:02`).
    pub login: Option<String>,
    /// O nome da sessão no daemon (o que a revogação diz que fecha).
    pub label: Option<String>,
    /// O aparelho abriu esta sessão: ela morre se ele for revogado.
    pub opened: bool,
    /// O aparelho está ligado a ela agora (vê a tela e pode digitar).
    pub here: bool,
    /// Desde quando (segundos Unix), com `here`.
    pub since: Option<i64>,
}

/// O `host_id` de um aparelho pareado.
pub fn device_id(key: &PublicKey) -> String {
    format!("{TAILNET_PREFIX}{}", key.to_hex())
}

/// A chave de um [`device_id`].
pub fn parse_device_id(id: &str) -> Option<PublicKey> {
    let hex = id.strip_prefix(TAILNET_PREFIX)?;
    if hex.len() != 64 || !hex.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let bytes: Vec<u8> = (0..32)
        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16))
        .collect::<Result<_, _>>()
        .ok()?;
    PublicKey::from_slice(&bytes)
}

/// A flag do modo completo da CLI remota, pelo valor de
/// [`crate::config::schema::KEY_EXPERIMENTAL_REMOTE_CLI_FULL`]. Só `"true"`
/// liga.
pub fn relay_full_flag(value: Option<&str>) -> bool {
    value == Some("true")
}

/// Quanto o `tyba` de uma sessão do host `host_id` pode pedir a ESTE TYBA
/// (CLI remota, fatia 7). Modo completo só quando TODAS valem, senão o
/// restrito (nega por padrão):
/// - a flag `[experimental] remote_cli_full` está ligada (`flag`; desligada
///   por padrão: no completo qualquer processo da sessão remota, inclusive
///   um agente com texto injetado, lê e fecha panes daqui);
/// - `host_id` é de um aparelho do tailnet (`tailnet:<chave>`; todo SSH cai
///   aqui);
/// - este TYBA está servindo ([`Serving::Listening`]);
/// - o aparelho está na lista, sem `needs_repair`;
/// - e o pareamento dele dá entrada ([`Access::Incoming`] ou
///   [`Access::Both`]): ele pode abrir sessão aqui agora. Quem só tem
///   [`Access::Outgoing`] (este acessa o outro, mas não o contrário) fica
///   no restrito.
///
/// `state` lê o tailnet (se serve, e os aparelhos) na hora de cada pedido,
/// e só é chamado com a flag ligada e o `host_id` no formato: uma sessão
/// SSH, ou a flag desligada, nunca abre o núcleo do tailnet. `None` (sem
/// tailnet, erro de leitura): restrito.
pub fn relay_mode(
    flag: bool,
    host_id: &str,
    state: impl FnOnce() -> Option<(Serving, Vec<DeviceView>)>,
) -> RelayMode {
    if !flag || parse_device_id(host_id).is_none() {
        return RelayMode::Scoped;
    }
    let Some((serving, devices)) = state() else {
        return RelayMode::Scoped;
    };
    let trusted = serving == Serving::Listening
        && devices
            .iter()
            .any(|d| d.id == host_id && !d.needs_repair && d.access.allows(Direction::In));
    if trusted {
        RelayMode::Full
    } else {
        RelayMode::Scoped
    }
}

/// `tyba-<6 hex>` derivado da chave do aparelho: estável entre subidas sem
/// guardar nada, e sem o nome da máquina.
pub fn hostname_for(key: &PublicKey) -> String {
    let d = Sha256::new()
        .chain_update(b"TYBA-tailnet-hostname/1\0")
        .chain_update(key.as_bytes())
        .finalize();
    let hex: String = d[..3].iter().map(|b| format!("{b:02x}")).collect();
    format!("tyba-{hex}")
}

fn view(d: &Device, pairings: &Pairings) -> DeviceView {
    DeviceView {
        id: device_id(&d.device_pubkey),
        name: d.name.clone(),
        label: d.label.clone(),
        stable_node_id: d.stable_node_id.clone(),
        login: d.login.clone(),
        created_at: d.created_at,
        last_used_at: d.last_used_at,
        needs_repair: d.needs_repair,
        connected_here: pairings.live_count(&d.device_pubkey),
        access: d.access,
    }
}

type Sink = Arc<dyn Fn(Event) + Send + Sync>;
type OnChange = Box<dyn Fn(&NodeState) + Send + Sync>;

/// O que o app dá ao serviço. Os testes trocam o nó e a chave.
pub struct Deps {
    /// O `Node::start` (o auxiliar do bundle).
    pub start_node: Box<dyn Fn(Options, OnChange) -> Node + Send + Sync>,
    /// A chave do aparelho (Keychain no macOS, arquivo no Linux).
    pub key: Box<dyn Fn() -> Result<DeviceKey, String> + Send + Sync>,
    /// O lado que serve (ver [`gate::Config`]).
    pub daemon: gate::DaemonDial,
    pub account: Box<dyn Fn() -> Option<crate::remote::spawn::RemotePasswd> + Send + Sync>,
    pub hooks: gate::HooksDir,
    pub agent: gate::AgentDir,
    /// Se o portão serve a leitura do registro de sessões agora
    /// ([`gate::registry`]).
    pub registry: gate::registry::RegistryServe,
    /// Quanto a janela de pareamento fica aberta ([`flow::WINDOW`]).
    pub window: Duration,
}

/// O que só existe com a flag ligada, aberto na primeira ação.
struct Core {
    key: Arc<DeviceKey>,
    pairings: Pairings,
    gate: Arc<Gate>,
    hostname: String,
}

struct Attempt {
    id: u64,
    side: Side,
    window: Option<Arc<Window>>,
    /// Quem disca: a conexão, para cancelar antes do SAS.
    conn: Option<UnixStream>,
    control: Option<Control>,
    /// Quem atende: conexões no fluxo agora.
    inflight: usize,
    cancelled: bool,
}

pub struct Service {
    /// A flag; muda em runtime pelo `config.toml` ([`Service::set_enabled`], T7).
    enabled: AtomicBool,
    base: PathBuf,
    deps: Deps,
    sink: Sink,
    /// Aberto na primeira ação com a flag ligada; um erro (Keychain, disco)
    /// não fica guardado: a próxima ação tenta de novo. A trava só cobre ler
    /// e pôr: o `status` não espera o Keychain.
    core: Mutex<Option<Arc<Core>>>,
    /// Serializa a abertura do núcleo (uma por vez, sem segurar `core`).
    opening: Mutex<()>,
    /// Serializa `start`/`stop`.
    cycle: Mutex<()>,
    node: Mutex<Option<Arc<Node>>>,
    /// Quem disca (o nó; os testes põem um falso).
    dialer: Mutex<Option<Arc<dyn Dialer>>>,
    pairing: Mutex<Option<Attempt>>,
    next_attempt: AtomicU64,
    /// Serializa as mudanças da flag ([`Service::apply_flag`]).
    flag: Mutex<()>,
    /// O último `pairings_*` da abertura do núcleo (some quando abre).
    list_error: Mutex<Option<String>>,
    /// O nome deste aparelho, que vai ao outro lado no pareamento (T7b).
    label: Mutex<Option<String>>,
}

/// `f` no fim de uma janela de `every`: a primeira chamada arma a janela, as
/// que vêm até lá entram nela, e as de depois armam outra (quem relê vê
/// sempre o estado final). Uma thread por vez; sem thread, chama na hora.
pub(crate) fn coalesced(every: Duration, f: impl Fn() + Send + Sync + 'static) -> gate::OnSessions {
    let f = Arc::new(f);
    let due = Arc::new(AtomicBool::new(false));
    Arc::new(move || {
        if due.swap(true, Ordering::SeqCst) {
            return;
        }
        let flush = {
            let (f, due) = (f.clone(), due.clone());
            move || {
                due.store(false, Ordering::SeqCst);
                f();
            }
        };
        let spawned = std::thread::Builder::new()
            .name("tailnet-here".into())
            .spawn({
                let flush = flush.clone();
                move || {
                    std::thread::sleep(every);
                    flush();
                }
            });
        if spawned.is_err() {
            flush();
        }
    })
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Service {
    pub fn new(
        enabled: bool,
        base: PathBuf,
        deps: Deps,
        sink: impl Fn(Event) + Send + Sync + 'static,
    ) -> Arc<Service> {
        Arc::new(Service {
            enabled: AtomicBool::new(enabled),
            base,
            deps,
            sink: Arc::new(sink),
            core: Mutex::new(None),
            opening: Mutex::new(()),
            cycle: Mutex::new(()),
            node: Mutex::new(None),
            dialer: Mutex::new(None),
            pairing: Mutex::new(None),
            next_attempt: AtomicU64::new(1),
            flag: Mutex::new(()),
            list_error: Mutex::new(None),
            label: Mutex::new(None),
        })
    }

    fn emit(&self, e: Event) {
        (self.sink)(e)
    }

    fn core(self: &Arc<Self>) -> Result<Arc<Core>, String> {
        if !self.enabled.load(Ordering::SeqCst) {
            return Err("disabled".into());
        }
        if let Some(c) = lock(&self.core).clone() {
            return Ok(c);
        }
        let _opening = lock(&self.opening);
        if let Some(c) = lock(&self.core).clone() {
            return Ok(c);
        }
        let c = match self.open_core(None) {
            Ok(c) => Arc::new(c),
            Err(e) => {
                if e.starts_with("pairings_") && e != "pairings_full" {
                    *lock(&self.list_error) = Some(e.clone());
                }
                return Err(e);
            }
        };
        *lock(&self.list_error) = None;
        // A flag pode ter desligado enquanto o Keychain respondia: conferir e
        // guardar sob a mesma trava que o `set_enabled(false)` usa para
        // largar o núcleo (ele grava a flag antes de largar).
        let mut slot = lock(&self.core);
        if !self.enabled.load(Ordering::SeqCst) {
            return Err("disabled".into());
        }
        *slot = Some(c.clone());
        Ok(c)
    }

    /// `pairings`: a lista já aberta (a recomeçada de
    /// [`Service::reset_pairings`]); `None` abre a do disco.
    fn open_core(self: &Arc<Self>, pairings: Option<Pairings>) -> Result<Core, String> {
        let key = Arc::new((self.deps.key)()?);
        let pairings = match pairings {
            Some(p) => p,
            None => Pairings::open(true, &self.base)?,
        };
        let account = (self.deps.account)().ok_or("account")?;
        let gate = Gate::new(
            true,
            gate::Config {
                key: key.clone(),
                pairings: pairings.clone(),
                daemon: self.deps.daemon.clone(),
                account,
                hooks: self.deps.hooks.clone(),
                agent: self.deps.agent.clone(),
                limits: gate::Limits::default(),
                pid_salt: gate::salt::pid_salt(true, &self.base)?,
                base: self.base.clone(),
                registry: self.deps.registry.clone(),
            },
        )?;
        let weak = Arc::downgrade(self);
        gate.on_enter(Some(Arc::new(move |device, session| {
            if let Some(s) = weak.upgrade() {
                // O nome da sessão pede o daemon: fora da thread da ponte.
                let _ = std::thread::Builder::new()
                    .name("tailnet-entered".into())
                    .spawn(move || s.entered(device, session));
            }
        })));
        // Coalescido (T8): o laço `Attach`/`Detach` de um aparelho não vira
        // um `Here` (e um `here()` com `List` no daemon) por volta.
        let weak = Arc::downgrade(self);
        gate.on_sessions(Some(coalesced(HERE_COALESCE, move || {
            if let Some(s) = weak.upgrade() {
                s.emit(Event::Here);
            }
        })));
        // Conexão de aparelho entrou ou caiu: a contagem da tela muda.
        let weak = Arc::downgrade(self);
        gate.on_conns(Some(Arc::new(move || {
            if let Some(s) = weak.upgrade() {
                s.emit(Event::Devices);
            }
        })));
        Ok(Core {
            hostname: hostname_for(&key.public()),
            key,
            pairings,
            gate,
        })
    }

    fn running_node(&self) -> Option<Arc<Node>> {
        lock(&self.node).clone()
    }

    // --- nó ------------------------------------------------------------------

    pub fn status(&self) -> Status {
        let node = self.running_node();
        let core = lock(&self.core).clone();
        let state = node.as_ref().map_or(NodeState::Off, |n| n.state());
        Status {
            enabled: self.enabled.load(Ordering::SeqCst),
            relogin: matches!(state, NodeState::NeedsLogin { .. })
                && core
                    .as_ref()
                    .is_some_and(|c| c.pairings.bound_node().is_some()),
            node: state,
            serving: node.as_ref().map_or(Serving::No, |n| n.serving()),
            hostname: core.as_ref().map(|c| c.hostname.clone()),
            pairings_error: lock(&self.list_error).clone(),
        }
    }

    fn emit_state(&self) {
        self.emit(Event::State(self.status()));
    }

    /// Sobe o nó (no boot, com a flag ligada, e pelo "ligar" da tela).
    pub fn start(self: &Arc<Self>) -> Result<(), String> {
        let core = match self.core() {
            Ok(c) => c,
            Err(e) => {
                // A lista que não abre vira estado (T2c), também no boot.
                if e.starts_with("pairings_") {
                    self.emit_state();
                }
                return Err(e);
            }
        };
        let _cycle = lock(&self.cycle);
        // O Keychain pode ter demorado: a flag desligou (e o núcleo saiu)
        // entre o `core()` e a trava. Nada sobe.
        let current = lock(&self.core).clone();
        if !self.enabled.load(Ordering::SeqCst) || !current.is_some_and(|c| Arc::ptr_eq(&c, &core))
        {
            return Err("disabled".into());
        }
        if let Some(n) = self.running_node() {
            if !matches!(n.state(), NodeState::Failed { .. }) {
                return Ok(());
            }
            // Caiu (`Failed`): o auxiliar já saiu; para e sobe de novo.
            *lock(&self.dialer) = None;
            *lock(&self.node) = None;
            n.stop();
        }
        let gate = core.gate.clone();
        let weak = Arc::downgrade(self);
        let on_change: OnChange = Box::new(move |st: &NodeState| {
            gate.set_node(st);
            if let Some(s) = weak.upgrade() {
                // `status` lê o nó: o estado que chegou vai como veio (o nó
                // pode ainda não estar guardado, no `Starting` da subida;
                // aí o `serving` sai `no`, e o `emit_state` do fim do
                // `start` manda o certo: o último evento sempre vale).
                let mut now = s.status();
                now.node = st.clone();
                s.emit(Event::State(now));
                if matches!(st, NodeState::Running { .. }) {
                    // A lista pode ter mudado (`bind_node`, decisão 8).
                    s.emit(Event::Devices);
                }
            }
        });
        let opts = Options {
            enabled: true,
            base: self.base.clone(),
            hostname: core.hostname.clone(),
            incoming: Some(core.gate.handler()),
        };
        let node = Arc::new((self.deps.start_node)(opts, on_change));
        *lock(&self.dialer) = Some(node.clone());
        *lock(&self.node) = Some(node);
        self.emit_state();
        Ok(())
    }

    /// Para o nó: a tentativa de pareamento acaba e o auxiliar sai (as
    /// conexões do tailnet caem com ele). Vale com a flag desligada (um nó
    /// vivo sempre para) e nunca abre o núcleo: parar sem núcleo é só
    /// avisar o estado.
    pub fn stop(self: &Arc<Self>) -> Result<(), String> {
        let _cycle = lock(&self.cycle);
        self.halt();
        Ok(())
    }

    /// O miolo do `stop`, com `cycle` já tomada.
    fn halt(self: &Arc<Self>) {
        let current = lock(&self.pairing).as_ref().map(|a| a.id);
        if let Some(id) = current {
            let _ = self.cancel_attempt(id);
        }
        *lock(&self.dialer) = None;
        let node = lock(&self.node).take();
        if let Some(n) = node {
            n.stop();
        }
        self.emit_state();
    }

    #[cfg(test)]
    pub(super) fn set_dialer(&self, d: Arc<dyn Dialer>) {
        *lock(&self.dialer) = Some(d);
    }

    #[cfg(test)]
    pub(super) fn parts(self: &Arc<Self>) -> (Pairings, Arc<Gate>, PublicKey) {
        let c = self.core().unwrap();
        (c.pairings.clone(), c.gate.clone(), c.key.public())
    }

    // --- aparelhos -----------------------------------------------------------

    pub fn devices(self: &Arc<Self>) -> Result<Vec<DeviceView>, String> {
        let core = self.core()?;
        Ok(core
            .pairings
            .list()
            .iter()
            .map(|d| view(d, &core.pairings))
            .collect())
    }

    /// O modo da CLI remota para o host `host_id`, com o estado de agora
    /// ([`relay_mode`]). `flag` é a `[experimental] remote_cli_full`. O
    /// núcleo do tailnet só é aberto com a flag ligada e o `host_id` de um
    /// aparelho.
    pub fn relay_mode(self: &Arc<Self>, flag: bool, host_id: &str) -> RelayMode {
        relay_mode(flag, host_id, || {
            let devices = self.devices().ok()?;
            let serving = self
                .running_node()
                .map_or(Serving::No, |node| node.serving());
            Some((serving, devices))
        })
    }

    fn key_of(id: &str) -> Result<PublicKey, String> {
        parse_device_id(id).ok_or_else(|| "bad_device".to_string())
    }

    /// Revoga pelo portão: a chave fixada sai, as conexões do aparelho (nos
    /// dois sentidos) caem e as sessões que ele abriu aqui morrem.
    pub fn revoke(self: &Arc<Self>, id: &str) -> Result<bool, String> {
        let core = self.core()?;
        let key = Self::key_of(id)?;
        let r = core.gate.revoke(&key);
        self.emit(Event::Devices);
        self.emit(Event::Here);
        r
    }

    /// "Derrubar" (escolha 24): as conexões dele aqui caem e as sessões
    /// ficam abertas; segue pareado.
    pub fn drop_device(self: &Arc<Self>, id: &str) -> Result<(), String> {
        let core = self.core()?;
        core.gate.drop_device(&Self::key_of(id)?);
        self.emit(Event::Here);
        Ok(())
    }

    /// As sessões deste aparelho com um aparelho de fora: as que ele abriu
    /// ([`Gate::sessions`]) e as em que ele está agora
    /// ([`Gate::presence`]), uma por (sessão, aparelho), com o nome da
    /// sessão no daemon.
    pub fn here(self: &Arc<Self>) -> Result<Vec<HereView>, String> {
        let core = self.core()?;
        let devices = core.pairings.list();
        let of = |key: &PublicKey| devices.iter().find(|d| d.device_pubkey == *key);
        let name = |key: &PublicKey| {
            of(key).map(|d| {
                d.label
                    .clone()
                    .or_else(|| d.name.clone())
                    .unwrap_or_else(|| d.stable_node_id.clone())
            })
        };
        let login = |key: &PublicKey| of(key).map(|d| d.login.clone());
        let mut out: Vec<HereView> = Vec::new();
        for (session_id, key) in core.gate.sessions() {
            out.push(HereView {
                session_id,
                device: device_id(&key),
                name: name(&key),
                login: login(&key),
                label: None,
                opened: true,
                here: false,
                since: None,
            });
        }
        for p in core.gate.presence() {
            let id = device_id(&p.device);
            match out
                .iter_mut()
                .find(|h| h.session_id == p.session && h.device == id)
            {
                Some(h) => {
                    h.here = true;
                    h.since = Some(p.since);
                }
                None => out.push(HereView {
                    session_id: p.session,
                    device: id,
                    name: name(&p.device),
                    login: login(&p.device),
                    label: None,
                    opened: false,
                    here: true,
                    since: Some(p.since),
                }),
            }
        }
        let ids: Vec<uuid::Uuid> = out.iter().map(|h| h.session_id).collect();
        let labels = core.gate.labels(&ids);
        for h in &mut out {
            h.label = labels.get(&h.session_id).cloned();
        }
        Ok(out)
    }

    /// Um aparelho entrou numa sessão: o aviso, com os nomes.
    fn entered(&self, device: PublicKey, session: uuid::Uuid) {
        let Some(core) = lock(&self.core).clone() else {
            return;
        };
        let name = core
            .pairings
            .list()
            .into_iter()
            .find(|d| d.device_pubkey == device)
            .and_then(|d| d.label.or(d.name))
            .unwrap_or_else(|| hostname_for(&device));
        let label = core.gate.labels(&[session]).remove(&session);
        self.emit(Event::Entered(Entered {
            session_id: session,
            device: name,
            label,
        }));
    }

    /// O conector do cliente para o aparelho `id` (pareado, sem
    /// `needs_repair`) e o nome dele (o rótulo da aba).
    pub fn dial_for(self: &Arc<Self>, id: &str) -> Result<(TailnetDial, Option<String>), String> {
        let core = self.core()?;
        let key = Self::key_of(id)?;
        let device = core
            .pairings
            .list()
            .into_iter()
            .find(|d| d.device_pubkey == key)
            .ok_or("not_paired")?;
        // Pareado, mas o nó de um dos lados mudou: parear de novo (a aba
        // não fecha por isso; a volta trata como fora do ar).
        if device.needs_repair {
            return Err("needs_repair".into());
        }
        let host = device.name.clone().ok_or("no_address")?;
        let node = lock(&self.dialer).clone().ok_or("not_running")?;
        Ok((
            TailnetDial {
                node,
                key: core.key.clone(),
                pairings: core.pairings.clone(),
                device: key,
                host,
                port: GATE_PORT,
                limits: Limits::default(),
            },
            device.name,
        ))
    }

    // --- pareamento ----------------------------------------------------------

    fn pairing_event(&self, attempt: u64, side: Side, phase: Phase) {
        self.emit(Event::Pairing(PairingEvent {
            attempt,
            side,
            phase,
        }));
    }

    fn begin(&self, side: Side, window: Option<Arc<Window>>) -> Result<u64, String> {
        let mut slot = lock(&self.pairing);
        if slot.is_some() {
            return Err("pairing_busy".into());
        }
        let id = self.next_attempt.fetch_add(1, Ordering::SeqCst);
        *slot = Some(Attempt {
            id,
            side,
            window,
            conn: None,
            control: None,
            inflight: 0,
            cancelled: false,
        });
        Ok(id)
    }

    /// A tentativa `id` acabou: sai do lugar, a janela fecha e a tela sabe.
    fn end(self: &Arc<Self>, id: u64, result: Result<Device, String>) {
        let ended = {
            let mut slot = lock(&self.pairing);
            match slot.as_ref() {
                Some(a) if a.id == id => slot.take(),
                _ => None,
            }
        };
        let Some(a) = ended else { return };
        // O núcleo guardado, nunca abrir um: o fim pode vir do desligar.
        let core = lock(&self.core).clone();
        if let Some(w) = &a.window {
            if let Some(core) = &core {
                core.gate.set_pairing(None);
                core.gate.set_pair_refused(None);
            }
            w.close();
        }
        let phase = match (result, core) {
            (Ok(d), Some(core)) => {
                self.emit(Event::Devices);
                Phase::Paired {
                    device: view(&d, &core.pairings),
                }
            }
            (Ok(_), None) => Phase::Failed {
                code: "disabled".into(),
            },
            (Err(code), _) => Phase::Failed { code },
        };
        self.pairing_event(id, a.side, phase);
    }

    fn me_running(&self) -> Result<super::SelfInfo, String> {
        self.running_node()
            .and_then(|n| n.me())
            .ok_or_else(|| "not_running".to_string())
    }

    /// Abre a janela deste lado (o outro aparelho disca). Uma por clique.
    pub fn pair_open(self: &Arc<Self>) -> Result<u64, String> {
        let core = self.core()?;
        self.me_running()?;
        if let Some(node) = self.running_node() {
            if node.serving() != Serving::Listening {
                return Err("not_serving".into());
            }
        }
        let window = Arc::new(Window::open_for(self.deps.window));
        let id = self.begin(Side::Respond, Some(window))?;
        let weak = Arc::downgrade(self);
        core.gate.set_pairing(Some(Arc::new(move |peer, stream| {
            if let Some(s) = weak.upgrade() {
                s.respond(id, peer, stream);
            }
        })));
        // Outra conta, tag ou compartilhado, barrado no portão antes de
        // chegar à janela (gate do T7a, G).
        let weak = Arc::downgrade(self);
        core.gate.set_pair_refused(Some(Arc::new(move |why| {
            if let Some(s) = weak.upgrade() {
                s.refused_at_gate(id, why);
            }
        })));
        self.pairing_event(
            id,
            Side::Respond,
            Phase::Waiting {
                expires_in_ms: self.deps.window.as_millis() as u64,
            },
        );
        // O prazo sem ninguém chegar: a janela fecha e a tela sabe.
        let weak = Arc::downgrade(self);
        let wait = self.deps.window;
        let _ = std::thread::Builder::new()
            .name("tailnet-pair-window".into())
            .spawn(move || {
                std::thread::sleep(wait);
                if let Some(s) = weak.upgrade() {
                    let idle = lock(&s.pairing)
                        .as_ref()
                        .is_some_and(|a| a.id == id && a.inflight == 0 && a.control.is_none());
                    if idle {
                        s.end(id, Err("window_expired".into()));
                    }
                }
            });
        Ok(id)
    }

    /// O portão barrou um par (WhoIs) com a janela `id` aberta. Janela
    /// parada: a tentativa acaba com o motivo e a janela fecha (toda falha
    /// aparece). Com uma conexão já no fluxo, ela segue e a tela vê a recusa
    /// a mais: um nó de outra conta não derruba um pareamento legítimo.
    fn refused_at_gate(self: &Arc<Self>, id: u64, why: super::pairing::Refusal) {
        let code = format!("refused:{}", why.code());
        let busy = match lock(&self.pairing).as_ref() {
            Some(a) if a.id == id => a.inflight > 0 || a.control.is_some(),
            _ => return,
        };
        if busy {
            self.pairing_event(id, Side::Respond, Phase::Refused { code });
        } else {
            self.end(id, Err(code));
        }
    }

    /// Uma conexão de pareamento que o portão entregou.
    fn respond(self: &Arc<Self>, id: u64, peer: PeerInfo, stream: UnixStream) {
        let window = {
            let mut slot = lock(&self.pairing);
            match slot.as_mut() {
                Some(a) if a.id == id && a.window.is_some() => {
                    a.inflight += 1;
                    a.window.clone()
                }
                _ => None,
            }
        };
        let (Some(window), Ok(core)) = (window, self.core()) else {
            return;
        };
        let me = match self.me_running() {
            Ok(me) => me,
            Err(e) => return self.end(id, Err(e)),
        };
        let peer_confirmed = || self.pairing_event(id, Side::Respond, Phase::PeerConfirmed);
        let label = self.label();
        let ctx = Ctx {
            key: &core.key,
            me: &me,
            peer: &peer,
            store: &core.pairings,
            confirm_timeout: flow::CONFIRM_TIMEOUT,
            hello_timeout: flow::HELLO_TIMEOUT,
            on_peer_confirm: Some(&peer_confirmed),
            label: label.as_deref(),
        };
        let r = flow::respond(&window, &ctx, stream, |sas, vp, control| {
            self.sas(id, Side::Respond, sas, vp, control)
        });
        // Só a conexão que tomou a janela (a msg 1 dela entrou) acaba a
        // tentativa. Uma a mais na mesma janela, o WhoIs que o fluxo recusa
        // ou a que caiu antes de uma msg 1 inteira não derrubam a que está
        // no fluxo (regra do T3); com a janela ainda aberta, ela segue.
        let extra = {
            let mut slot = lock(&self.pairing);
            match slot.as_mut() {
                Some(a) if a.id == id => {
                    a.inflight = a.inflight.saturating_sub(1);
                    let busy = a.inflight > 0 || a.control.is_some();
                    let open = window.is_open();
                    match &r {
                        Err(Failure::Refused(_) | Failure::BeforeMsg1(_)) => busy || open,
                        Err(Failure::WindowClosed | Failure::WindowExpired) => busy,
                        _ => false,
                    }
                }
                // A tentativa já acabou: esta é uma a mais.
                _ => r.is_err(),
            }
        };
        match r.map_err(|f| f.code()) {
            Err(code) if extra => self.pairing_event(id, Side::Respond, Phase::Refused { code }),
            r => self.end(id, r),
        }
    }

    fn sas(&self, id: u64, side: Side, sas: super::noise::Sas, peer: &flow::Met, control: Control) {
        if let Some(a) = lock(&self.pairing).as_mut().filter(|a| a.id == id) {
            a.control = Some(control);
        }
        self.pairing_event(
            id,
            side,
            Phase::Sas {
                code: sas.to_string(),
                peer_name: peer.name().map(str::to_string),
                peer_label: peer.label.map(str::to_string),
                peer_login: Some(peer.login().to_string()),
            },
        );
    }

    /// Disca o aparelho `host` (o nome que a outra tela mostra) para parear.
    pub fn pair_dial(self: &Arc<Self>, host: &str) -> Result<u64, String> {
        self.core()?;
        self.me_running()?;
        let host = host.trim().to_string();
        if host.is_empty() || host.len() > 253 {
            return Err("bad_host".into());
        }
        let dialer = lock(&self.dialer).clone().ok_or("not_running")?;
        let id = self.begin(Side::Initiate, None)?;
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("tailnet-pair-dial".into())
            .spawn(move || {
                let r = me.initiate(id, &*dialer, &host);
                let cancelled = lock(&me.pairing)
                    .as_ref()
                    .is_some_and(|a| a.id == id && a.cancelled);
                me.end(
                    id,
                    r.map_err(|e| if cancelled { "cancelled".into() } else { e }),
                );
            });
        if spawned.is_err() {
            self.end(id, Err("spawn".into()));
        }
        Ok(id)
    }

    fn initiate(
        self: &Arc<Self>,
        id: u64,
        dialer: &dyn Dialer,
        host: &str,
    ) -> Result<Device, String> {
        let core = self.core()?;
        let me = self.me_running()?;
        let (peer, fd) = dialer
            .dial(host, GATE_PORT)
            .map_err(|e| format!("dial:{e}"))?;
        let mut stream = UnixStream::from(fd);
        {
            let mut slot = lock(&self.pairing);
            match slot.as_mut() {
                Some(a) if a.id == id && !a.cancelled => {
                    a.conn = Some(stream.try_clone().map_err(|e| format!("io:{}", e.kind()))?);
                }
                _ => return Err("cancelled".into()),
            }
        }
        std::io::Write::write_all(&mut stream, &[PAIR_PREFACE])
            .map_err(|e| format!("channel:io:{}", e.kind()))?;
        let peer_confirmed = || self.pairing_event(id, Side::Initiate, Phase::PeerConfirmed);
        let label = self.label();
        let ctx = Ctx {
            key: &core.key,
            me: &me,
            peer: &peer,
            store: &core.pairings,
            confirm_timeout: flow::CONFIRM_TIMEOUT,
            hello_timeout: flow::HELLO_TIMEOUT,
            on_peer_confirm: Some(&peer_confirmed),
            label: label.as_deref(),
        };
        flow::initiate(&ctx, stream, |sas, vp, control| {
            self.sas(id, Side::Initiate, sas, vp, control)
        })
        .map_err(|f| f.code())
    }

    /// Confirma o SAS da tentativa `id` (só depois do SAS).
    pub fn pair_confirm(self: &Arc<Self>, id: u64) -> Result<(), String> {
        self.core()?;
        let slot = lock(&self.pairing);
        let a = slot.as_ref().filter(|a| a.id == id).ok_or("no_attempt")?;
        a.control.as_ref().ok_or("no_sas")?.confirm();
        Ok(())
    }

    /// Cancela a tentativa `id`, em qualquer fase. O fim chega pelo evento.
    pub fn pair_cancel(self: &Arc<Self>, id: u64) -> Result<(), String> {
        self.core()?;
        self.cancel_attempt(id)
    }

    /// O miolo do `pair_cancel`, sem abrir o núcleo (o `stop` e o desligar
    /// da flag cancelam também).
    fn cancel_attempt(self: &Arc<Self>, id: u64) -> Result<(), String> {
        let ends_now = {
            let mut slot = lock(&self.pairing);
            let a = slot.as_mut().filter(|a| a.id == id).ok_or("no_attempt")?;
            a.cancelled = true;
            if let Some(c) = &a.control {
                c.cancel();
                return Ok(());
            }
            if let Some(conn) = &a.conn {
                let _ = conn.shutdown(std::net::Shutdown::Both);
            }
            match &a.window {
                // Uma conexão no handshake: a janela a derruba e o fluxo
                // acaba em `cancelled`.
                Some(w) if a.inflight > 0 => {
                    w.close();
                    false
                }
                Some(_) => true,
                // Quem disca ainda no `dial` (sem conexão): o auxiliar pode
                // levar até o prazo do `dial` para voltar, e a tela não
                // espera (gate do T7a). A tentativa acaba agora; o `dial`
                // que voltar depois acha outra (ou nenhuma) no lugar e larga
                // a conexão sem um byte (`initiate`).
                None => a.conn.is_none(),
            }
        };
        if ends_now {
            self.end(id, Err("cancelled".into()));
        }
        Ok(())
    }
}

#[path = "service_ui.rs"]
mod ui;

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
