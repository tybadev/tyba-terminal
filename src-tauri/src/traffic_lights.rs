//! Os botões de janela do macOS (fechar, minimizar, zoom) centrados no
//! cabeçalho do app.
//!
//! O `trafficLightPosition` do Tauri não basta: o tao e o wry só o reaplicam
//! no `drawRect` da view deles, e o AppKit refaz a barra de título sem passar
//! por lá. O caso mais comum é trocar o título (`NSWindow.title`), que o front
//! faz a cada troca de sessão e a cada quadro do spinner: os botões voltam ao
//! padrão (centro a 16 px do topo), e nenhum evento de janela avisa.
//!
//! Aqui quem avisa é o próprio frame: um observador de
//! `NSViewFrameDidChangeNotification` no `NSTitlebarContainerView` e nos três
//! botões marca uma passada para o fim da mesma volta do run loop, antes de o
//! Core Animation levar o quadro à tela. Não dá para corrigir dentro da
//! notificação: ela chega no meio do relayout, e o AppKit põe o frame dele por
//! cima. Os eventos de janela ([`on_window_event`]) são a segunda rede e reinstalam o
//! observador se o AppKit trocar o container.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSButton, NSView, NSViewFrameDidChangeNotification, NSWindow, NSWindowButton, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes,
};
use tauri::{Runtime, Window, WindowEvent};

/// Altura do cabeçalho, em pontos: o `h-[52px]` do `<header>` em `src/App.tsx`.
const HEADER_HEIGHT: f64 = 52.0;
/// Borda esquerda do botão de fechar: o `x` do `trafficLightPosition` em
/// `tauri.macos.conf.json`.
const LEFT: f64 = 14.0;
/// Quanto o container é mais alto que o botão: o `y` do `trafficLightPosition`.
/// O tao e o wry fazem essa mesma conta no `drawRect`, e com o mesmo número não
/// disputam o frame com este módulo. Não decide o centro (isso é
/// [`HEADER_HEIGHT`]).
const CONTAINER_EXTRA: f64 = 28.0;
/// Diferença de frame que não conta como mudança.
const EPSILON: f64 = 0.01;

/// Onde a barra e os botões ficam, em pontos (origem do AppKit, embaixo).
#[derive(Debug, PartialEq)]
struct Placement {
    container_height: f64,
    container_y: f64,
    button_y: f64,
    button_x: [f64; 3],
}

/// Centra os botões numa faixa de `band` pontos no alto da janela.
///
/// Nada aqui sai da posição ATUAL dos botões: no meio do relayout o AppKit os
/// põe em relação à altura que o container tem naquela hora, e uma conta que
/// lesse isso realimentaria a si mesma (o container cresceria a cada volta).
fn placement(button_height: f64, spacing: f64, band: f64, window_height: f64) -> Placement {
    let container_height = button_height + CONTAINER_EXTRA;
    Placement {
        container_height,
        container_y: window_height - container_height,
        button_y: container_height - band / 2.0 - button_height / 2.0,
        button_x: [LEFT, LEFT + spacing, LEFT + 2.0 * spacing],
    }
}

/// As peças nativas da barra de uma janela.
struct Parts {
    container: Retained<NSView>,
    buttons: [Retained<NSButton>; 3],
}

impl Parts {
    fn of(window: &NSWindow) -> Option<Self> {
        let button = |kind| window.standardWindowButton(kind);
        let buttons = [
            button(NSWindowButton::CloseButton)?,
            button(NSWindowButton::MiniaturizeButton)?,
            button(NSWindowButton::ZoomButton)?,
        ];
        // SAFETY: na main thread; as views acima do botão vivem com a janela.
        let container = unsafe { buttons[0].superview()?.superview()? };
        // Em tela cheia o AppKit muda a barra para uma janela dele.
        let own = container.window()?;
        std::ptr::eq(&*own, window).then_some(Self { container, buttons })
    }

    /// Centro do botão de fechar, a partir do topo da janela.
    fn center_from_top(&self, window: &NSWindow) -> f64 {
        let close = &self.buttons[0];
        let rect = close.convertRect_toView(close.bounds(), None);
        window.frame().size.height - (rect.origin.y + rect.size.height / 2.0)
    }
}

/// O que se guarda por janela entre uma aplicação e outra.
struct Keeper {
    label: String,
    /// Distância nativa entre os botões, lida uma vez: no meio do relayout do
    /// AppKit um botão já andou e o outro não.
    spacing: f64,
    /// Mexer no frame dispara o próprio observador.
    busy: Cell<bool>,
    /// Já há uma passada marcada: um relayout muda vários frames.
    scheduled: Cell<bool>,
    /// A última medida registrada, sem a altura da janela: arrastar a borda
    /// não enche o log.
    logged: RefCell<String>,
}

