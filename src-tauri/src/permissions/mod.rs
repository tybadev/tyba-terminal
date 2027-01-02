//! Permissões do Mac (Configurações → "Permissões do Mac"): o estado que o
//! macOS dá de cada permissão, o painel exato dos Ajustes e o pedido nativo
//! das duas que têm um (microfone e notificações).
//!
//! Só leitura do sistema: nenhuma leitura dispara pedido. O que o macOS não
//! informa fica `Unknown`, nunca chutado. Fora do macOS o relatório é vazio.

pub mod helper;
#[cfg(target_os = "macos")]
mod helper_macos;
#[cfg(target_os = "macos")]
mod macos;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::session::SessionId;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum PermissionId {
    FullDiskAccess,
    Notifications,
    AppData,
    ScreenCapture,
    Microphone,
    LocalNetwork,
    DeveloperTools,
}

/// A ordem da tela: recomendadas primeiro.
pub const ORDER: [PermissionId; 7] = [
    PermissionId::FullDiskAccess,
    PermissionId::Notifications,
    PermissionId::AppData,
    PermissionId::ScreenCapture,
    PermissionId::Microphone,
    PermissionId::LocalNetwork,
    PermissionId::DeveloperTools,
];

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum PermissionState {
    Granted,
    Denied,
    NotAsked,
    /// O macOS não informa.
    Unknown,
    /// O macOS não informa e o dono disse que ligou ([`set_confirmed`]). Nunca
    /// é uma leitura: qualquer leitura de verdade passa na frente.
    Confirmed,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct PermissionStatus {
    pub id: PermissionId,
    pub state: PermissionState,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct PermissionsReport {
    /// Vazio fora do macOS; na ordem de [`ORDER`].
    pub items: Vec<PermissionStatus>,
    /// Assinatura ad-hoc ou nenhuma: a liberação do TCC some no próximo build.
    pub local_signature: bool,
    /// O 1Password está instalado (o contêiner de grupo dele existe): a linha
    /// de Dados de outros apps explica o `op` e as duas linhas a ligar.
    pub onepassword: bool,
    /// Panes vivos abertos antes da última passagem de FullDiskAccess a
    /// `Granted`, vista nesta execução ou na
    /// virada de uma execução para a outra ([`Grant`]). Vazio se nunca passou.
    /// O acesso vale por processo: comando novo nesses panes já nasce com ele;
    /// o que já rodava (o shell, o agente) só ao reabrir.
    pub stale_panes: Vec<SessionId>,
    /// As que aceitam "Já liguei" ([`CONFIRMABLE`]).
    pub confirmable: &'static [PermissionId],
}

/// O painel dos Ajustes de cada permissão. URL fixa por id: nada que vem do
/// webview vira URL.
pub fn settings_url(id: PermissionId) -> &'static str {
    match id {
        PermissionId::FullDiskAccess => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"
        }
        PermissionId::Notifications => {
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension"
        }
        PermissionId::AppData => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders"
        }
        PermissionId::ScreenCapture => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
        }
        PermissionId::Microphone => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
        }
        // Rede local não tem âncora: a extensão dos Ajustes do macOS 27 traz
        // as outras `Privacy_*` daqui, mas não uma dela. Abre Privacidade e
        // Segurança inteiro, em vez de um link morto.
        PermissionId::LocalNetwork => "x-apple.systempreferences:com.apple.preference.security",
        PermissionId::DeveloperTools => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_DevTools"
        }
    }
}

/// Resultado de abrir um caminho que só o acesso total ao disco libera, na
/// ordem da sonda: o primeiro conclusivo decide.
pub fn full_disk_from_probes(
    probes: impl IntoIterator<Item = std::io::Result<()>>,
) -> PermissionState {
    for probe in probes {
        match probe {
            Ok(()) => return PermissionState::Granted,
            // EPERM e EACCES chegam os dois como `PermissionDenied`.
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return PermissionState::Denied
            }
            Err(_) => continue,
        }
    }
    PermissionState::Unknown
}

pub fn from_notify(
    p: Option<crate::notifications::permission::NotifyPermission>,
) -> PermissionState {
    use crate::notifications::permission::NotifyPermission;
    match p {
        Some(NotifyPermission::Granted) => PermissionState::Granted,
        Some(NotifyPermission::Denied) => PermissionState::Denied,
        Some(NotifyPermission::NotDetermined) => PermissionState::NotAsked,
        None => PermissionState::Unknown,
    }
}

/// `AVAuthorizationStatus` e `EPDeveloperToolStatus` (mesmos valores): 0 não
/// perguntado, 1 restrito, 2 negado, 3 ok.
pub fn from_av_status(status: isize) -> PermissionState {
    match status {
        0 => PermissionState::NotAsked,
        3 => PermissionState::Granted,
        1 | 2 => PermissionState::Denied,
        _ => PermissionState::Unknown,
    }
}

/// `CGPreflightScreenCaptureAccess`: o macOS não separa "não perguntado".
pub fn from_screen_preflight(granted: bool) -> PermissionState {
    if granted {
        PermissionState::Granted
    } else {
        PermissionState::Denied
    }
}

/// O contêiner de grupo do 1Password (app, `op` e agente SSH), relativo à
/// home. Ver se a pasta existe é um `stat` na pasta-mãe, que o macOS não
/// protege; abrir algo dentro dela é o que passa pelo TCC.
pub const ONEPASSWORD_CONTAINER: &str = "Library/Group Containers/2BUA8C4S2C.com.1password";

/// O arquivo que o `op` lê para falar com o app (`op account list --debug`
/// mostra o `operation not permitted` nele quando falta a liberação).
pub const ONEPASSWORD_SETTINGS: &str =
    "Library/Application Support/1Password/Data/settings/settings.json";

/// Resultado de abrir (sem ler) o arquivo do 1Password: aberto é liberado,
/// EPERM/EACCES é negado; qualquer outra coisa (arquivo que não existe, por
/// exemplo) não diz nada.
pub fn app_data_from_probe(probe: std::io::Result<()>) -> PermissionState {
    match probe {
        Ok(()) => PermissionState::Granted,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => PermissionState::Denied,
        Err(_) => PermissionState::Unknown,
    }
}

