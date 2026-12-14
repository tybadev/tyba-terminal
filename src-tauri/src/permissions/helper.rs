//! A janelinha encostada nos Ajustes do Sistema (quadro PermissoesMac, M2a e
//! M2b): abre junto com o painel das permissões que se ligam arrastando o
//! app para uma lista, relê o estado a cada segundo, mostra "Pronto" quando o
//! macOS confirma e, 3 s depois, fecha e traz o TYBA para a frente.
//!
//! O estado (qual permissão, se já confirmou, a contagem) mora aqui; a página
//! (`permission-helper.html`) só desenha a [`HelperView`] e devolve intenções
//! ([`HelperAction`], o tamanho medido e o começo do arraste). Janela só no
//! macOS: fora dele [`open`] não faz nada.

use std::sync::atomic::AtomicU64;
#[cfg(target_os = "macos")]
use std::sync::atomic::Ordering;
use std::sync::Mutex;
#[cfg(target_os = "macos")]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::AppHandle;
#[cfg(target_os = "macos")]
use tauri::{Emitter, Manager};

use super::{PermissionId, PermissionState};

/// Label da janela. Fora do `tyba-*` das capabilities: a sua
/// (`capabilities/permission-helper.json`) só acrescenta os eventos. Os
/// comandos do app não têm manifesto de ACL, então ela chama qualquer um,
/// como as `tyba-*`; os da janelinha conferem o label onde importa (arraste).
pub const LABEL: &str = "permission-helper";
/// O estado novo da janelinha, só para ela.
pub const EVENT_VIEW: &str = "permission-helper://view";
/// Segundos de "Volta ao TYBA em N s" depois da confirmação.
pub const RETURN_SECS: u8 = 3;
#[cfg(target_os = "macos")]
const TICK: Duration = Duration::from_secs(1);
/// Distância entre a janela dos Ajustes e a janelinha, e da janelinha até a
/// borda da tela (pontos).
const GAP: f64 = 18.0;
const MARGIN: f64 = 24.0;
/// O topo da janelinha fica abaixo do topo dos Ajustes (quadro: 80).
const DROP: f64 = 80.0;
/// O tamanho que a página mede fica nesta faixa.
const MIN_SIDE: f64 = 160.0;
const MAX_W: f64 = 480.0;
const MAX_H: f64 = 560.0;

/// As permissões cujo painel é uma lista com "+", onde o TYBA entra
/// arrastado. Nas outras o app aparece sozinho na lista (ou há pedido
/// nativo) e "Abrir Ajustes" só abre o painel.
pub fn has_helper(id: PermissionId) -> bool {
    matches!(
        id,
        PermissionId::FullDiskAccess | PermissionId::ScreenCapture | PermissionId::DeveloperTools
    )
}

/// O macOS dá o estado desta permissão. Sem isso a janelinha não espera
/// confirmação: o botão vira "Já liguei".
pub fn readable(id: PermissionId) -> bool {
    !matches!(
        id,
        PermissionId::AppData | PermissionId::LocalNetwork | PermissionId::DeveloperTools
    )
}

/// De que lado da janelinha está a janela dos Ajustes: para lá desliza o
/// ícone fantasma.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
}

/// O que a página desenha.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct HelperView {
    pub id: PermissionId,
    pub readable: bool,
    /// O macOS confirmou (M2b).
    pub granted: bool,
    /// Segundos até voltar ao TYBA sozinho; `None`: não volta (esperando,
    /// ou "Ficar aqui").
    pub return_in: Option<u8>,
    /// Panes abertos que não ganham o acesso (só o disco conta).
    pub stale_panes: u32,
    pub settings_side: Side,
}

/// O próximo passo depois de uma leitura.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Wait,
    /// A contagem acabou: fechar e trazer o TYBA.
    Return,
}

impl HelperView {
    pub fn new(id: PermissionId) -> Self {
        Self {
            id,
            readable: readable(id),
            granted: false,
            return_in: None,
            stale_panes: 0,
            settings_side: Side::Left,
        }
    }

