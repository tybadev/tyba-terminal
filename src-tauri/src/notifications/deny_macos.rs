//! O aviso do prompt nativo com o botão "Negar", pelo `UNUserNotificationCenter`
//! (só macOS). O plugin de notificação não tem botão de ação no desktop, então
//! só este aviso sai por aqui; os outros seguem pelo plugin.
//!
//! - [`register`] (no `setup`) põe o delegate e a categoria [`deny::CATEGORY_ID`]
//!   com a ação [`deny::ACTION_ID`];
//! - [`post`] mostra o aviso com um token novo de [`deny::tokens`];
//! - o delegate, no clique em "Negar", troca o token pela sessão e chama o
//!   `on_deny` do registro numa thread à parte. Quem confere o estado da
//!   sessão e escreve o `Esc` é o core (`lib.rs`), não este módulo.
//!
//! Sem bundle (dev fora do `.app`) ou sem permissão do sistema, [`post`]
//! devolve `None` e o aviso sai pelo plugin, sem botão.

use std::sync::OnceLock;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread};
use objc2_foundation::{NSArray, NSBundle, NSError, NSObjectProtocol, NSSet, NSString};
use objc2_user_notifications::{
    UNMutableNotificationContent, UNNotification, UNNotificationAction,
    UNNotificationActionOptions, UNNotificationCategory, UNNotificationCategoryOptions,
    UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSound, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};
use tauri::{AppHandle, Manager};

use super::deny;
use crate::session::SessionId;

type OnDeny = fn(&AppHandle, SessionId);

static REGISTERED: OnceLock<(AppHandle, OnDeny)> = OnceLock::new();

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "TybaDenyNotificationDelegate"]
    struct DenyDelegate;

    unsafe impl NSObjectProtocol for DenyDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for DenyDelegate {
        /// Com o app na frente o sistema calaria o aviso; quem decide se ele
        /// sai (sessão na tela) já decidiu antes de postar.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            handler: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            handler.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            handler: &DynBlock<dyn Fn()>,
        ) {
            // Pânico não atravessa o ObjC: vira log, e o sistema recebe o
            // `handler` de qualquer jeito.
            let caught =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_response(response)));
            if caught.is_err() {
                eprintln!("[tyba] resposta ao aviso entrou em pânico; ignorada");
            }
            handler.call(());
        }
    }
);

impl DenyDelegate {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        // SAFETY: `NSObject` tem `init` como inicializador designado e a
        // classe não tem ivars a preparar.
        unsafe { msg_send![super(this), init] }
    }
}

fn on_response(response: &UNNotificationResponse) {
    let Some((app, on_deny)) = REGISTERED.get() else {
        return;
    };
    let action = response.actionIdentifier().to_string();
    if action != deny::ACTION_ID {
        // Clique no corpo: o mesmo de hoje (o app vem para a frente e a volta
        // de foco leva à sessão do aviso). Fechar o aviso não faz nada.
        // SAFETY: constante do framework, imutável e viva o processo inteiro.
        if action == unsafe { UNNotificationDefaultActionIdentifier }.to_string() {
            if let Some(main) = app.get_webview_window("main") {
                let _ = main.set_focus();
            }
        }
        return;
    }
    let identifier = response.notification().request().identifier().to_string();
    let Some(session) =
        deny::parse_request_identifier(&identifier).and_then(|token| deny::tokens().redeem(token))
    else {
        eprintln!("[tyba] Negar de um aviso que já não vale: nada a fazer");
        return;
    };
    let (app, on_deny) = (app.clone(), *on_deny);
    // Fora da thread do delegate: o core pega travas e escreve no PTY.
    let spawned = std::thread::Builder::new()
        .name("tyba-notif-deny".into())
        .spawn(move || on_deny(&app, session));
    if let Err(e) = spawned {
        eprintln!("[tyba] Negar do aviso de {session} não rodou: {e}");
    }
}

