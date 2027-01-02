//! As leituras e pedidos nativos do macOS. Nenhuma leitura dispara pedido.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{ns_string, NSBundle, NSError, NSString, NSURL};

use super::{PermissionId, PermissionState};
use crate::notifications::permission;

/// Quanto o pedido nativo espera a resposta do dono.
const ASK_TIMEOUT: Duration = Duration::from_secs(120);

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
}

#[link(name = "AVFoundation", kind = "framework")]
extern "C" {
    static AVMediaTypeAudio: &'static NSString;
}

// Só para carregar a classe `EPDeveloperTool` (macOS 10.15+).
#[link(name = "ExecutionPolicy", kind = "framework")]
extern "C" {}

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecCodeInfoFlags: *const c_void;
    fn SecCodeCopySelf(flags: u32, code: *mut *const c_void) -> i32;
    fn SecCodeCopySigningInformation(
        code: *const c_void,
        flags: u32,
        info: *mut *const c_void,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: *const c_void, kind: isize, value: *mut c_void) -> bool;
    fn CFRelease(cf: *const c_void);
}

pub fn read(id: PermissionId) -> PermissionState {
    match id {
        PermissionId::FullDiskAccess => full_disk(),
        PermissionId::Notifications => super::from_notify(permission::current()),
        // SAFETY: só lê o estado; não pede nada.
        PermissionId::ScreenCapture => {
            super::from_screen_preflight(unsafe { CGPreflightScreenCaptureAccess() })
        }
        PermissionId::Microphone => super::from_av_status(microphone_status()),
        // Só o que o último clique em "Ligar" viu; ler aqui faria o macOS
        // pedir sozinho (ver `APP_DATA`).
        PermissionId::AppData => super::app_data_last(),
        // Sem API de leitura: não chutar.
        PermissionId::LocalNetwork => PermissionState::Unknown,
        PermissionId::DeveloperTools => super::from_av_status(developer_tool_status()),
    }
}

/// `EPDeveloperToolStatus` deste processo. Um objeto por leitura: cada um
/// abre a própria conexão com o sistema.
fn developer_tool_status() -> isize {
    let Some(cls) = AnyClass::get(c"EPDeveloperTool") else {
        return -1;
    };
    // SAFETY: `+new` devolve o objeto retido (ou nil) e `-authorizationStatus`
    // um `NSInteger`; só lê, não pede.
    unsafe {
        let tool: Option<Retained<AnyObject>> = msg_send![cls, new];
        tool.map_or(-1, |t| msg_send![&*t, authorizationStatus])
    }
}

/// Abre e fecha (sem ler) caminhos que só o acesso total ao disco libera.
fn full_disk() -> PermissionState {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return PermissionState::Unknown;
    };
    let probes = [
        home.join("Library/Application Support/com.apple.TCC/TCC.db"),
        home.join("Library/Safari"),
    ];
    super::full_disk_from_probes(probes.iter().map(|p| std::fs::File::open(p).map(|_| ())))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Só ver se a pasta do 1Password existe: sem abrir nada dentro dela.
pub fn onepassword_installed() -> bool {
    home().is_some_and(|h| h.join(super::ONEPASSWORD_CONTAINER).is_dir())
}

/// Abre e fecha (sem ler) o arquivo que o `op` lê no contêiner do 1Password.
/// Pode mostrar o pedido do macOS e esperar a resposta: só no clique.
pub fn probe_app_data() -> PermissionState {
    if !onepassword_installed() {
        return PermissionState::Unknown;
    }
    let Some(home) = home() else {
        return PermissionState::Unknown;
    };
    let path = home
        .join(super::ONEPASSWORD_CONTAINER)
        .join(super::ONEPASSWORD_SETTINGS);
    super::app_data_from_probe(std::fs::File::open(path).map(|_| ()))
}

fn av_capture_device() -> Option<&'static AnyClass> {
    AnyClass::get(c"AVCaptureDevice")
}