    /// Uma leitura por segundo. `state`: `None` quando o macOS não informa.
    /// Confirmada, a contagem começa em [`RETURN_SECS`] e desce uma por
    /// leitura; uma vez confirmada, não volta atrás.
    pub fn tick(&mut self, state: Option<PermissionState>, stale_panes: u32) -> Step {
        if !self.granted {
            if self.readable && state == Some(PermissionState::Granted) {
                self.granted = true;
                self.return_in = Some(RETURN_SECS);
                self.stale_panes = stale_panes;
            }
            return Step::Wait;
        }
        match self.return_in {
            Some(n) if n <= 1 => Step::Return,
            Some(n) => {
                self.return_in = Some(n - 1);
                Step::Wait
            }
            None => Step::Wait,
        }
    }

    /// "Ficar aqui": a contagem para e a janelinha fica.
    pub fn stay(&mut self) {
        self.return_in = None;
    }
}

/// O que a página pede.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum HelperAction {
    /// "Cancelar": fecha, o TYBA fica onde está.
    Cancel,
    /// "Ficar aqui".
    Stay,
    /// "Voltar ao TYBA" e "Já liguei": fecha e traz o TYBA.
    Return,
}

/// Retângulo em pontos, origem no canto de cima da tela principal (o
/// `kCGWindowBounds` e a posição lógica do Tauri no macOS).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Onde pôr a janelinha (`w` × `h`): à direita dos Ajustes, senão à
/// esquerda, senão na borda direita da tela; sem os Ajustes à vista, na
/// borda direita, no meio da altura. Sempre dentro de `screen`.
pub fn place(settings: Option<Rect>, screen: Rect, w: f64, h: f64) -> (f64, f64, Side) {
    let right_edge = screen.x + screen.w - MARGIN - w;
    let clamp_y = |y: f64| {
        y.min(screen.y + screen.h - MARGIN - h)
            .max(screen.y + MARGIN)
    };
    let Some(s) = settings else {
        return (
            right_edge,
            clamp_y(screen.y + (screen.h - h) / 2.0),
            Side::Left,
        );
    };
    let y = clamp_y(s.y + DROP);
    let right = s.x + s.w + GAP;
    if right <= right_edge {
        return (right, y, Side::Left);
    }
    let left = s.x - GAP - w;
    if left >= screen.x + MARGIN {
        return (left, y, Side::Right);
    }
    (right_edge, y, Side::Left)
}

/// O tamanho medido pela página, dentro da faixa.
pub fn clamp_size(w: f64, h: f64) -> (f64, f64) {
    let fit = |v: f64, max: f64| {
        if v.is_finite() {
            v.clamp(MIN_SIDE, max)
        } else {
            MIN_SIDE
        }
    };
    (fit(w, MAX_W), fit(h, MAX_H))
}

/// O tamanho até a página medir o cartão.
const DEFAULT_SIZE: (f64, f64) = (300.0, 260.0);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Current {
    /// Muda a cada [`open`]: o laço de uma janelinha substituída sai.
    generation: u64,
    view: HelperView,
    /// A janela do TYBA que abriu: é ela que volta para a frente.
    origin: String,
    size: (f64, f64),
}

static CURRENT: Mutex<Option<Current>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn current() -> std::sync::MutexGuard<'static, Option<Current>> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Um "Abrir Ajustes" de `id` vindo da janela `origin`: com janelinha, ela
/// passa a ser desta permissão (geração nova, mesmo tamanho); sem, a que
/// estava aberta sai, para não ficar encostada no painel errado. `true`:
/// começar a releitura.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn begin(slot: &mut Option<Current>, id: PermissionId, origin: &str, generation: u64) -> bool {
    if !has_helper(id) {
        *slot = None;
        return false;
    }
    let size = slot.as_ref().map_or(DEFAULT_SIZE, |c| c.size);
    *slot = Some(Current {
        generation,
        view: HelperView::new(id),
        origin: origin.to_string(),
        size,
    });
    true
}

