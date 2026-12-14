//! Permissões do Mac (Configurações → "Permissões do Mac"): o estado que o
//! macOS dá de cada permissão, o painel exato dos Ajustes e o pedido nativo
//! das duas que têm um (microfone e notificações).
//!
//! Só leitura do sistema: nenhuma leitura dispara pedido. O que o macOS não
//! informa fica `Unknown`, nunca chutado. Fora do macOS o relatório é vazio.

#[cfg(target_os = "macos")]
mod macos;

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
    /// Panes vivos abertos antes do último `Granted` de FullDiskAccess visto
    /// nesta execução (o acesso não vale para eles). Vazio se nunca transitou.
    pub stale_panes: Vec<SessionId>,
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
        PermissionId::LocalNetwork => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork"
        }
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

/// `AVAuthorizationStatus`: 0 não perguntado, 1 restrito, 2 negado, 3 ok.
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

/// `kSecCodeSignatureAdhoc`.
const SIGNATURE_ADHOC: u32 = 0x0002;

/// Flags da assinatura do próprio app → assinatura local. Sem flags (sem
/// assinatura ou ilegível) conta como local: é o lado conservador.
pub fn local_from_flags(flags: Option<u32>) -> bool {
    flags.is_none_or(|f| f & SIGNATURE_ADHOC != 0)
}

/// O último estado visto do acesso total ao disco e o instante em que ele
/// passou a `Granted` nesta execução.
#[derive(Default)]
pub struct FullDiskWatch {
    last: Option<PermissionState>,
    granted_at: Option<Instant>,
}

impl FullDiskWatch {
    pub const fn new() -> Self {
        Self {
            last: None,
            granted_at: None,
        }
    }

    /// Anota a leitura. Só a passagem de um estado visto não-`Granted` para
    /// `Granted` marca o instante; a primeira leitura não é passagem.
    pub fn observe(&mut self, state: PermissionState, now: Instant) -> Option<Instant> {
        if state == PermissionState::Granted
            && self.last.is_some_and(|l| l != PermissionState::Granted)
        {
            self.granted_at = Some(now);
        }
        self.last = Some(state);
        self.granted_at
    }
}

static FULL_DISK: Mutex<FullDiskWatch> = Mutex::new(FullDiskWatch::new());

/// Os panes cujo processo subiu antes de `granted_at` (`None` = antes desta
/// execução, religado do daemon).
pub fn stale_panes(
    granted_at: Option<Instant>,
    spawns: &[(SessionId, Option<Instant>)],
) -> Vec<SessionId> {
    let Some(granted_at) = granted_at else {
        return Vec::new();
    };
    spawns
        .iter()
        .filter(|(_, started)| started.is_none_or(|t| t < granted_at))
        .map(|(id, _)| *id)
        .collect()
}

/// Os panes que o acesso total ao disco liberado agora não alcança, sem
/// ler o sistema de novo (o instante é o da última leitura).
pub fn stale_now(spawns: &[(SessionId, Option<Instant>)]) -> Vec<SessionId> {
    let watch = FULL_DISK.lock().unwrap_or_else(|e| e.into_inner());
    stale_panes(watch.granted_at, spawns)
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
    watch: &mut FullDiskWatch,
    now: Instant,
    spawns: &[(SessionId, Option<Instant>)],
) -> PermissionsReport {
    let fda = states
        .iter()
        .find(|(id, _)| *id == PermissionId::FullDiskAccess)
        .map(|(_, s)| *s);
    let granted_at = match fda {
        Some(s) => watch.observe(s, now),
        None => None,
    };
    PermissionsReport {
        items: states
            .into_iter()
            .map(|(id, state)| PermissionStatus { id, state })
            .collect(),
        local_signature,
        stale_panes: stale_panes(granted_at, spawns),
    }
}

/// O estado agora. Bloqueia (até ~2 s no centro de avisos): chamar fora da
/// main thread.
pub fn status(spawns: &[(SessionId, Option<Instant>)]) -> PermissionsReport {
    #[cfg(target_os = "macos")]
    let (states, local) = (
        ORDER.iter().map(|&id| (id, macos::read(id))).collect(),
        macos::local_signature(),
    );
    #[cfg(not(target_os = "macos"))]
    let (states, local) = (Vec::new(), false);
    let mut watch = FULL_DISK.lock().unwrap_or_else(|e| e.into_inner());
    report_from(states, local, &mut watch, Instant::now(), spawns)
}

/// Abre o painel dos Ajustes desta permissão.
pub fn open(id: PermissionId) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return macos::open_url(settings_url(id));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};
    use std::time::Duration;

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
        for (id, pane) in [
            (PermissionId::AppData, "Privacy_FilesAndFolders"),
            (PermissionId::ScreenCapture, "Privacy_ScreenCapture"),
            (PermissionId::Microphone, "Privacy_Microphone"),
            (PermissionId::LocalNetwork, "Privacy_LocalNetwork"),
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
        assert_eq!(w.observe(PermissionState::Granted, t1), Some(t1));
        // Seguir liberado não move o instante.
        assert_eq!(
            w.observe(PermissionState::Granted, t1 + Duration::from_secs(5)),
            Some(t1)
        );
        // Unknown → Granted também conta, e a última passagem vale.
        let t2 = t1 + Duration::from_secs(10);
        w.observe(PermissionState::Unknown, t2);
        let t3 = t2 + Duration::from_secs(1);
        assert_eq!(w.observe(PermissionState::Granted, t3), Some(t3));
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
        assert_eq!(stale_panes(Some(grant), &spawns), vec![before, reattached]);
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
            stale_panes(Some(grant), &[(old, Some(t0)), (agent, Some(t0))]),
            vec![old, agent]
        );
        let fresh = SessionId::new_v4();
        let after = [
            (agent, Some(t0)),
            (fresh, Some(grant + Duration::from_secs(1))),
        ];
        assert_eq!(stale_panes(Some(grant), &after), vec![agent]);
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
        let mut w = FullDiskWatch::new();
        let r = report_from(states(PermissionState::Denied), true, &mut w, t0, &spawns);
        assert_eq!(
            r.items.iter().map(|i| i.id).collect::<Vec<_>>(),
            ORDER.to_vec()
        );
        assert!(r.local_signature);
        assert!(r.stale_panes.is_empty());
        let r = report_from(
            states(PermissionState::Granted),
            true,
            &mut w,
            t0 + Duration::from_secs(1),
            &spawns,
        );
        assert_eq!(r.stale_panes, vec![pane]);
    }

    #[test]
    fn empty_report_outside_macos() {
        let mut w = FullDiskWatch::new();
        let r = report_from(Vec::new(), false, &mut w, Instant::now(), &[]);
        assert_eq!(
            r,
            PermissionsReport {
                items: Vec::new(),
                local_signature: false,
                stale_panes: Vec::new(),
            }
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(status(&[]), r);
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
