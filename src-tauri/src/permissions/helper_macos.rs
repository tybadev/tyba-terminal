//! O nativo da janelinha das permissões ([`super::helper`]): onde estão os
//! Ajustes do Sistema, o painel que não ativa o TYBA e o arraste do
//! TYBA.app.

use std::ffi::c_void;
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, NSObject, ProtocolObject, Sel};
use objc2::{
    define_class, msg_send, sel, AllocAnyThread, ClassType, MainThreadMarker, MainThreadOnly,
};
use objc2_app_kit::{
    NSApplication, NSColor, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession,
    NSDraggingSource, NSEvent, NSEventModifierFlags, NSEventType, NSPanel, NSRunningApplication,
    NSScreen, NSWindow, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{
    ns_string, NSArray, NSBundle, NSObjectProtocol, NSPoint, NSProcessInfo, NSRect, NSSize, NSURL,
};

use super::helper::{top_origin, Rect, Settings};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGWindowOwnerPID: *const c_void;
    static kCGWindowLayer: *const c_void;
    static kCGWindowBounds: *const c_void;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *const c_void;
    fn CGRectMakeWithDictionaryRepresentation(dict: *const c_void, rect: *mut NSRect) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: *const c_void, kind: isize, value: *mut c_void) -> bool;
    fn CFRelease(cf: *const c_void);
}

fn to_rect(r: NSRect) -> Rect {
    Rect {
        x: r.origin.x,
        y: r.origin.y,
        w: r.size.width,
        h: r.size.height,
    }
}

/// Os Ajustes do Sistema agora: se rodam, a janela à vista, a parte visível
/// da tela dela e se são o app da frente. Só na main thread (`None` fora
/// dela).
pub fn observe() -> Option<Settings> {
    let mtm = MainThreadMarker::new()?;
    let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(ns_string!(
        "com.apple.systempreferences"
    ));
    let Some(pid) = apps
        .firstObject()
        .filter(|a| !a.isTerminated())
        .map(|a| a.processIdentifier())
    else {
        return Some(Settings::Gone);
    };
    let Some(frame) = settings_window_frame(pid) else {
        return Some(Settings::Hidden);
    };
    let front = NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .is_some_and(|a| a.processIdentifier() == pid);
    Some(Settings::Shown {
        frame,
        area: visible_area(mtm, frame),
        front,
    })
}

/// A janela principal dos Ajustes (`pid`) na tela, em pontos (origem no
/// alto da tela principal). Só o retângulo: nome e conteúdo da janela não
/// são lidos (nem precisam da gravação de tela). Minimizada ou em outro
/// espaço não conta.
fn settings_window_frame(pid: i32) -> Option<Rect> {
    // kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements
    const OPTIONS: u32 = 1 | 16;
    // kCFNumberSInt32Type
    const SINT32: isize = 3;
    let read_i32 = |dict: *const c_void, key: *const c_void| -> Option<i32> {
        let mut out: i32 = 0;
        // SAFETY: `dict` é um CFDictionary vivo da lista; o valor não é nosso.
        unsafe {
            let value = CFDictionaryGetValue(dict, key);
            (!value.is_null() && CFNumberGetValue(value, SINT32, (&mut out as *mut i32).cast()))
                .then_some(out)
        }
    };
    // SAFETY: a lista copiada é solta uma vez no fim; cada item e valor é
    // emprestado dela (get rule) e não sai deste bloco.
    unsafe {
        let list = CGWindowListCopyWindowInfo(OPTIONS, 0);
        if list.is_null() {
            return None;
        }
        let mut found = None;
        // A lista vem da frente para trás: a primeira janela normal (camada
        // 0) dos Ajustes é a que está à vista.
        for i in 0..CFArrayGetCount(list) {
            let dict = CFArrayGetValueAtIndex(list, i);
            if read_i32(dict, kCGWindowOwnerPID) != Some(pid)
                || read_i32(dict, kCGWindowLayer) != Some(0)
            {
                continue;
            }
            let bounds = CFDictionaryGetValue(dict, kCGWindowBounds);
            let mut rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
            if !bounds.is_null()
                && CGRectMakeWithDictionaryRepresentation(bounds, &mut rect)
                && rect.size.width > 0.0
            {
                found = Some(to_rect(rect));
                break;
            }
        }
        CFRelease(list);
        found
    }
}