/// Tira da Central os avisos cujos tokens foram anulados: o botão "Negar"
/// deles já não faria nada.
pub fn withdraw(tokens: &[uuid::Uuid]) {
    if REGISTERED.get().is_none() {
        return;
    }
    let Some(center) = center() else {
        return;
    };
    let ids: Vec<_> = tokens
        .iter()
        .map(|t| NSString::from_str(&deny::request_identifier(*t)))
        .collect();
    center.removeDeliveredNotificationsWithIdentifiers(&NSArray::from_retained_slice(&ids));
}

fn center() -> Option<Retained<UNUserNotificationCenter>> {
    // Sem bundle o centro de avisos derruba o processo (ver `permission`).
    NSBundle::mainBundle().bundleIdentifier()?;
    Some(UNUserNotificationCenter::currentNotificationCenter())
}

/// O rótulo do botão no idioma do app (o webview manda).
static LABEL: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);

fn install_category(center: &UNUserNotificationCenter) {
    let label = LABEL
        .lock()
        .clone()
        .unwrap_or_else(|| deny::DEFAULT_LABEL.to_string());
    let action = UNNotificationAction::actionWithIdentifier_title_options(
        &NSString::from_str(deny::ACTION_ID),
        &NSString::from_str(&label),
        // Sem `Foreground`: negar não traz o app para a frente.
        UNNotificationActionOptions::empty(),
    );
    let category = UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &NSString::from_str(deny::CATEGORY_ID),
        &NSArray::from_retained_slice(&[action]),
        &NSArray::new(),
        UNNotificationCategoryOptions::empty(),
    );
    center.setNotificationCategories(&NSSet::from_retained_slice(&[category]));
}

/// Põe o delegate e a categoria. Uma vez, no `setup`.
pub fn register(app: AppHandle, on_deny: OnDeny) {
    let Some(center) = center() else {
        return;
    };
    if REGISTERED.set((app, on_deny)).is_err() {
        return;
    }
    // O delegate do centro é referência fraca: o objeto vive o app inteiro.
    let delegate = Box::leak(Box::new(DenyDelegate::new()));
    center.setDelegate(Some(ProtocolObject::from_ref(&**delegate)));
    install_category(&center);
}

/// Troca o rótulo do botão (idioma do app). Avisos já na tela ficam com o
/// rótulo de quando saíram.
pub fn set_label(raw: &str) {
    let Some(label) = deny::sanitize_label(raw) else {
        return;
    };
    *LABEL.lock() = Some(label);
    if REGISTERED.get().is_some() {
        if let Some(center) = center() {
            install_category(&center);
        }
    }
}

/// Mostra o aviso do prompt nativo da sessão com o botão "Negar". `None` =
/// não dá por aqui (sem registro, sem bundle ou sem permissão do sistema):
/// quem chama manda pelo plugin, sem botão.
pub fn post(
    title: &str,
    body: &str,
    sound: Option<&str>,
    session: SessionId,
) -> Option<Result<(), String>> {
    REGISTERED.get()?;
    let center = center()?;
    if super::permission::current() != Some(super::permission::NotifyPermission::Granted) {
        return None;
    }
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(title));
    content.setBody(&NSString::from_str(body));
    content.setCategoryIdentifier(&NSString::from_str(deny::CATEGORY_ID));
    if let Some(name) = sound {
        content.setSound(Some(&UNNotificationSound::soundNamed(&NSString::from_str(
            name,
        ))));
    }
    let token = deny::tokens().issue(session);
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSString::from_str(&deny::request_identifier(token)),
        &content,
        None,
    );
    let done = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: o sistema entrega um `NSError` válido ou nulo durante a
        // chamada do bloco.
        if let Some(error) = unsafe { error.as_ref() } {
            eprintln!("[tyba] aviso com Negar de {session} falhou: {error}");
        }
    });
    center.addNotificationRequest_withCompletionHandler(&request, Some(&done));
    Some(Ok(()))
}