impl Keeper {
    fn apply(&self, window: &NSWindow, from_observer: bool) {
        if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
            return;
        }
        let Some(parts) = Parts::of(window) else {
            return;
        };
        self.busy.set(true);
        let before = parts.container.frame();
        let target = placement(
            parts.buttons[0].frame().size.height,
            self.spacing,
            HEADER_HEIGHT,
            window.frame().size.height,
        );
        let mut container = before;
        container.size.height = target.container_height;
        container.origin.y = target.container_y;
        if (before.size.height - container.size.height).abs() > EPSILON
            || (before.origin.y - container.origin.y).abs() > EPSILON
        {
            parts.container.setFrame(container);
        }
        for (button, x) in parts.buttons.iter().zip(target.button_x) {
            let origin = button.frame().origin;
            if (origin.x - x).abs() > EPSILON || (origin.y - target.button_y).abs() > EPSILON {
                button.setFrameOrigin(NSPoint::new(x, target.button_y));
            }
        }
        self.busy.set(false);
        if crate::diag::enabled() {
            self.record(window, &parts, before, from_observer);
        }
    }

    /// Uma linha no log de diagnóstico, só quando a medida muda. Do observador
    /// o "antes" não conta como mudança: é sempre o padrão do AppKit, a cada
    /// título. De um evento conta: ali o observador já devia ter corrigido.
    fn record(&self, window: &NSWindow, parts: &Parts, before: NSRect, from_observer: bool) {
        let after = parts.container.frame();
        let buttons = parts.buttons.each_ref().map(|b| rect(b.frame()));
        let center = parts.center_from_top(window);
        let seen = if from_observer { after } else { before };
        let key = format!(
            "{:.1} {:.1} {buttons:?} {center:.1}",
            seen.size.height, after.size.height
        );
        if *self.logged.borrow() == key {
            return;
        }
        *self.logged.borrow_mut() = key;
        crate::diag!(
            "semaforo",
            "{}: janela_h={:.1} container_antes={} container_depois={} fechar={} minimizar={} zoom={} centro_do_topo={center:.1} alvo={:.1}",
            self.label,
            window.frame().size.height,
            rect(before),
            rect(after),
            buttons[0],
            buttons[1],
            buttons[2],
            HEADER_HEIGHT / 2.0
        );
    }
}

/// `x,y larguraxaltura`.
fn rect(r: NSRect) -> String {
    format!(
        "{:.1},{:.1} {:.1}x{:.1}",
        r.origin.x, r.origin.y, r.size.width, r.size.height
    )
}

/// Os observadores de uma janela; ao cair, saem do centro de notificações.
struct Installed {
    keeper: Rc<Keeper>,
    container: Retained<NSView>,
    tokens: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

impl Drop for Installed {
    fn drop(&mut self) {
        let center = NSNotificationCenter::defaultCenter();
        for token in &self.tokens {
            // SAFETY: o token veio deste mesmo centro.
            unsafe { center.removeObserver((**token).as_ref()) };
        }
    }
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopWakeUp(run_loop: *mut c_void);
}

/// Marca uma passada para o fim desta volta do run loop.
fn schedule(keeper: &Rc<Keeper>, window: &Weak<NSWindow>) {
    if keeper.busy.get() || keeper.scheduled.replace(true) {
        return;
    }
    let (keeper, window) = (Rc::clone(keeper), window.clone());
    let block = RcBlock::new(move || {
        keeper.scheduled.set(false);
        if let Some(window) = window.load() {
            keeper.apply(&window, true);
        }
    });
    // SAFETY: o bloco é posto e roda na main thread. "Common modes" cobre o
    // arraste da borda e os menus; `performInModes` não acorda o run loop.
    unsafe {
        NSRunLoop::mainRunLoop()
            .performInModes_block(&NSArray::from_slice(&[NSRunLoopCommonModes]), &block);
        CFRunLoopWakeUp(CFRunLoopGetMain());
    }
}

fn install(window: &NSWindow, label: &str, parts: &Parts) -> Installed {
    let keeper = Rc::new(Keeper {
        label: label.to_string(),
        spacing: parts.buttons[1].frame().origin.x - parts.buttons[0].frame().origin.x,
        busy: Cell::new(false),
        scheduled: Cell::new(false),
        logged: RefCell::default(),
    });
    let center = NSNotificationCenter::defaultCenter();
    let views =
        std::iter::once(&*parts.container).chain(parts.buttons.iter().map(|b| -> &NSView { b }));
    let tokens = views
        .map(|view| {
            view.setPostsFrameChangedNotifications(true);
            let keeper = Rc::clone(&keeper);
            // Fraca: o bloco vive no centro e não pode segurar a janela.
            let window = Weak::from(window);
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                schedule(&keeper, &window);
            });
            // SAFETY: sem fila, o bloco roda na thread de quem mexe no frame, e
            // frame de view só muda na main thread; o objeto é uma view viva.
            unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSViewFrameDidChangeNotification),
                    Some(view),
                    None,
                    &block,
                )
            }
        })
        .collect();
    Installed {
        keeper,
        container: parts.container.clone(),
        tokens,
    }
}