/// A parte visível (sem barra de menus e sem Dock) da tela onde está o
/// centro dos Ajustes, senão da principal; origem no alto da principal.
fn visible_area(mtm: MainThreadMarker, settings: Rect) -> Rect {
    let screens = NSScreen::screens(mtm);
    // A origem do Cocoa fica embaixo, na tela principal: a primeira da lista.
    let Some(primary) = screens.firstObject() else {
        return settings;
    };
    let primary_h = primary.frame().size.height;
    let flip = |r: NSRect| {
        top_origin(
            r.origin.x,
            r.origin.y,
            r.size.width,
            r.size.height,
            primary_h,
        )
    };
    let (cx, cy) = (settings.x + settings.w / 2.0, settings.y + settings.h / 2.0);
    let screen = (0..screens.count())
        .map(|i| screens.objectAtIndex(i))
        .find(|s| {
            let r = flip(s.frame());
            cx >= r.x && cx < r.x + r.w && cy >= r.y && cy < r.y + r.h
        })
        .unwrap_or(primary);
    flip(screen.visibleFrame())
}

/// O `canBecomeKeyWindow` do painel: como na `TaoWindow`, o ivar
/// `focusable` do tao decide (aceita clique e teclado, sem ativar o app).
extern "C-unwind" fn panel_can_become_key(this: &AnyObject, _: Sel) -> Bool {
    this.class()
        .instance_variable(c"focusable")
        // SAFETY: o ivar foi declarado `Bool` em `panel_class`.
        .map_or(Bool::YES, |ivar| unsafe { *ivar.load::<Bool>(this) })
}

/// Painel nunca vira a janela principal do app.
extern "C-unwind" fn panel_can_become_main(_: &AnyObject, _: Sel) -> Bool {
    Bool::NO
}

/// A classe do painel: `NSPanel` com o mesmo ivar `focusable` (mesmo nome,
/// tipo e lugar) e os mesmos `canBecome*` da `TaoWindow`, para o tao achar
/// o que espera depois da troca. `ClassBuilder`, não `define_class!`: este
/// não dá nome ao ivar. O `sendEvent:` da `TaoWindow` (arrastar pelo fundo)
/// não é usado aqui e fica de fora.
fn panel_class() -> Option<&'static AnyClass> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    *CLASS.get_or_init(|| {
        let mut builder = ClassBuilder::new(c"TybaPermissionPanel", NSPanel::class())?;
        builder.add_ivar::<Bool>(c"focusable");
        // SAFETY: assinaturas certas de `-(BOOL)canBecomeKeyWindow` e
        // `-(BOOL)canBecomeMainWindow`.
        unsafe {
            builder.add_method(
                sel!(canBecomeKeyWindow),
                panel_can_become_key as extern "C-unwind" fn(_, _) -> _,
            );
            builder.add_method(
                sel!(canBecomeMainWindow),
                panel_can_become_main as extern "C-unwind" fn(_, _) -> _,
            );
        }
        Some(builder.register())
    })
}

/// A troca de classe só é segura com a mesma memória: tamanho igual e o
/// `focusable` no mesmo lugar (o `NSPanel` não acrescenta ivars ao
/// `NSWindow`; se um dia acrescentar, a janelinha fica janela comum).
fn same_layout(old: &AnyClass, new: &AnyClass) -> bool {
    let offset = |c: &AnyClass| c.instance_variable(c"focusable").map(|i| i.offset());
    old.instance_size() == new.instance_size()
        && offset(old).is_some()
        && offset(old) == offset(new)
}

/// O nome da classe da janela do tao. Só ela troca de classe: uma subclasse
/// (o `NSKVONotifying_*` de quem observa a janela, por exemplo) ou outra
/// classe qualquer fica janela comum.
const TAO_WINDOW: &std::ffi::CStr = c"TaoWindow";