fn microphone_status() -> isize {
    let Some(cls) = av_capture_device() else {
        return -1;
    };
    // SAFETY: `+authorizationStatusForMediaType:` recebe um `AVMediaType`
    // (NSString) e devolve um `NSInteger`; só lê.
    unsafe { msg_send![cls, authorizationStatusForMediaType: AVMediaTypeAudio] }
}

/// Ad-hoc ou sem assinatura (ou ilegível): a liberação do TCC não sobrevive ao
/// próximo build.
pub fn local_signature() -> bool {
    super::local_from_flags(signing_flags())
}

fn signing_flags() -> Option<u32> {
    // kSecCSSigningInformation
    const SIGNING_INFORMATION: u32 = 1 << 1;
    // kCFNumberSInt64Type
    const SINT64: isize = 4;
    let mut code: *const c_void = std::ptr::null();
    // SAFETY: chamadas do Security/CoreFoundation com ponteiros de saída
    // válidos; cada objeto copiado é solto uma vez, o valor do dicionário
    // não é nosso (get rule).
    unsafe {
        if SecCodeCopySelf(0, &mut code) != 0 || code.is_null() {
            return None;
        }
        let mut info: *const c_void = std::ptr::null();
        let status = SecCodeCopySigningInformation(code, SIGNING_INFORMATION, &mut info);
        CFRelease(code);
        if status != 0 || info.is_null() {
            return None;
        }
        let value = CFDictionaryGetValue(info, kSecCodeInfoFlags);
        let mut flags: i64 = 0;
        let ok =
            !value.is_null() && CFNumberGetValue(value, SINT64, (&mut flags as *mut i64).cast());
        CFRelease(info);
        ok.then_some(flags as u32)
    }
}

pub fn open_url(url: &str) -> Result<(), String> {
    let url = NSURL::URLWithString(&NSString::from_str(url)).ok_or("URL inválida")?;
    if NSWorkspace::sharedWorkspace().openURL(&url) {
        Ok(())
    } else {
        Err("o macOS não abriu os Ajustes".into())
    }
}

pub fn request(id: PermissionId) -> Result<PermissionState, String> {
    match id {
        PermissionId::Microphone => request_microphone(),
        PermissionId::Notifications => request_notifications(),
        _ => Err("o macOS não tem pedido para esta permissão".into()),
    }
}

/// Sem bundle (ou sem a frase do Info.plist) o TCC derruba o processo.
fn has_usage_description(key: &NSString) -> bool {
    let bundle = NSBundle::mainBundle();
    bundle.bundleIdentifier().is_some() && bundle.objectForInfoDictionaryKey(key).is_some()
}

fn request_microphone() -> Result<PermissionState, String> {
    if !has_usage_description(ns_string!("NSMicrophoneUsageDescription")) {
        return Err("sem NSMicrophoneUsageDescription no app".into());
    }
    let cls = av_capture_device().ok_or("AVFoundation indisponível")?;
    let (tx, rx) = mpsc::channel();
    let block = RcBlock::new(move |granted: Bool| {
        let _ = tx.send(granted.as_bool());
    });
    // SAFETY: `+requestAccessForMediaType:completionHandler:` recebe o
    // `AVMediaType` e um bloco `void (^)(BOOL)`, que o sistema copia.
    let _: () = unsafe {
        msg_send![cls, requestAccessForMediaType: AVMediaTypeAudio, completionHandler: &*block]
    };
    let _ = rx.recv_timeout(ASK_TIMEOUT);
    Ok(super::from_av_status(microphone_status()))
}

fn request_notifications() -> Result<PermissionState, String> {
    use objc2_user_notifications::{UNAuthorizationOptions, UNUserNotificationCenter};

    NSBundle::mainBundle()
        .bundleIdentifier()
        .ok_or("sem bundle: o centro de avisos não responde")?;
    let (tx, rx) = mpsc::channel();
    let block = RcBlock::new(move |_granted: Bool, _err: *mut NSError| {
        let _ = tx.send(());
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &block,
        );
    let _ = rx.recv_timeout(ASK_TIMEOUT);
    Ok(super::from_notify(permission::current()))
}