/// A última sonda de Dados de outros apps, feita só por clique em "Ligar"
/// ([`open`]). A leitura de cada segundo devolve isto e nunca abre o arquivo:
/// a abertura é o que faz o macOS mostrar o pedido de "acessar dados de
/// outros apps", e esse pedido só pode aparecer quando o dono clica. Vale até
/// o app fechar; revogado nos Ajustes, só o próximo clique vê.
static APP_DATA: Mutex<PermissionState> = Mutex::new(PermissionState::Unknown);

/// O estado de Dados de outros apps visto no último clique.
pub fn app_data_last() -> PermissionState {
    *APP_DATA.lock().unwrap_or_else(|e| e.into_inner())
}

/// `kSecCodeSignatureAdhoc`.
const SIGNATURE_ADHOC: u32 = 0x0002;

/// Flags da assinatura do próprio app → assinatura local. Sem flags (sem
/// assinatura ou ilegível) conta como local: é o lado conservador.
pub fn local_from_flags(flags: Option<u32>) -> bool {
    flags.is_none_or(|f| f & SIGNATURE_ADHOC != 0)
}

/// Quando o acesso total ao disco passou a `Granted`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Grant {
    /// Nesta execução, neste instante.
    At(Instant),
    /// Antes desta execução (a última leitura gravada, de uma execução
    /// anterior, era não-`Granted`): o processo novo já nasceu com o acesso,
    /// então só os panes religados do daemon ficaram sem ele.
    BeforeRun,
}

/// O último estado visto do acesso total ao disco (desta execução ou, na
/// primeira leitura, o gravado em disco) e a última passagem a `Granted`.
#[derive(Default)]
pub struct FullDiskWatch {
    /// `Some(true)`: era `Granted`.
    last: Option<bool>,
    /// A primeira leitura desta execução ainda não aconteceu.
    from_disk: bool,
    /// Instante da leitura anotada por último: uma leitura que começou antes
    /// dela chega atrasada e é ignorada.
    last_at: Option<Instant>,
    grant: Option<Grant>,
}

impl FullDiskWatch {
    pub const fn new() -> Self {
        Self {
            last: None,
            from_disk: false,
            last_at: None,
            grant: None,
        }
    }

    /// Começa do último estado gravado por uma execução anterior.
    pub fn seeded(last_granted: Option<bool>) -> Self {
        Self {
            last: last_granted,
            from_disk: last_granted.is_some(),
            ..Self::new()
        }
    }

    /// Anota a leitura que começou em `now`. Só a passagem de um estado visto
    /// não-`Granted` para `Granted` marca; a primeira leitura de todas não é
    /// passagem. Leitura mais velha que a última anotada não muda nada.
    pub fn observe(&mut self, state: PermissionState, now: Instant) -> Option<Grant> {
        if self.last_at.is_some_and(|t| now < t) {
            return self.grant;
        }
        let granted = state == PermissionState::Granted;
        if granted && self.last == Some(false) {
            self.grant = Some(if self.from_disk {
                Grant::BeforeRun
            } else {
                Grant::At(now)
            });
        }
        self.last = Some(granted);
        self.from_disk = false;
        self.last_at = Some(now);
        self.grant
    }

    /// O que gravar para a próxima execução.
    fn last_granted(&self) -> Option<bool> {
        self.last
    }
}

/// O watch desta execução; `None` até a primeira leitura (que carrega o
/// gravado em disco).
static FULL_DISK: Mutex<Option<FullDiskWatch>> = Mutex::new(None);

/// O arquivo, na pasta de dados do app, com o último estado visto do acesso
/// total ao disco: sobrevive ao "Encerrar e reabrir" que o macOS oferece.
const FULL_DISK_FILE: &str = "permissions-full-disk";

/// O último estado gravado. Sem arquivo, ilegível, symlink ou conteúdo
/// estranho: `None` (como se fosse a primeira leitura de todas).
fn load_last_granted(dir: &Path) -> Option<bool> {
    use std::io::Read;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(dir.join(FULL_DISK_FILE)).ok()?;
    let mut text = String::new();
    file.take(64).read_to_string(&mut text).ok()?;
    match text.trim() {
        "granted" => Some(true),
        "not_granted" => Some(false),
        _ => None,
    }
}

/// Grava o estado (atômico, `0600`; o `rename` troca um symlink no lugar em
/// vez de segui-lo).
fn save_last_granted(dir: &Path, granted: bool) {
    let body = if granted {
        "granted\n"
    } else {
        "not_granted\n"
    };
    if let Err(e) = crate::session::write_private(dir, FULL_DISK_FILE, body) {
        eprintln!(
            "tyba: estado do acesso total ao disco não gravou ({:?})",
            e.kind()
        );
    }
}

/// Anota a leitura no watch desta execução, carregando e gravando o estado
/// em `dir` (a pasta de dados; `None`: só memória).
fn observe_full_disk(
    slot: &mut Option<FullDiskWatch>,
    dir: Option<&Path>,
    state: PermissionState,
    now: Instant,
) -> Option<Grant> {
    let first = slot.is_none();
    let watch = slot.get_or_insert_with(|| FullDiskWatch::seeded(dir.and_then(load_last_granted)));
    let before = watch.last_granted();
    let grant = watch.observe(state, now);
    let after = watch.last_granted();
    if let (Some(dir), Some(granted)) = (dir, after) {
        if first || before != after {
            save_last_granted(dir, granted);
        }
    }
    grant
}

/// Os panes cujo processo subiu antes da liberação (`None` = antes desta
/// execução, religado do daemon).
pub fn stale_panes(
    grant: Option<Grant>,
    spawns: &[(SessionId, Option<Instant>)],
) -> Vec<SessionId> {
    let Some(grant) = grant else {
        return Vec::new();
    };
    spawns
        .iter()
        .filter(|(_, started)| match (grant, started) {
            (_, None) => true,
            (Grant::At(at), Some(t)) => *t < at,
            (Grant::BeforeRun, Some(_)) => false,
        })
        .map(|(id, _)| *id)
        .collect()
}