/// Faz da janela do Tauri (`TaoWindow`) um painel que não ativa o TYBA:
/// clicar ou arrastar nela não traz o app para a frente. Como o
/// tauri-nspanel: troca a classe do objeto por uma subclasse de `NSPanel` e
/// liga o `NonactivatingPanel`. `false`: ficou janela comum. Só na main
/// thread.
pub fn make_panel(ns_window: *mut c_void) -> bool {
    let Some(_mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Some(panel) = panel_class() else {
        return false;
    };
    // SAFETY: `ns_window` é a NSWindow viva da janelinha (vem do Tauri, na
    // main thread).
    let window: &NSWindow = unsafe { &*ns_window.cast::<NSWindow>() };
    let object: &AnyObject = window;
    let old = object.class();
    if !std::ptr::eq(old, panel) {
        if old.name() != TAO_WINDOW || !same_layout(old, panel) {
            return false;
        }
        // SAFETY: o contrato do `set_class` do objc2 (a classe nova é
        // subclasse da atual e não acrescenta ivars) NÃO é cumprido ao pé da
        // letra: `TybaPermissionPanel` é irmã da `TaoWindow` (as duas
        // descendem de `NSWindow`) e declara o seu próprio `focusable`. O que
        // o substitui: a classe atual é exatamente a `TaoWindow` (conferido
        // pelo nome acima, sem subclasse no meio); a memória é a mesma
        // (`same_layout`: tamanho igual e o `focusable`, único ivar da
        // `TaoWindow`, no mesmo offset e com o mesmo tipo, então o tao lê e
        // grava o mesmo byte); os métodos que o tao chama e que a classe nova
        // redefine têm a mesma assinatura; é a mesma técnica do
        // tauri-nspanel. Main thread, antes de a janela aparecer; nada mais
        // troca a classe desta janela, e o retorno é conferido abaixo.
        let prev = unsafe { AnyObject::set_class(object, panel) };
        if !std::ptr::eq(prev, old) {
            // Alguém trocou a classe no meio: devolve a que estava e fica
            // janela comum.
            // SAFETY: volta à classe que o objeto tinha um instante atrás.
            unsafe { AnyObject::set_class(object, prev) };
            return false;
        }
    }
    window.setStyleMask(window.styleMask() | NSWindowStyleMask::NonactivatingPanel);
    window.setHidesOnDeactivate(false);
    // SAFETY: a classe agora é subclasse de `NSPanel`.
    let panel: &NSPanel = unsafe { &*(window as *const NSWindow).cast::<NSPanel>() };
    // O WKWebView pede a chave ao clicar: o teclado (Return) segue valendo,
    // sem ativar o app.
    panel.setBecomesKeyOnlyIfNeeded(true);
    true
}

/// Janela transparente com a sombra nativa: o cartão da página tem cantos
/// arredondados, e a sombra CSS seria cortada pela janela do tamanho dele.
/// Feito à mão (sem a `macos-private-api` do Tauri). Só na main thread.
pub fn make_clear(ns_window: *mut c_void) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: `ns_window` é a NSWindow viva da janelinha, na main thread.
    let window: &NSWindow = unsafe { &*ns_window.cast::<NSWindow>() };
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setHasShadow(true);
}

/// O WKWebView sem fundo próprio (senão pinta branco atrás do cartão). Não
/// há API pública no macOS: é o `drawsBackground` que o wry desliga por KVC
/// com a `macos-private-api`; aqui o setter direto, só se o WebKit o tiver
/// (sem ele o fundo fica, nada quebra). Só na main thread.
pub fn clear_webview(webview: *mut c_void) {
    if MainThreadMarker::new().is_none() || webview.is_null() {
        return;
    }
    // SAFETY: `webview` é o WKWebView vivo da janelinha (do Tauri), na main
    // thread.
    let webview: &NSObject = unsafe { &*webview.cast::<NSObject>() };
    let setter = sel!(_setDrawsBackground:);
    if webview.respondsToSelector(setter) {
        // SAFETY: `-(void)_setDrawsBackground:(BOOL)`, conferido acima.
        let _: () = unsafe { msg_send![webview, _setDrawsBackground: Bool::NO] };
    }
}

/// Recalcula a sombra pelo que a página desenhou (cartão novo ou outra
/// altura). Só na main thread.
pub fn refresh_shadow(ns_window: *mut c_void) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: `ns_window` é a NSWindow viva da janelinha, na main thread.
    let window: &NSWindow = unsafe { &*ns_window.cast::<NSWindow>() };
    window.invalidateShadow();
}

/// Muda o tamanho da janela (`w` × `h`, pontos) numa operação só, com o
/// topo fixo: o `setContentSize` do tao mantém a base, e o topo andaria. Só
/// na main thread.
pub fn resize_keep_top(ns_window: *mut c_void, w: f64, h: f64) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: `ns_window` é a NSWindow viva da janelinha, na main thread.
    let window: &NSWindow = unsafe { &*ns_window.cast::<NSWindow>() };
    let old = window.frame();
    // Sem moldura: o frame é o conteúdo. Origem do Cocoa embaixo: a base
    // desce o que a altura cresce.
    let top = old.origin.y + old.size.height;
    let frame = NSRect::new(NSPoint::new(old.origin.x, top - h), NSSize::new(w, h));
    window.setFrame_display(frame, true);
}