thread_local! {
    /// Por label de janela. Só a main thread usa.
    static INSTALLED: RefCell<HashMap<String, Installed>> = RefCell::default();
}

/// Instala o observador (se falta, ou se o container é outro) e põe os botões
/// no lugar agora.
fn keep_centered(window: &NSWindow, label: &str) {
    if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return;
    }
    let Some(parts) = Parts::of(window) else {
        crate::diag!("semaforo", "{label}: barra de título não encontrada");
        return;
    };
    let keeper = INSTALLED.with_borrow_mut(|all| {
        let current = all
            .get(label)
            .is_some_and(|i| std::ptr::eq(&*i.container, &*parts.container));
        if !current {
            all.insert(label.to_string(), install(window, label, &parts));
        }
        all.get(label).map(|i| Rc::clone(&i.keeper))
    });
    // Fora do empréstimo: mexer no frame chama o observador na hora.
    if let Some(keeper) = keeper {
        keeper.apply(window, false);
    }
}

/// Centra os botões de `window` e os mantém centrados.
pub fn follow<R: Runtime>(window: &Window<R>) {
    let target = window.clone();
    let _ = window.run_on_main_thread(move || {
        let (Some(_), Ok(ns_window)) = (MainThreadMarker::new(), target.ns_window()) else {
            return;
        };
        // SAFETY: na main thread, com a janela viva (o Tauri acabou de dá-la).
        if let Some(ns_window) = unsafe { ns_window.cast::<NSWindow>().as_ref() } {
            keep_centered(ns_window, target.label());
        }
    });
}

/// Os momentos em que o AppKit refaz a barra. Entrar e sair de tela cheia
/// chega como `Resized` (o tao o emite no fim da transição).
pub fn on_window_event<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
    match event {
        WindowEvent::Resized(_)
        | WindowEvent::Focused(_)
        | WindowEvent::ThemeChanged(_)
        | WindowEvent::ScaleFactorChanged { .. } => follow(window),
        WindowEvent::Destroyed => {
            let gone = INSTALLED.with_borrow_mut(|all| all.remove(window.label()));
            drop(gone);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O centro, a partir do topo, que o AppKit mostra com esse container.
    fn center(p: &Placement, button_height: f64) -> f64 {
        p.container_height - p.button_y - button_height / 2.0
    }

    /// Os números do macOS 27: botão de 14, de 23 em 23. O `button_y` dá 9, que
    /// é onde o AppKit já os põe.
    #[test]
    fn macos_27_buttons_sit_in_the_middle_of_the_header() {
        let p = placement(14.0, 23.0, HEADER_HEIGHT, 780.0);
        assert_eq!(
            p,
            Placement {
                container_height: 42.0,
                container_y: 738.0,
                button_y: 9.0,
                button_x: [14.0, 37.0, 60.0],
            }
        );
        assert_eq!(center(&p, 14.0), 26.0);
    }

    #[test]
    fn any_native_button_is_centered_and_the_bar_touches_the_top() {
        for height in [12.0, 14.0, 15.0, 16.0] {
            for window_height in [480.0, 780.0, 1415.5] {
                let p = placement(height, 20.0, HEADER_HEIGHT, window_height);
                assert_eq!(center(&p, height), HEADER_HEIGHT / 2.0);
                assert_eq!(p.container_y + p.container_height, window_height);
            }
        }
    }

    /// A primeira posição (a da config) é a mesma do cálculo: sem salto no
    /// primeiro quadro, e sem disputa com o `drawRect` do tao e do wry.
    #[test]
    fn the_config_matches_the_constants() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.macos.conf.json")).unwrap();
        let at = &conf["app"]["windows"][0]["trafficLightPosition"];
        assert_eq!(at["x"].as_f64(), Some(LEFT));
        assert_eq!(at["y"].as_f64(), Some(CONTAINER_EXTRA));
    }
}