/// Os panes que o acesso total ao disco liberado agora não alcança, sem
/// ler o sistema de novo (vale a última leitura).
pub fn stale_now(spawns: &[(SessionId, Option<Instant>)]) -> Vec<SessionId> {
    let slot = FULL_DISK.lock().unwrap_or_else(|e| e.into_inner());
    stale_panes(slot.as_ref().and_then(|w| w.grant), spawns)
}

/// Um "Reabrir" de cada vez: o segundo clique espera o primeiro acabar e
/// então recalcula a lista (que já não tem os reabertos), em vez de dois
/// laços trocarem o mesmo pane e deixarem um shell vivo sem pane.
pub static REOPENING: Mutex<()> = Mutex::new(());

/// Confere de novo, logo antes de reabrir: a sessão existe
/// (`Some(agente na frente)`), segue no layout e não tem agente na frente.
pub fn may_reopen(foreground_agent: Option<bool>, in_layout: bool) -> bool {
    foreground_agent == Some(false) && in_layout
}

/// O que "Reabrir os N panes" fez.
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct ReopenReport {
    pub reopened: u32,
    pub skipped_agents: u32,
}

/// Separa os panes velhos: os que reabrem e quantos ficam por ter agente na
/// frente (`true`).
pub fn split_reopen(panes: impl IntoIterator<Item = (SessionId, bool)>) -> (Vec<SessionId>, u32) {
    let mut reopen = Vec::new();
    let mut skipped = 0;
    for (id, agent) in panes {
        if agent {
            skipped += 1;
        } else {
            reopen.push(id);
        }
    }
    (reopen, skipped)
}

/// Monta o relatório a partir das leituras (em [`ORDER`]) e anota a do disco.
fn report_from(
    states: Vec<(PermissionId, PermissionState)>,
    local_signature: bool,
    onepassword: bool,
    slot: &mut Option<FullDiskWatch>,
    dir: Option<&Path>,
    now: Instant,
    spawns: &[(SessionId, Option<Instant>)],
) -> PermissionsReport {
    let fda = states
        .iter()
        .find(|(id, _)| *id == PermissionId::FullDiskAccess)
        .map(|(_, s)| *s);
    let grant = match fda {
        Some(s) => observe_full_disk(slot, dir, s, now),
        None => None,
    };
    PermissionsReport {
        items: states
            .into_iter()
            .map(|(id, state)| PermissionStatus { id, state })
            .collect(),
        local_signature,
        onepassword,
        stale_panes: stale_panes(grant, spawns),
        confirmable: CONFIRMABLE,
    }
}

/// O estado agora. Bloqueia (até ~2 s no centro de avisos): chamar fora da
/// main thread. `data_dir`: onde fica o último estado do acesso total ao
/// disco entre execuções.
pub fn status(
    spawns: &[(SessionId, Option<Instant>)],
    data_dir: Option<&Path>,
) -> PermissionsReport {
    // Antes das leituras: duas chamadas ao mesmo tempo não anotam a mais
    // velha por cima da mais nova (ver [`FullDiskWatch::observe`]).
    let now = Instant::now();
    #[cfg(target_os = "macos")]
    let (states, local, onepassword) = (
        ORDER.iter().map(|&id| (id, macos::read(id))).collect(),
        macos::local_signature(),
        macos::onepassword_installed(),
    );
    #[cfg(not(target_os = "macos"))]
    let (states, local, onepassword) = (Vec::new(), false, false);
    let mut slot = FULL_DISK.lock().unwrap_or_else(|e| e.into_inner());
    report_from(states, local, onepassword, &mut slot, data_dir, now, spawns)
}

/// Só esta permissão, para a releitura a cada segundo da janelinha
/// ([`helper`]): a do disco também é anotada, e os panes velhos saem dela.
pub fn status_of(
    id: PermissionId,
    spawns: &[(SessionId, Option<Instant>)],
    data_dir: Option<&Path>,
) -> PermissionsReport {
    let now = Instant::now();
    #[cfg(target_os = "macos")]
    let states = vec![(id, macos::read(id))];
    #[cfg(not(target_os = "macos"))]
    let states = {
        let _ = id;
        Vec::new()
    };
    let mut slot = FULL_DISK.lock().unwrap_or_else(|e| e.into_inner());
    report_from(states, false, false, &mut slot, data_dir, now, spawns)
}

/// Abre o painel dos Ajustes desta permissão. Em Dados de outros apps, antes
/// sonda o arquivo do 1Password (ver [`APP_DATA`]): só aqui, no clique, e
/// nunca na releitura. Com o pedido do macOS na tela a sonda espera a
/// resposta; os Ajustes abrem depois, para a linha do "1Password for Safari".
pub fn open(id: PermissionId) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if id == PermissionId::AppData {
            let state = macos::probe_app_data();
            *APP_DATA.lock().unwrap_or_else(|e| e.into_inner()) = state;
        }
        macos::open_url(settings_url(id))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = id;
        Err("só no macOS".into())
    }
}

/// O pedido nativo: só microfone e notificações têm um.
pub fn request(id: PermissionId) -> Result<PermissionState, String> {
    match id {
        PermissionId::Microphone | PermissionId::Notifications => {}
        _ => return Err("o macOS não tem pedido para esta permissão".into()),
    }
    #[cfg(target_os = "macos")]
    return macos::request(id);
    #[cfg(not(target_os = "macos"))]
    Err("só no macOS".into())
}

/// As três recomendadas, que o convite da primeira abertura mostra (quadro
/// M3).
pub const RECOMMENDED: [PermissionId; 3] = [
    PermissionId::FullDiskAccess,
    PermissionId::Notifications,
    PermissionId::AppData,
];

/// A chave (tabela `settings`) que diz que o convite já foi decidido.
pub const INVITE_SHOWN_KEY: &str = "permissions.invite_shown";

/// Mostrar o convite? Só se nunca foi decidido e falta alguma recomendada.
/// "O macOS não informa" conta como faltando (o quadro dá "Ligar" a Dados de
/// outros apps). Fora do macOS o relatório é vazio: nunca.
pub fn invite_due(shown: bool, items: &[PermissionStatus]) -> bool {
    !shown
        && items
            .iter()
            .any(|i| RECOMMENDED.contains(&i.id) && i.state != PermissionState::Granted)
}