/// Mostra a janela sem ativar o app nem torná-la chave. Só na main thread.
pub fn order_front(ns_window: *mut c_void) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: `ns_window` é a NSWindow viva da janelinha, na main thread.
    let window: &NSWindow = unsafe { &*ns_window.cast::<NSWindow>() };
    window.orderFrontRegardless();
}

define_class!(
    /// A origem do arraste: só cópia. Nunca mover nem apagar, então soltar
    /// o ícone no Finder ou no Lixo não tira o app do lugar.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TybaAppBundleDragSource"]
    struct DragSource;

    unsafe impl NSObjectProtocol for DragSource {}

    unsafe impl NSDraggingSource for DragSource {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operation_mask(
            &self,
            _session: &NSDraggingSession,
            _context: NSDraggingContext,
        ) -> NSDragOperation {
            NSDragOperation::Copy
        }
    }
);

impl DragSource {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: `NSObject` tem `init` como inicializador designado.
        unsafe { msg_send![super(this), init] }
    }
}

thread_local! {
    /// Uma origem para todos os arrastes; vive o processo inteiro na main
    /// thread (a sessão de arraste não garante segurar a origem).
    static SOURCE: std::cell::OnceCell<Retained<DragSource>> = const { std::cell::OnceCell::new() };
}

/// O caminho do .app que roda agora, ou nada (binário solto, fora de um
/// bundle). Vem do processo, nunca da página.
fn app_bundle_path() -> Option<Retained<objc2_foundation::NSString>> {
    let path = NSBundle::mainBundle().bundlePath();
    path.to_string().ends_with(".app").then_some(path)
}

/// Começa a arrastar o TYBA.app (a URL do arquivo, que a lista dos Ajustes e
/// o painel do "+" aceitam) a partir do ponto do clique na janelinha. Só na
/// main thread e com o botão esquerdo do mouse apertado agora.
///
/// O pedido chega da página por IPC, fora do despacho do evento do mouse: o
/// evento corrente do app pode já ser outro (gesto ou pressão do trackpad), e
/// exigir que ele fosse o clique fazia o arraste não pegar. O que decide é o
/// estado do botão; sem evento de mouse à mão, o arraste parte de um evento
/// montado na posição atual do cursor.
pub fn drag_app_bundle(ns_window: *mut c_void) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("fora da main thread")?;
    if NSEvent::pressedMouseButtons() & 1 == 0 {
        return Err("sem clique em andamento".into());
    }
    let path = app_bundle_path().ok_or("o TYBA não está rodando de um .app")?;
    // SAFETY: `ns_window` é a NSWindow viva da janelinha (vem do Tauri, na
    // main thread).
    let window: &NSWindow = unsafe { &*ns_window.cast::<NSWindow>() };
    let event = NSApplication::sharedApplication(mtm)
        .currentEvent()
        .filter(|e| {
            matches!(
                e.r#type(),
                NSEventType::LeftMouseDown | NSEventType::LeftMouseDragged
            ) && e.windowNumber() == window.windowNumber()
        })
        .or_else(|| {
            NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                NSEventType::LeftMouseDragged,
                window.mouseLocationOutsideOfEventStream(),
                NSEventModifierFlags::empty(),
                NSProcessInfo::processInfo().systemUptime(),
                window.windowNumber(),
                None,
                0,
                1,
                1.0,
            )
        })
        .ok_or("sem clique em andamento")?;
    let view = window.contentView().ok_or("janela sem conteúdo")?;
    let url = NSURL::fileURLWithPath(&path);
    let item = NSDraggingItem::initWithPasteboardWriter(
        NSDraggingItem::alloc(),
        ProtocolObject::from_ref(&*url),
    );
    let icon = NSWorkspace::sharedWorkspace().iconForFile(&path);
    let at = view.convertPoint_fromView(event.locationInWindow(), None);
    let frame = NSRect::new(
        NSPoint::new(at.x - 24.0, at.y - 24.0),
        NSSize::new(48.0, 48.0),
    );
    // SAFETY: `contents` é uma NSImage, o que o NSDraggingItem aceita.
    unsafe { item.setDraggingFrame_contents(frame, Some(&icon)) };
    SOURCE.with(|cell| {
        let source = cell.get_or_init(|| DragSource::new(mtm));
        let items = NSArray::from_retained_slice(&[item]);
        view.beginDraggingSessionWithItems_event_source(
            &items,
            &event,
            ProtocolObject::from_ref(&**source),
        );
    });
    Ok(())
}