/// O que fazer com a janela nesta volta do laço.
#[derive(Debug, PartialEq, Eq)]
pub enum Show {
    /// Os Ajustes ainda não apareceram: esperar.
    Wait,
    Build,
    /// Encostar de novo e mandar a vista.
    Move,
    /// Fechada por fora (menu "Fechar janela"): conta como "Cancelar".
    Closed,
}

/// `seen`: esta geração já viu a janela viva. Os Ajustes levam um instante
/// para abrir: a janelinha espera até dois segundos por eles antes de ir
/// para a borda da tela.
pub fn show_step(seen: bool, exists: bool, settings_found: bool, ticks: u32) -> Show {
    match (seen, exists) {
        (_, true) => Show::Move,
        (true, false) => Show::Closed,
        (false, false) if settings_found || ticks >= 2 => Show::Build,
        _ => Show::Wait,
    }
}

/// A janela do TYBA que volta para a frente: a que abriu, senão a `main`,
/// senão a primeira `tyba-*` viva.
pub fn back_target<'a>(origin: &str, alive: &'a [String]) -> Option<&'a str> {
    let find = |label: &str| alive.iter().find(|l| *l == label).map(String::as_str);
    find(origin)
        .filter(|l| *l != LABEL)
        .or_else(|| find("main"))
        .or_else(|| {
            alive
                .iter()
                .find(|l| l.starts_with("tyba-"))
                .map(String::as_str)
        })
}

/// O que a página mostra agora (`None`: nenhuma janelinha aberta).
pub fn view() -> Option<HelperView> {
    current().as_ref().map(|c| c.view.clone())
}

/// Abre (ou reaproveita) a janelinha para `id`, ao lado dos Ajustes, e
/// começa a releitura. `read` lê o estado da permissão e quantos panes
/// abertos ficam sem ela; roda numa thread própria, uma vez por segundo.
pub fn open<F>(app: &AppHandle, id: PermissionId, origin: &str, read: F)
where
    F: Fn(PermissionId) -> (PermissionState, u32) + Send + 'static,
{
    if origin == LABEL {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
        if !begin(&mut current(), id, origin, generation) {
            if let Some(window) = app.get_webview_window(LABEL) {
                let _ = window.close();
            }
            return;
        }
        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("tyba-permission-helper".into())
            .spawn(move || run(&app, generation, read));
        if let Err(e) = spawned {
            eprintln!("[tyba] janelinha das permissões não abriu: {e}");
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, id, read, &GENERATION);
    }
}

/// O laço: lê, atualiza, encosta a janela nos Ajustes e manda a vista.
#[cfg(target_os = "macos")]
fn run<F>(app: &AppHandle, generation: u64, read: F)
where
    F: Fn(PermissionId) -> (PermissionState, u32),
{
    let mut ticks = 0u32;
    let mut seen = false;
    loop {
        let Some(id) = current()
            .as_ref()
            .filter(|c| c.generation == generation)
            .map(|c| c.view.id)
        else {
            return;
        };
        let reading = readable(id).then(|| read(id));
        let (step, size) = {
            let mut slot = current();
            let Some(cur) = slot.as_mut().filter(|c| c.generation == generation) else {
                return;
            };
            let step = cur
                .view
                .tick(reading.map(|r| r.0), reading.map_or(0, |r| r.1));
            (step, cur.size)
        };
        if step == Step::Return {
            finish(app, generation, true);
            return;
        }
        let frame = super::helper_macos::settings_window_frame();
        let window = app.get_webview_window(LABEL);
        let show = show_step(seen, window.is_some(), frame.is_some(), ticks);
        if show == Show::Closed {
            finish(app, generation, false);
            return;
        }
        if show != Show::Wait {
            let screen = super::helper_macos::screen_of(frame);
            let (x, y, side) = place(frame, screen, size.0, size.1);
            let shown = match window {
                Some(w) => w.set_position(tauri::LogicalPosition::new(x, y)).is_ok(),
                // Perdeu para outro `open` que criou a mesma janela: vale.
                None => build(app, x, y, size) || app.get_webview_window(LABEL).is_some(),
            };
            seen |= shown;
            if !shown {
                finish(app, generation, false);
                return;
            }
            let view = {
                let mut slot = current();
                let Some(cur) = slot.as_mut().filter(|c| c.generation == generation) else {
                    // Cancelada enquanto a janela nascia: não fica órfã.
                    if slot.is_none() {
                        if let Some(w) = app.get_webview_window(LABEL) {
                            let _ = w.close();
                        }
                    }
                    return;
                };
                cur.view.settings_side = side;
                cur.view.clone()
            };
            let _ = app.emit_to(LABEL, EVENT_VIEW, &view);
        }
        ticks += 1;
        std::thread::sleep(TICK);
    }
}