/// O convite ainda está por decidir: o banco é o do disco e a chave não foi
/// gravada. Barato, sem ler o sistema: quem chama confere isto antes de
/// [`status`]. Banco caído para a memória não guarda a chave entre aberturas,
/// então conta como decidido (o convite voltaria a cada abertura).
pub fn invite_pending(store: &crate::session::store::Store) -> bool {
    store.is_on_disk()
        && store
            .get_setting(INVITE_SHOWN_KEY)
            .is_ok_and(|v| v.is_none_or(|v| v.is_empty()))
}

/// Decide o convite uma vez só: a primeira leitura no Mac grava a chave,
/// mostre ou não ("Agora não" não volta a perguntar). Sem conseguir gravar
/// no disco, não mostra: melhor perder o convite que repeti-lo a cada
/// abertura. Fora do macOS (relatório vazio) nada é gravado.
pub fn take_invite(store: &crate::session::store::Store, items: &[PermissionStatus]) -> bool {
    if items.is_empty() || !invite_pending(store) {
        return false;
    }
    store.set_setting(INVITE_SHOWN_KEY, "1").is_ok() && invite_due(false, items)
}

/// A chave (tabela `settings`) do pedido de acesso total ao disco em aberto:
/// o macOS encerra e reabre o app ao conceder, e a janelinha morre antes de
/// mostrar "Pronto". Guarda quando foi pedido (segundos Unix); vazia, nada em
/// aberto.
pub const FULL_DISK_PENDING_KEY: &str = "permissions.full_disk_pending";

/// Quanto o pedido em aberto vale, em segundos (7 dias): passado disso, o aviso
/// já não responde a nada que o dono acabou de fazer.
const PENDING_MAX_AGE: u64 = 7 * 24 * 60 * 60;

/// A abertura desta execução já conferiu o pedido: janela nova depois dela não
/// avisa.
static NOTICE_CHECKED: AtomicBool = AtomicBool::new(false);

/// Uma decisão por vez: a seção lendo junto com a abertura daria dois avisos.
static PENDING: Mutex<()> = Mutex::new(());

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn flag(store: &crate::session::store::Store, key: &str) -> bool {
    store
        .get_setting(key)
        .is_ok_and(|v| v.is_some_and(|v| !v.is_empty()))
}

fn full_disk_granted(items: &[PermissionStatus]) -> bool {
    items
        .iter()
        .any(|i| i.id == PermissionId::FullDiskAccess && i.state == PermissionState::Granted)
}

/// O dono foi ligar o acesso total ao disco: guarda quando pediu.
pub fn mark_full_disk_pending(store: &crate::session::store::Store) {
    mark_pending(store, unix_now());
}

fn mark_pending(store: &crate::session::store::Store, now: u64) {
    let _one = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let _ = store.set_setting(FULL_DISK_PENDING_KEY, &now.to_string());
}

/// A seção ou a janelinha mostrou o acesso concedido: baixa o pedido, seja de
/// qual execução for, e não há mais o que avisar na abertura.
pub fn settle_full_disk(store: &crate::session::store::Store, items: &[PermissionStatus]) {
    if !full_disk_granted(items) {
        return;
    }
    let _one = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if flag(store, FULL_DISK_PENDING_KEY) {
        let _ = store.set_setting(FULL_DISK_PENDING_KEY, "");
    }
}

/// Na abertura: avisar que o acesso total ao disco pedido antes foi concedido?
/// `Some` uma vez só, com quantos panes abriram antes do acesso. `read` só roda
/// com pedido em aberto e dentro do prazo ([`PENDING_MAX_AGE`]); ainda sem o
/// acesso, o pedido continua ("Encerrar depois"). Sem conseguir apagar a
/// chave, não avisa: o aviso voltaria a cada abertura.
pub fn take_full_disk_notice(
    store: &crate::session::store::Store,
    read: impl FnOnce() -> PermissionsReport,
) -> Option<u32> {
    take_notice(store, &NOTICE_CHECKED, unix_now(), read)
}

fn take_notice(
    store: &crate::session::store::Store,
    checked: &AtomicBool,
    now: u64,
    read: impl FnOnce() -> PermissionsReport,
) -> Option<u32> {
    let _one = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if checked.swap(true, Ordering::AcqRel) || !flag(store, FULL_DISK_PENDING_KEY) {
        return None;
    }
    let asked_at = store
        .get_setting(FULL_DISK_PENDING_KEY)
        .ok()?
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if now.saturating_sub(asked_at) > PENDING_MAX_AGE {
        let _ = store.set_setting(FULL_DISK_PENDING_KEY, "");
        return None;
    }
    let report = read();
    if !full_disk_granted(&report.items) {
        return None;
    }
    store.set_setting(FULL_DISK_PENDING_KEY, "").ok()?;
    Some(report.stale_panes.len() as u32)
}

/// As permissões sem nenhuma forma de leitura: só nelas vale a palavra do dono
/// ("Já liguei"). Dados de outros apps fica fora: o clique em "Ligar" sonda.
pub const CONFIRMABLE: &[PermissionId] = &[PermissionId::LocalNetwork];

/// A chave (tabela `settings`) de "o dono disse que ligou", por permissão.
fn confirmed_key(id: PermissionId) -> String {
    let id = serde_json::to_value(id).unwrap_or_default();
    format!("permissions.confirmed.{}", id.as_str().unwrap_or_default())
}

/// "Já liguei" (`true`) ou "Desfazer" (`false`), só nas [`CONFIRMABLE`]. Banco
/// caído para a memória não guarda a resposta entre aberturas: erro, em vez de
/// um "Confirmado" que some.
pub fn set_confirmed(
    store: &crate::session::store::Store,
    id: PermissionId,
    confirmed: bool,
) -> Result<(), String> {
    if !CONFIRMABLE.contains(&id) {
        return Err("o TYBA confere esta permissão sozinho".into());
    }
    if !store.is_on_disk() {
        return Err("o banco do TYBA não está no disco".into());
    }
    store
        .set_setting(&confirmed_key(id), if confirmed { "1" } else { "" })
        .map_err(|e| e.to_string())
}

