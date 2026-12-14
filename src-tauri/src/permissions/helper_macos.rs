//! O nativo da janelinha das permissões ([`super::helper`]): onde está a
//! janela dos Ajustes do Sistema e o arraste do TYBA.app.

use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession,
    NSDraggingSource, NSEventType, NSRunningApplication, NSWindow, NSWorkspace,
};
use objc2_foundation::{
    ns_string, NSArray, NSBundle, NSObjectProtocol, NSPoint, NSRect, NSSize, NSURL,
};

use super::helper::Rect;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGWindowOwnerPID: *const c_void;
    static kCGWindowLayer: *const c_void;
    static kCGWindowBounds: *const c_void;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *const c_void;
    fn CGRectMakeWithDictionaryRepresentation(dict: *const c_void, rect: *mut NSRect) -> bool;
    fn CGGetDisplaysWithPoint(point: NSPoint, max: u32, displays: *mut u32, count: *mut u32)
        -> i32;
    fn CGDisplayBounds(display: u32) -> NSRect;
    fn CGMainDisplayID() -> u32;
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

/// A janela principal dos Ajustes do Sistema na tela, em pontos (origem no
/// alto da tela principal). Só o retângulo: nome e conteúdo da janela não
/// são lidos (nem precisam da gravação de tela).
pub fn settings_window_frame() -> Option<Rect> {
    let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(ns_string!(
        "com.apple.systempreferences"
    ));
    let pid = apps.firstObject()?.processIdentifier();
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

/// A tela onde estão os Ajustes (ou a principal).
pub fn screen_of(settings: Option<Rect>) -> Rect {
    let mut display = 0u32;
    let mut count = 0u32;
    if let Some(s) = settings {
        let center = NSPoint::new(s.x + s.w / 2.0, s.y + s.h / 2.0);
        // SAFETY: ponteiros de saída válidos para um display.
        let ok = unsafe { CGGetDisplaysWithPoint(center, 1, &mut display, &mut count) } == 0;
        if ok && count == 1 {
            // SAFETY: id vindo do próprio CoreGraphics.
            return to_rect(unsafe { CGDisplayBounds(display) });
        }
    }
    // SAFETY: sem argumentos; só leitura.
    to_rect(unsafe { CGDisplayBounds(CGMainDisplayID()) })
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
/// main thread e com o botão do mouse apertado (o evento corrente é um
/// clique ou arraste do botão esquerdo).
pub fn drag_app_bundle(ns_window: *mut c_void) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("fora da main thread")?;
    let event = NSApplication::sharedApplication(mtm)
        .currentEvent()
        .filter(|e| {
            matches!(
                e.r#type(),
                NSEventType::LeftMouseDown | NSEventType::LeftMouseDragged
            )
        })
        .ok_or("sem clique em andamento")?;
    let path = app_bundle_path().ok_or("o TYBA não está rodando de um .app")?;
    // SAFETY: `ns_window` é a NSWindow viva da janelinha (vem do Tauri, na
    // main thread).
    let window: &NSWindow = unsafe { &*ns_window.cast::<NSWindow>() };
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