#[cfg(target_os = "macos")]
fn build(app: &AppHandle, x: f64, y: f64, size: (f64, f64)) -> bool {
    let built = tauri::WebviewWindowBuilder::new(
        app,
        LABEL,
        tauri::WebviewUrl::App("permission-helper.html".into()),
    )
    .title(crate::profile::product_name(app.config()))
    .inner_size(size.0, size.1)
    .position(x, y)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .always_on_top(true)
    .skip_taskbar(true)
    // Os Ajustes seguem como janela principal: a janelinha só aparece, e o
    // primeiro clique nela (arraste ou botão) já vale.
    .focused(false)
    .accept_first_mouse(true)
    .title_bar_style(tauri::TitleBarStyle::Overlay)
    .hidden_title(true)
    .build();
    match built {
        Ok(window) => {
            // AppKit só na main thread; este laço roda numa thread própria.
            let target = window.clone();
            let _ = window.run_on_main_thread(move || crate::splash::hide_window_buttons(&target));
            true
        }
        Err(e) => {
            eprintln!("[tyba] janelinha das permissões não abriu: {e}");
            false
        }
    }
}

/// Fecha a janelinha (se ainda é a da `generation`) e, com `back`, traz a
/// janela do TYBA que a abriu (ou outra viva, ver [`back_target`]).
#[cfg(target_os = "macos")]
fn finish(app: &AppHandle, generation: u64, back: bool) {
    let Some(cur) = ({
        let mut slot = current();
        if slot.as_ref().is_some_and(|c| c.generation == generation) {
            slot.take()
        } else {
            None
        }
    }) else {
        return;
    };
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.close();
    }
    if back {
        let alive: Vec<String> = app.webview_windows().into_keys().collect();
        let target = back_target(&cur.origin, &alive).and_then(|l| app.get_webview_window(l));
        if let Some(target) = target {
            let _ = target.unminimize();
            let _ = target.show();
            let _ = target.set_focus();
        }
    }
}