/// Troca "o macOS não informa" por "confirmado por você" nas [`CONFIRMABLE`]
/// que o dono confirmou. Leitura de verdade (`Granted` ou `Denied`) vence e
/// apaga a confirmação gravada, para ela não voltar noutra execução.
pub fn apply_confirmed(store: &crate::session::store::Store, items: &mut [PermissionStatus]) {
    for item in items {
        let key = confirmed_key(item.id);
        match item.state {
            PermissionState::Unknown if CONFIRMABLE.contains(&item.id) && flag(store, &key) => {
                item.state = PermissionState::Confirmed;
            }
            PermissionState::Granted | PermissionState::Denied if flag(store, &key) => {
                let _ = store.set_setting(&key, "");
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};
    use std::time::Duration;

    fn item(id: PermissionId, state: PermissionState) -> PermissionStatus {
        PermissionStatus { id, state }
    }

    fn recommended(
        fda: PermissionState,
        notify: PermissionState,
        app: PermissionState,
    ) -> Vec<PermissionStatus> {
        vec![
            item(PermissionId::FullDiskAccess, fda),
            item(PermissionId::Notifications, notify),
            item(PermissionId::AppData, app),
            item(PermissionId::Microphone, PermissionState::NotAsked),
        ]
    }

    #[test]
    fn invite_only_when_a_recommended_one_is_missing() {
        use PermissionState::*;
        assert!(invite_due(false, &recommended(Denied, Granted, Granted)));
        assert!(invite_due(false, &recommended(Granted, NotAsked, Granted)));
        // Sem API de leitura conta como faltando.
        assert!(invite_due(false, &recommended(Granted, Granted, Unknown)));
        // As três prontas: as de "quando precisar" não chamam o convite.
        assert!(!invite_due(false, &recommended(Granted, Granted, Granted)));
        // Já decidido, nunca mais.
        assert!(!invite_due(true, &recommended(Denied, Denied, Unknown)));
        // Fora do macOS o relatório é vazio.
        assert!(!invite_due(false, &[]));
    }

    /// O convite só vale com o banco do disco.
    fn disk_store() -> (tempfile::TempDir, crate::session::store::Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::session::store::Store::open(&dir.path().join("tyba.db")).unwrap();
        (dir, store)
    }

    #[test]
    fn invite_is_decided_once_and_persisted() {
        use crate::session::store::Store;
        use PermissionState::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let store = Store::open(&path).unwrap();
        assert!(invite_pending(&store));
        let missing = recommended(Denied, Granted, Unknown);
        assert!(take_invite(&store, &missing));
        assert_eq!(
            store.get_setting(INVITE_SHOWN_KEY).unwrap().as_deref(),
            Some("1")
        );
        assert!(!take_invite(&store, &missing), "só na primeira abertura");
        drop(store);
        // Reabrir o app: a chave ficou no disco.
        let reopened = Store::open(&path).unwrap();
        assert!(!invite_pending(&reopened));
        assert!(!take_invite(&reopened, &missing));
    }

    #[test]
    fn invite_never_shows_on_a_memory_store() {
        use crate::session::store::Store;
        use PermissionState::*;
        // O `open_store` cai para a memória quando o banco do disco não abre:
        // a chave sumiria ao fechar e o convite voltaria a cada abertura.
        let store = Store::open_in_memory().unwrap();
        assert!(!invite_pending(&store));
        assert!(!take_invite(&store, &recommended(Denied, Granted, Unknown)));
    }

    #[test]
    fn invite_not_due_still_counts_as_the_first_opening() {
        use PermissionState::*;
        let (_dir, store) = disk_store();
        assert!(!take_invite(
            &store,
            &recommended(Granted, Granted, Granted)
        ));
        // Revogar depois não traz o convite de volta: mora na seção.
        assert!(!take_invite(&store, &recommended(Denied, Granted, Granted)));
    }

    #[test]
    fn invite_off_the_mac_touches_nothing() {
        let (_dir, store) = disk_store();
        assert!(!take_invite(&store, &[]));
        assert_eq!(store.get_setting(INVITE_SHOWN_KEY).unwrap(), None);
        assert!(invite_pending(&store));
    }

    fn disk_report(state: PermissionState, stale: usize) -> PermissionsReport {
        PermissionsReport {
            items: vec![item(PermissionId::FullDiskAccess, state)],
            local_signature: false,
            onepassword: false,
            stale_panes: (0..stale).map(|_| SessionId::new_v4()).collect(),
            confirmable: CONFIRMABLE,
        }
    }

    /// A abertura de uma execução nova (a trava de "já conferiu" começa solta).
    fn boot_notice(
        store: &crate::session::store::Store,
        now: u64,
        read: impl FnOnce() -> PermissionsReport,
    ) -> Option<u32> {
        take_notice(store, &AtomicBool::new(false), now, read)
    }

    const ASKED: u64 = 1_800_000_000;

    #[test]
    fn full_disk_granted_across_the_restart_is_told_once() {
        use crate::session::store::Store;
        use PermissionState::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let store = Store::open(&path).unwrap();
        // Sem pedido, nem lê o sistema.
        assert_eq!(
            boot_notice(&store, ASKED, || panic!("leu sem pedido")),
            None
        );
        mark_pending(&store, ASKED);
        drop(store);

        // O macOS encerrou e reabriu o app; ainda desligado, o pedido segue.
        let store = Store::open(&path).unwrap();
        let checked = AtomicBool::new(false);
        assert_eq!(
            take_notice(&store, &checked, ASKED, || disk_report(Denied, 0)),
            None
        );
        // Janela nova na mesma execução não é abertura: não avisa.
        assert_eq!(
            take_notice(&store, &checked, ASKED, || panic!("leu fora da abertura")),
            None
        );
        // Abertura seguinte, concedido: avisa com os panes velhos, uma vez só.
        assert_eq!(
            boot_notice(&store, ASKED, || disk_report(Granted, 2)),
            Some(2)
        );
        assert_eq!(boot_notice(&store, ASKED, || panic!("já avisou")), None);
    }

    #[test]
    fn full_disk_notice_without_stale_panes_counts_zero() {
        let (_dir, store) = disk_store();
        mark_pending(&store, ASKED);
        assert_eq!(
            boot_notice(&store, ASKED, || disk_report(PermissionState::Granted, 0)),
            Some(0)
        );
    }

    #[test]
    fn full_disk_seen_granted_in_any_run_leaves_no_notice() {
        use crate::session::store::Store;
        use PermissionState::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let store = Store::open(&path).unwrap();
        mark_pending(&store, ASKED);
        settle_full_disk(&store, &disk_report(Denied, 0).items);
        assert!(flag(&store, FULL_DISK_PENDING_KEY));
        drop(store);
        // Execução que não pediu nada: a seção mostra concedido e baixa.
        let store = Store::open(&path).unwrap();
        settle_full_disk(&store, &disk_report(Granted, 0).items);
        assert!(!flag(&store, FULL_DISK_PENDING_KEY));
        assert_eq!(boot_notice(&store, ASKED, || panic!("já mostrado")), None);
    }

    #[test]
    fn full_disk_pending_expires_after_seven_days() {
        use PermissionState::*;
        let (_dir, store) = disk_store();
        mark_pending(&store, ASKED);
        assert_eq!(
            boot_notice(&store, ASKED + PENDING_MAX_AGE, || disk_report(Granted, 0)),
            Some(0),
            "no limite ainda vale"
        );
        mark_pending(&store, ASKED);
        assert_eq!(
            boot_notice(&store, ASKED + PENDING_MAX_AGE + 1, || panic!("venceu")),
            None
        );
        assert!(!flag(&store, FULL_DISK_PENDING_KEY), "vencido é apagado");
    }

    #[test]
    fn confirmed_by_the_user_only_fills_a_missing_reading() {
        use crate::session::store::Store;
        use PermissionState::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        let store = Store::open(&path).unwrap();
        set_confirmed(&store, PermissionId::LocalNetwork, true).unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        let apply = |state| {
            let mut items = [item(PermissionId::LocalNetwork, state)];
            apply_confirmed(&store, &mut items);
            items[0].state
        };
        assert_eq!(apply(Unknown), Confirmed);
        set_confirmed(&store, PermissionId::LocalNetwork, false).unwrap();
        assert_eq!(apply(Unknown), Unknown);
        assert_eq!(serde_json::to_string(&Confirmed).unwrap(), "\"confirmed\"");
    }

    #[test]
    fn only_permissions_without_any_reading_can_be_confirmed() {
        use PermissionState::*;
        let (_dir, store) = disk_store();
        for id in ORDER {
            assert_eq!(
                set_confirmed(&store, id, true).is_ok(),
                id == PermissionId::LocalNetwork,
                "{id:?}"
            );
        }
        // Confirmação gravada por uma versão anterior não vale mais.
        store
            .set_setting(&confirmed_key(PermissionId::AppData), "1")
            .unwrap();
        let mut items = [item(PermissionId::AppData, Unknown)];
        apply_confirmed(&store, &mut items);
        assert_eq!(items[0].state, Unknown);
    }

    #[test]
    fn a_real_reading_erases_the_confirmation_across_runs() {
        use crate::session::store::Store;
        use PermissionState::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tyba.db");
        for reading in [Granted, Denied] {
            let store = Store::open(&path).unwrap();
            set_confirmed(&store, PermissionId::LocalNetwork, true).unwrap();
            let mut items = [item(PermissionId::LocalNetwork, reading)];
            apply_confirmed(&store, &mut items);
            assert_eq!(items[0].state, reading);
            drop(store);
            let store = Store::open(&path).unwrap();
            let mut items = [item(PermissionId::LocalNetwork, Unknown)];
            apply_confirmed(&store, &mut items);
            assert_eq!(items[0].state, Unknown);
        }
    }

    #[test]
    fn confirming_on_a_memory_store_is_an_error() {
        let store = crate::session::store::Store::open_in_memory().unwrap();
        assert!(set_confirmed(&store, PermissionId::LocalNetwork, true).is_err());
        assert!(!flag(&store, &confirmed_key(PermissionId::LocalNetwork)));
    }

    /// `EPDeveloperToolStatus` (e o -1 de quando a classe não carrega).
    #[test]
    fn developer_tool_status_maps_to_a_state() {
        use PermissionState::*;
        for (status, state) in [
            (-1, Unknown),
            (0, NotAsked),
            (1, Denied),
            (2, Denied),
            (3, Granted),
            (4, Unknown),
        ] {
            assert_eq!(from_av_status(status), state, "{status}");
        }
    }

    #[test]
    fn serializes_snake_case() {
        assert_eq!(
            serde_json::to_string(&PermissionId::FullDiskAccess).unwrap(),
            "\"full_disk_access\""
        );
        assert_eq!(
            serde_json::from_str::<PermissionId>("\"developer_tools\"").unwrap(),
            PermissionId::DeveloperTools
        );
        assert_eq!(
            serde_json::to_string(&PermissionState::NotAsked).unwrap(),
            "\"not_asked\""
        );
    }

    #[test]
    fn every_id_opens_a_fixed_settings_pane() {
        assert_eq!(
            settings_url(PermissionId::FullDiskAccess),
            "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"
        );
        assert_eq!(
            settings_url(PermissionId::Notifications),
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension"
        );
        // Sem âncora conhecida: o painel geral.
        assert_eq!(
            settings_url(PermissionId::LocalNetwork),
            "x-apple.systempreferences:com.apple.preference.security"
        );
        for (id, pane) in [
            (PermissionId::AppData, "Privacy_FilesAndFolders"),
            (PermissionId::ScreenCapture, "Privacy_ScreenCapture"),
            (PermissionId::Microphone, "Privacy_Microphone"),
            (PermissionId::DeveloperTools, "Privacy_DevTools"),
        ] {
            assert_eq!(
                settings_url(id),
                format!("x-apple.systempreferences:com.apple.preference.security?{pane}")
            );
        }
    }

    #[test]
    fn full_disk_probe_takes_the_first_conclusive_answer() {
        let missing = || Err(Error::from(ErrorKind::NotFound));
        assert_eq!(
            full_disk_from_probes([missing(), Ok(())]),
            PermissionState::Granted
        );
        assert_eq!(
            full_disk_from_probes([Err(Error::from_raw_os_error(libc_eperm())), Ok(())]),
            PermissionState::Denied
        );
        assert_eq!(
            full_disk_from_probes([Err(Error::from(ErrorKind::PermissionDenied))]),
            PermissionState::Denied
        );
        assert_eq!(
            full_disk_from_probes([missing(), missing()]),
            PermissionState::Unknown
        );
        assert_eq!(full_disk_from_probes([]), PermissionState::Unknown);
    }

    /// EPERM é 1 em todo Unix; no Windows o teste usa o `ErrorKind` direto.
    fn libc_eperm() -> i32 {
        if cfg!(unix) {
            1
        } else {
            5 // ERROR_ACCESS_DENIED
        }
    }

    #[test]
    fn maps_native_states() {
        use crate::notifications::permission::NotifyPermission;
        assert_eq!(
            from_notify(Some(NotifyPermission::Granted)),
            PermissionState::Granted
        );
        assert_eq!(
            from_notify(Some(NotifyPermission::Denied)),
            PermissionState::Denied
        );
        assert_eq!(
            from_notify(Some(NotifyPermission::NotDetermined)),
            PermissionState::NotAsked
        );
        assert_eq!(from_notify(None), PermissionState::Unknown);

        assert_eq!(from_av_status(0), PermissionState::NotAsked);
        assert_eq!(from_av_status(1), PermissionState::Denied);
        assert_eq!(from_av_status(2), PermissionState::Denied);
        assert_eq!(from_av_status(3), PermissionState::Granted);
        assert_eq!(from_av_status(9), PermissionState::Unknown);

        assert_eq!(from_screen_preflight(true), PermissionState::Granted);
        assert_eq!(from_screen_preflight(false), PermissionState::Denied);
    }

    #[test]
    fn ad_hoc_or_unreadable_signature_is_local() {
        assert!(local_from_flags(None));
        assert!(local_from_flags(Some(0x0002)));
        // ad-hoc + linker-signed, o que o `cargo build` deixa.
        assert!(local_from_flags(Some(0x0002 | 0x2_0000)));
        // Developer ID ou "TYBA Local" com runtime: sem o bit ad-hoc.
        assert!(!local_from_flags(Some(0x1_0000)));
        assert!(!local_from_flags(Some(0)));
    }

    #[test]
    fn only_a_seen_transition_to_granted_marks_the_instant() {
        let t0 = Instant::now();
        let mut w = FullDiskWatch::new();
        // Já liberado na primeira leitura: não é passagem.
        assert_eq!(w.observe(PermissionState::Granted, t0), None);

        let mut w = FullDiskWatch::new();
        assert_eq!(w.observe(PermissionState::Denied, t0), None);
        let t1 = t0 + Duration::from_secs(5);
        assert_eq!(w.observe(PermissionState::Granted, t1), Some(Grant::At(t1)));
        // Seguir liberado não move o instante.
        assert_eq!(
            w.observe(PermissionState::Granted, t1 + Duration::from_secs(5)),
            Some(Grant::At(t1))
        );
        // Unknown → Granted também conta, e a última passagem vale.
        let t2 = t1 + Duration::from_secs(10);
        w.observe(PermissionState::Unknown, t2);
        let t3 = t2 + Duration::from_secs(1);
        assert_eq!(w.observe(PermissionState::Granted, t3), Some(Grant::At(t3)));
    }

    /// Duas leituras ao mesmo tempo: a que começou antes e chega depois não
    /// desfaz a mais nova (senão a próxima `Granted` marcaria de novo).
    #[test]
    fn a_late_older_reading_is_ignored() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let mut w = FullDiskWatch::seeded(Some(false));
        w.observe(PermissionState::Denied, t0);
        let t2 = t1 + Duration::from_secs(1);
        assert_eq!(w.observe(PermissionState::Granted, t2), Some(Grant::At(t2)));
        // A leitura de t1 (ainda Denied) chega atrasada.
        assert_eq!(w.observe(PermissionState::Denied, t1), Some(Grant::At(t2)));
        let t3 = t2 + Duration::from_secs(1);
        assert_eq!(w.observe(PermissionState::Granted, t3), Some(Grant::At(t2)));
    }

    /// "Encerrar e reabrir" do macOS: a execução anterior gravou não-`Granted`
    /// e a primeira leitura desta é `Granted` — só os religados do daemon
    /// ficaram sem o acesso; os que esta execução abriu já nasceram com ele.
    #[test]
    fn the_grant_survives_a_relaunch_through_the_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = Instant::now();
        let mut slot = None;
        // Primeira de todas, sem arquivo: Denied é gravado.
        assert_eq!(
            observe_full_disk(&mut slot, Some(dir.path()), PermissionState::Denied, t0),
            None
        );
        assert_eq!(load_last_granted(dir.path()), Some(false));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(FULL_DISK_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Execução nova (outro slot): Granted logo na primeira leitura.
        let mut slot = None;
        let t1 = t0 + Duration::from_secs(30);
        let grant = observe_full_disk(&mut slot, Some(dir.path()), PermissionState::Granted, t1);
        assert_eq!(grant, Some(Grant::BeforeRun));
        assert_eq!(load_last_granted(dir.path()), Some(true));
        let (reattached, booted) = (SessionId::new_v4(), SessionId::new_v4());
        let spawns = [
            (reattached, None),
            (booted, Some(t0 + Duration::from_secs(29))),
        ];
        assert_eq!(stale_panes(grant, &spawns), vec![reattached]);

        // Mais uma execução, já liberado: nada a marcar.
        let mut slot = None;
        assert_eq!(
            observe_full_disk(&mut slot, Some(dir.path()), PermissionState::Granted, t1),
            None
        );
    }

    #[test]
    fn first_reading_ever_granted_marks_nothing_and_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let mut slot = None;
        let t0 = Instant::now();
        assert_eq!(
            observe_full_disk(&mut slot, Some(dir.path()), PermissionState::Granted, t0),
            None
        );
        assert_eq!(load_last_granted(dir.path()), Some(true));
    }

    /// Arquivo estranho ou symlink no lugar conta como sem arquivo.
    #[test]
    fn odd_or_linked_state_file_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FULL_DISK_FILE), "talvez").unwrap();
        assert_eq!(load_last_granted(dir.path()), None);
        #[cfg(unix)]
        {
            let other = dir.path().join("other");
            std::fs::write(&other, "not_granted\n").unwrap();
            std::fs::remove_file(dir.path().join(FULL_DISK_FILE)).unwrap();
            std::os::unix::fs::symlink(&other, dir.path().join(FULL_DISK_FILE)).unwrap();
            assert_eq!(load_last_granted(dir.path()), None);
            // Gravar troca o link por um arquivo, sem escrever no alvo.
            save_last_granted(dir.path(), true);
            assert_eq!(std::fs::read_to_string(&other).unwrap(), "not_granted\n");
            assert_eq!(load_last_granted(dir.path()), Some(true));
        }
    }

    #[test]
    fn reopen_rechecks_each_pane() {
        assert!(may_reopen(Some(false), true));
        assert!(!may_reopen(None, true), "a sessão sumiu");
        assert!(!may_reopen(Some(false), false), "saiu do layout");
        assert!(!may_reopen(Some(true), true), "agente na frente");
    }

    #[test]
    fn stale_panes_started_before_the_grant() {
        let t0 = Instant::now();
        let grant = t0 + Duration::from_secs(10);
        let before = SessionId::new_v4();
        let after = SessionId::new_v4();
        let reattached = SessionId::new_v4();
        let spawns = [
            (before, Some(t0)),
            (after, Some(grant + Duration::from_secs(1))),
            (reattached, None),
        ];
        assert_eq!(
            stale_panes(Some(Grant::At(grant)), &spawns),
            vec![before, reattached]
        );
        assert!(stale_panes(None, &spawns).is_empty());
    }

    #[test]
    fn reopen_leaves_agents_alone() {
        let (a, b, c) = (
            SessionId::new_v4(),
            SessionId::new_v4(),
            SessionId::new_v4(),
        );
        let (reopen, skipped) = split_reopen([(a, false), (b, true), (c, false)]);
        assert_eq!(reopen, vec![a, c]);
        assert_eq!(skipped, 1);
    }

    /// Reabrir troca o pane por um processo novo: o velho sai da lista (a
    /// sessão foi descartada) e o novo subiu depois da liberação.
    #[test]
    fn a_reopened_pane_leaves_stale() {
        let t0 = Instant::now();
        let grant = t0 + Duration::from_secs(10);
        let old = SessionId::new_v4();
        let agent = SessionId::new_v4();
        assert_eq!(
            stale_panes(
                Some(Grant::At(grant)),
                &[(old, Some(t0)), (agent, Some(t0))]
            ),
            vec![old, agent]
        );
        let fresh = SessionId::new_v4();
        let after = [
            (agent, Some(t0)),
            (fresh, Some(grant + Duration::from_secs(1))),
        ];
        assert_eq!(stale_panes(Some(Grant::At(grant)), &after), vec![agent]);
    }

    #[test]
    fn report_keeps_order_and_watches_full_disk() {
        let t0 = Instant::now();
        let pane = SessionId::new_v4();
        let spawns = [(pane, Some(t0))];
        let states = |fda| {
            ORDER
                .iter()
                .map(|&id| {
                    let s = if id == PermissionId::FullDiskAccess {
                        fda
                    } else {
                        PermissionState::Unknown
                    };
                    (id, s)
                })
                .collect::<Vec<_>>()
        };
        let mut w = None;
        let r = report_from(
            states(PermissionState::Denied),
            true,
            false,
            &mut w,
            None,
            t0,
            &spawns,
        );
        assert_eq!(
            r.items.iter().map(|i| i.id).collect::<Vec<_>>(),
            ORDER.to_vec()
        );
        assert!(r.local_signature);
        assert!(r.stale_panes.is_empty());
        let r = report_from(
            states(PermissionState::Granted),
            true,
            false,
            &mut w,
            None,
            t0 + Duration::from_secs(1),
            &spawns,
        );
        assert_eq!(r.stale_panes, vec![pane]);
    }

    #[test]
    fn empty_report_outside_macos() {
        let mut w = None;
        let r = report_from(Vec::new(), false, false, &mut w, None, Instant::now(), &[]);
        assert_eq!(
            r,
            PermissionsReport {
                items: Vec::new(),
                local_signature: false,
                onepassword: false,
                stale_panes: Vec::new(),
                confirmable: CONFIRMABLE,
            }
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(status(&[], None), r);
    }

    #[test]
    fn app_data_probe_maps_open_result_to_state() {
        assert_eq!(app_data_from_probe(Ok(())), PermissionState::Granted);
        // O TCC devolve EPERM; EACCES cai no mesmo `PermissionDenied`.
        assert_eq!(
            app_data_from_probe(Err(Error::from_raw_os_error(libc_eperm()))),
            PermissionState::Denied
        );
        assert_eq!(
            app_data_from_probe(Err(Error::from(ErrorKind::PermissionDenied))),
            PermissionState::Denied
        );
        // Sem o arquivo (1Password sem conta, versão outra): sem leitura.
        assert_eq!(
            app_data_from_probe(Err(Error::from(ErrorKind::NotFound))),
            PermissionState::Unknown
        );
        assert_eq!(
            app_data_from_probe(Err(Error::from(ErrorKind::Other))),
            PermissionState::Unknown
        );
    }

    #[test]
    fn request_refuses_permissions_without_a_native_prompt() {
        for id in [
            PermissionId::FullDiskAccess,
            PermissionId::AppData,
            PermissionId::ScreenCapture,
            PermissionId::LocalNetwork,
            PermissionId::DeveloperTools,
        ] {
            assert!(request(id).is_err());
        }
    }
}