/// Uma intenção da página.
pub fn act(app: &AppHandle, action: HelperAction) {
    #[cfg(target_os = "macos")]
    {
        let Some(generation) = current().as_ref().map(|c| c.generation) else {
            return;
        };
        match action {
            HelperAction::Cancel => finish(app, generation, false),
            HelperAction::Return => finish(app, generation, true),
            HelperAction::Stay => {
                let view = current().as_mut().map(|c| {
                    c.view.stay();
                    c.view.clone()
                });
                if let Some(view) = view {
                    let _ = app.emit_to(LABEL, EVENT_VIEW, &view);
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, action);
}

/// A página mediu o cartão: a janela fica do tamanho dele, ainda encostada.
pub fn fit(app: &AppHandle, w: f64, h: f64) {
    let (w, h) = clamp_size(w, h);
    let Some(()) = current().as_mut().map(|c| c.size = (w, h)) else {
        return;
    };
    #[cfg(target_os = "macos")]
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.set_size(tauri::LogicalSize::new(w, h));
        let frame = super::helper_macos::settings_window_frame();
        let (x, y, _) = place(frame, super::helper_macos::screen_of(frame), w, h);
        let _ = window.set_position(tauri::LogicalPosition::new(x, y));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

/// Começa o arraste do TYBA.app a partir do ícone da janelinha. Só da
/// própria janelinha, na main thread, durante um clique.
#[cfg(target_os = "macos")]
pub fn drag(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() != LABEL {
        return Err("só a janelinha arrasta o app".into());
    }
    let ns_window = window.ns_window().map_err(|e| e.to_string())?;
    super::helper_macos::drag_app_bundle(ns_window)
}

#[cfg(not(target_os = "macos"))]
pub fn drag<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) -> Result<(), String> {
    let _ = window;
    Err("só no macOS".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1440.0,
        h: 900.0,
    };

    fn labels(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn opening_a_permission_without_helper_closes_the_current_one() {
        let mut slot = None;
        assert!(begin(&mut slot, PermissionId::FullDiskAccess, "main", 1));
        slot.as_mut().unwrap().size = (360.0, 300.0);
        // Outra com janelinha: reaproveita, geração nova, mesmo tamanho.
        assert!(begin(&mut slot, PermissionId::ScreenCapture, "tyba-a", 2));
        let cur = slot.as_ref().unwrap();
        assert_eq!(
            (cur.generation, cur.view.id, cur.size),
            (2, PermissionId::ScreenCapture, (360.0, 300.0))
        );
        assert_eq!(cur.origin, "tyba-a");
        // Sem janelinha: a aberta sai.
        assert!(!begin(&mut slot, PermissionId::AppData, "main", 3));
        assert!(slot.is_none());
        assert!(!begin(&mut slot, PermissionId::Microphone, "main", 4));
        assert!(slot.is_none());
    }

    #[test]
    fn closed_from_outside_counts_as_cancel_and_is_not_rebuilt() {
        assert_eq!(show_step(false, false, false, 0), Show::Wait);
        assert_eq!(show_step(false, false, false, 1), Show::Wait);
        assert_eq!(show_step(false, false, true, 0), Show::Build);
        assert_eq!(show_step(false, false, false, 2), Show::Build);
        assert_eq!(show_step(true, true, true, 5), Show::Move);
        // Reaproveitada de outra geração: já existe, só encosta.
        assert_eq!(show_step(false, true, false, 0), Show::Move);
        // Já vista e sumiu: fechada por fora, nunca recriada.
        assert_eq!(show_step(true, false, true, 5), Show::Closed);
        assert_eq!(show_step(true, false, false, 9), Show::Closed);
    }

    #[test]
    fn back_goes_to_the_origin_or_another_live_tyba_window() {
        let all = labels(&["main", "tyba-b", "tyba-a", LABEL]);
        assert_eq!(back_target("tyba-a", &all), Some("tyba-a"));
        assert_eq!(back_target("tyba-gone", &all), Some("main"));
        let no_main = labels(&[LABEL, "tyba-b"]);
        assert_eq!(back_target("tyba-gone", &no_main), Some("tyba-b"));
        assert_eq!(back_target("tyba-gone", &labels(&[LABEL])), None);
        // Nunca a própria janelinha.
        assert_eq!(back_target(LABEL, &labels(&[LABEL])), None);
    }

    #[test]
    fn only_list_panes_get_the_helper() {
        assert!(has_helper(PermissionId::FullDiskAccess));
        assert!(has_helper(PermissionId::ScreenCapture));
        assert!(has_helper(PermissionId::DeveloperTools));
        for id in [
            PermissionId::Notifications,
            PermissionId::AppData,
            PermissionId::Microphone,
            PermissionId::LocalNetwork,
        ] {
            assert!(!has_helper(id), "{id:?}");
        }
    }

    #[test]
    fn waits_until_macos_confirms_then_counts_down() {
        let mut v = HelperView::new(PermissionId::FullDiskAccess);
        assert!(v.readable);
        assert_eq!(v.tick(Some(PermissionState::Denied), 4), Step::Wait);
        assert!(!v.granted);
        assert_eq!(v.return_in, None);
        assert_eq!(v.tick(Some(PermissionState::Granted), 3), Step::Wait);
        assert!(v.granted);
        assert_eq!(v.stale_panes, 3);
        assert_eq!(v.return_in, Some(3));
        assert_eq!(v.tick(Some(PermissionState::Granted), 0), Step::Wait);
        assert_eq!(v.return_in, Some(2));
        // Confirmada não volta atrás, nem perde a contagem dos panes.
        assert_eq!(v.tick(Some(PermissionState::Denied), 0), Step::Wait);
        assert_eq!(v.return_in, Some(1));
        assert!(v.granted);
        assert_eq!(v.stale_panes, 3);
        assert_eq!(v.tick(None, 0), Step::Return);
    }

    #[test]
    fn stay_holds_the_helper_open() {
        let mut v = HelperView::new(PermissionId::ScreenCapture);
        v.tick(Some(PermissionState::Granted), 0);
        v.stay();
        for _ in 0..10 {
            assert_eq!(v.tick(Some(PermissionState::Granted), 0), Step::Wait);
        }
        assert_eq!(v.return_in, None);
        assert!(v.granted);
    }

    #[test]
    fn unreadable_permission_never_confirms_by_itself() {
        let mut v = HelperView::new(PermissionId::DeveloperTools);
        assert!(!v.readable);
        for _ in 0..5 {
            assert_eq!(v.tick(Some(PermissionState::Granted), 0), Step::Wait);
        }
        assert!(!v.granted);
    }

    #[test]
    fn sits_right_of_settings_when_it_fits() {
        let settings = Rect {
            x: 200.0,
            y: 100.0,
            w: 640.0,
            h: 520.0,
        };
        assert_eq!(
            place(Some(settings), SCREEN, 300.0, 260.0),
            (858.0, 180.0, Side::Left)
        );
    }

    #[test]
    fn falls_to_the_left_then_to_the_screen_edge() {
        let wide_right = Rect {
            x: 700.0,
            y: 100.0,
            w: 700.0,
            h: 520.0,
        };
        assert_eq!(
            place(Some(wide_right), SCREEN, 300.0, 260.0),
            (382.0, 180.0, Side::Right)
        );
        let full = Rect {
            x: 0.0,
            y: 0.0,
            w: 1440.0,
            h: 900.0,
        };
        assert_eq!(
            place(Some(full), SCREEN, 300.0, 260.0),
            (1116.0, 80.0, Side::Left)
        );
    }

    #[test]
    fn stays_on_screen_vertically_and_without_settings() {
        let low = Rect {
            x: 100.0,
            y: 800.0,
            w: 640.0,
            h: 520.0,
        };
        assert_eq!(place(Some(low), SCREEN, 300.0, 260.0).1, 616.0);
        assert_eq!(
            place(None, SCREEN, 300.0, 260.0),
            (1116.0, 320.0, Side::Left)
        );
        // Tela secundária, à esquerda da principal (x negativo).
        let second = Rect {
            x: -1920.0,
            y: 0.0,
            w: 1920.0,
            h: 1080.0,
        };
        assert_eq!(place(None, second, 300.0, 260.0).0, -324.0);
    }

    #[test]
    fn measured_size_is_clamped() {
        assert_eq!(clamp_size(300.0, 260.0), (300.0, 260.0));
        assert_eq!(clamp_size(10.0, 5000.0), (MIN_SIDE, MAX_H));
        assert_eq!(clamp_size(f64::NAN, f64::INFINITY), (MIN_SIDE, MIN_SIDE));
    }

    #[test]
    fn view_and_actions_serialize_for_the_page() {
        let v = HelperView::new(PermissionId::FullDiskAccess);
        assert_eq!(
            serde_json::to_value(&v).unwrap(),
            serde_json::json!({
                "id": "full_disk_access",
                "readable": true,
                "granted": false,
                "return_in": null,
                "stale_panes": 0,
                "settings_side": "left",
            })
        );
        assert_eq!(
            serde_json::from_str::<HelperAction>("\"stay\"").unwrap(),
            HelperAction::Stay
        );
        assert!(serde_json::from_str::<HelperAction>("\"open\"").is_err());
    }
}
