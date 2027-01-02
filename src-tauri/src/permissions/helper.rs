//! A janelinha encostada nos Ajustes do Sistema (quadro PermissoesMac, M2a e
//! M2b): abre junto com o painel das permissões que se ligam arrastando o
//! app para uma lista, relê o estado a cada segundo, mostra "Pronto" quando o
//! macOS confirma e, 3 s depois, fecha e traz o TYBA para a frente. É um
//! painel que não ativa o TYBA: só "Voltar agora" e o fim da contagem o
//! trazem ("Cancelar", "Ficar" e "Pronto, liguei" só fecham); fica por cima
//! só com os Ajustes na frente, some com eles fora da tela e fecha quando
//! eles fecham.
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
/// Folga entre a janela dos Ajustes e a janelinha (pontos).
const GAP: f64 = 12.0;
/// Largura da barra lateral dos Ajustes do Sistema no macOS 26 (pontos):
/// sem espaço dos dois lados, a janelinha cobre só ela, nunca a lista com o
/// "+". A conferir no teste do dono.
const SETTINGS_SIDEBAR: f64 = 220.0;
/// A janelinha tem largura única (quadro P2–P4); a página mede só a altura,
/// que fica nesta faixa.
pub const WIDTH: f64 = 320.0;
const MIN_H: f64 = 160.0;
const MAX_H: f64 = 560.0;
/// Quanto a posição pode diferir da última que o core pôs sem contar como
/// arraste da pessoa (arredondamento dos pixels).
const DRAG_SLACK: f64 = 1.0;
/// Voltas (segundos) que a janelinha espera os Ajustes abrirem e mostrarem
/// a janela: a primeira partida deles pode ser lenta. Sem isso, fecha.
const SETTINGS_WAIT: u32 = 10;

/// As permissões cujo painel é uma lista com "+", onde o TYBA entra
/// arrastado. Nas outras o app aparece sozinho na lista (ou há pedido
/// nativo) e "Ligar" só abre o painel (ou faz o pedido).
pub fn has_helper(id: PermissionId) -> bool {
    matches!(
        id,
        PermissionId::FullDiskAccess | PermissionId::ScreenCapture | PermissionId::DeveloperTools
    )
}

/// Além de esperar o macOS, a janelinha dá a saída "Pronto, liguei", que só
/// fecha: a leitura de Ferramentas de desenvolvedor pode mudar só depois de
/// reabrir o TYBA (não confirmado). O que chegar primeiro encerra a espera.
pub fn manual_exit(id: PermissionId) -> bool {
    id == PermissionId::DeveloperTools
}

/// O que a página desenha.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct HelperView {
    pub id: PermissionId,
    /// Mostrar "Pronto, liguei" ([`manual_exit`]).
    pub manual: bool,
    /// O macOS confirmou (M2b).
    pub granted: bool,
    /// Segundos até voltar ao TYBA sozinho; `None`: esperando.
    pub return_in: Option<u8>,
    /// Panes abertos antes do acesso: o que já rodava neles segue sem (só o
    /// disco conta).
    pub stale_panes: u32,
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
            manual: manual_exit(id),
            granted: false,
            return_in: None,
            stale_panes: 0,
        }
    }

    /// Uma leitura por segundo. Confirmada, a contagem começa em [`RETURN_SECS`] e desce uma por
    /// leitura; uma vez confirmada, não volta atrás.
    pub fn tick(&mut self, state: PermissionState, stale_panes: u32) -> Step {
        if !self.granted {
            if state == PermissionState::Granted {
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
}

/// O que a página pede.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum HelperAction {
    /// "Cancelar", "Ficar" e "Pronto, liguei": fecha, o TYBA fica onde está.
    Cancel,
    /// Só "Voltar agora": fecha e traz o TYBA (o fim da contagem faz o mesmo
    /// pelo core, sem passar por aqui).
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

/// Um retângulo do Cocoa (origem embaixo, na tela principal de altura
/// `primary_h`) com origem no alto da tela principal, como [`Rect`].
pub fn top_origin(x: f64, y: f64, w: f64, h: f64, primary_h: f64) -> Rect {
    Rect {
        x,
        y: primary_h - y - h,
        w,
        h,
    }
}

/// Onde pôr a janelinha (`w` × `h`) ao lado da janela dos Ajustes
/// (`settings`): à direita, com o topo alinhado ao deles; não cabe, à
/// esquerda; não cabe de nenhum lado, por cima da barra lateral deles (a
/// borda direita da janelinha na borda da barra), nunca da lista com o "+".
/// Se nem isso cabe (a barra começa perto demais da borda da área, como com
/// os Ajustes maximizados), o empurrão para dentro da área a levaria para
/// cima da lista: vai para a parte de baixo dos Ajustes, alinhada à esquerda
/// deles e com a base 12 acima da base deles, longe da lista, que fica no
/// alto do painel. Sempre dentro de `area`, a parte visível da tela (sem
/// barra de menus e sem Dock); a janelinha nunca encolhe.
pub fn place(settings: Rect, area: Rect, w: f64, h: f64) -> (f64, f64) {
    let s = settings;
    let right = s.x + s.w + GAP;
    let left = s.x - GAP - w;
    let sidebar = s.x + SETTINGS_SIDEBAR - w;
    let (x, y) = if right + w <= area.x + area.w {
        (right, s.y)
    } else if left >= area.x {
        (left, s.y)
    } else if sidebar >= area.x {
        (sidebar, s.y)
    } else {
        (s.x.max(area.x), s.y + s.h - h - GAP)
    };
    let x = x.min(area.x + area.w - w).max(area.x);
    let y = y.min(area.y + area.h - h).max(area.y);
    (x, y)
}

/// A altura medida pela página, dentro da faixa.
pub fn clamp_height(h: f64) -> f64 {
    if h.is_finite() {
        h.clamp(MIN_H, MAX_H)
    } else {
        MIN_H
    }
}

/// A altura até a página medir o cartão.
const DEFAULT_HEIGHT: f64 = 260.0;

/// Se a janelinha ainda segue os Ajustes: segue até a pessoa arrastá-la.
/// Só o laço grava a posição posta ([`Follow::next`]); [`fit`] só avisa que
/// o tamanho mudou.
#[derive(Default, Debug, PartialEq)]
pub struct Follow {
    /// A última posição que o core pôs.
    placed: Option<(f64, f64)>,
    dragged: bool,
    /// O tamanho mudou desde a última leitura: a próxima diferença de
    /// posição pode ser do AppKit, não da pessoa.
    resized: bool,
}

impl Follow {
    /// A janela mudou de tamanho: a próxima comparação não conta como
    /// arraste.
    pub fn resized(&mut self) {
        self.resized = true;
    }

    /// O core pôs a janelinha em `at`.
    pub fn placed_at(&mut self, at: (f64, f64)) {
        self.placed = Some(at);
    }

    /// Onde a janelinha deve ficar: `now` é onde ela está, `target` o lugar
    /// ao lado dos Ajustes (`None`: sem os Ajustes à vista). Longe da última
    /// posição que o core pôs, a pessoa arrastou: fica onde foi solta até
    /// fechar.
    pub fn next(&mut self, now: (f64, f64), target: Option<(f64, f64)>) -> (f64, f64) {
        let far = |a: (f64, f64), b: (f64, f64)| {
            (a.0 - b.0).abs() > DRAG_SLACK || (a.1 - b.1).abs() > DRAG_SLACK
        };
        let resized = std::mem::take(&mut self.resized);
        if !self.dragged && !resized && self.placed.is_some_and(|p| far(p, now)) {
            self.dragged = true;
        }
        let spot = match target {
            Some(t) if !self.dragged => t,
            _ => now,
        };
        if !self.dragged {
            self.placed = Some(spot);
        }
        spot
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Current {
    /// Muda a cada [`open`]: o laço de uma janelinha substituída sai.
    generation: u64,
    view: HelperView,
    /// A janela do TYBA que abriu: é ela que volta para a frente.
    origin: String,
    height: f64,
    follow: Follow,
}

static CURRENT: Mutex<Option<Current>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn current() -> std::sync::MutexGuard<'static, Option<Current>> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Um "Ligar" de `id` vindo da janela `origin`: com janelinha, ela
/// passa a ser desta permissão (geração nova, mesma altura, volta a seguir
/// os Ajustes); sem, a que
/// estava aberta sai, para não ficar encostada no painel errado. `true`:
/// começar a releitura.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn begin(slot: &mut Option<Current>, id: PermissionId, origin: &str, generation: u64) -> bool {
    if !has_helper(id) {
        *slot = None;
        return false;
    }
    let height = slot.as_ref().map_or(DEFAULT_HEIGHT, |c| c.height);
    *slot = Some(Current {
        generation,
        view: HelperView::new(id),
        origin: origin.to_string(),
        height,
        follow: Follow::default(),
    });
    true
}

/// Os Ajustes do Sistema numa volta do laço.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Settings {
    /// O processo não roda: fechados, ou ainda abrindo.
    Gone,
    /// Rodando sem janela na tela: minimizados ou em outro espaço.
    Hidden,
    /// A janela à vista (`frame`), a parte visível da tela dela (`area`) e
    /// se os Ajustes são o app da frente.
    Shown {
        frame: Rect,
        area: Rect,
        front: bool,
    },
}

/// O que fazer com a janela nesta volta do laço.
#[derive(Debug, PartialEq, Eq)]
pub enum Show {
    /// Os Ajustes ainda não apareceram: esperar.
    Wait,
    Build,
    /// Mostrar (sem ativar), encostar de novo se ainda segue, e mandar a
    /// vista.
    Move,
    /// Os Ajustes saíram da tela: esconder até voltarem.
    Hide,
    /// Fechada por fora (menu "Fechar janela"), os Ajustes fecharam ou
    /// nunca apareceram: conta como "Cancelar".
    Close,
}

/// `seen`: esta geração já viu a janela viva. `ran`: esta geração já viu os
/// Ajustes rodando (com janela à vista ou não). Os Ajustes podem demorar a
/// abrir: até [`SETTINGS_WAIT`] voltas a janelinha espera o processo deles
/// e a janela deles à vista; sem nenhuma janelinha criada até lá, fecha.
/// Processo sumido depois de visto rodando: a pessoa fechou os Ajustes, a
/// janelinha fecha junto. Já criada, Ajustes fora da tela só escondem.
pub fn show_step(seen: bool, exists: bool, settings: &Settings, ran: bool, ticks: u32) -> Show {
    if seen && !exists {
        return Show::Close;
    }
    let gave_up = ticks >= SETTINGS_WAIT;
    match settings {
        Settings::Gone if ran || gave_up => Show::Close,
        Settings::Gone => Show::Wait,
        Settings::Hidden if exists => Show::Hide,
        Settings::Hidden if gave_up => Show::Close,
        Settings::Hidden => Show::Wait,
        Settings::Shown { .. } if exists => Show::Move,
        Settings::Shown { .. } => Show::Build,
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
    let mut ran = false;
    loop {
        let Some(id) = current()
            .as_ref()
            .filter(|c| c.generation == generation)
            .map(|c| c.view.id)
        else {
            return;
        };
        let (state, stale_panes) = read(id);
        let step = {
            let mut slot = current();
            let Some(cur) = slot.as_mut().filter(|c| c.generation == generation) else {
                return;
            };
            cur.view.tick(state, stale_panes)
        };
        if step == Step::Return {
            finish(app, generation, true);
            return;
        }
        // AppKit (telas, app da frente) só na main thread; sem resposta,
        // esta volta só relê o estado.
        if let Some(settings) = on_main(app, super::helper_macos::observe) {
            if !show(app, generation, settings, ticks, &mut seen, &mut ran) {
                return;
            }
        }
        ticks += 1;
        std::thread::sleep(TICK);
    }
}

/// Roda `f` na main thread e espera a resposta (até 2 s).
#[cfg(target_os = "macos")]
fn on_main<T: Send + 'static>(app: &AppHandle, f: fn() -> Option<T>) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    app.run_on_main_thread(move || {
        let _ = tx.send(f());
    })
    .ok()?;
    rx.recv_timeout(Duration::from_secs(2)).ok().flatten()
}

/// Onde a janela está agora, em pontos.
#[cfg(target_os = "macos")]
fn position(window: &tauri::WebviewWindow) -> Option<(f64, f64)> {
    let scale = window.scale_factor().ok()?;
    let at = window.outer_position().ok()?.to_logical::<f64>(scale);
    Some((at.x, at.y))
}

/// Recalcula a sombra nativa pelo que a página desenhou (o WebKit desenha
/// depois, noutro processo: o laço refaz a cada volta).
#[cfg(target_os = "macos")]
fn refresh_shadow(window: &tauri::WebviewWindow) {
    let target = window.clone();
    let _ = window.run_on_main_thread(move || {
        if let Ok(ns_window) = target.ns_window() {
            super::helper_macos::refresh_shadow(ns_window);
        }
    });
}

/// Mostra a janelinha sem ativar o TYBA (o `show` do Tauri a faria chave).
#[cfg(target_os = "macos")]
fn order_front(window: &tauri::WebviewWindow) {
    let target = window.clone();
    let _ = window.run_on_main_thread(move || {
        if let Ok(ns_window) = target.ns_window() {
            super::helper_macos::order_front(ns_window);
        }
    });
}

/// Uma volta da janela: cria, encosta, esconde ou fecha conforme os Ajustes.
/// `false`: a janelinha acabou, o laço sai.
#[cfg(target_os = "macos")]
fn show(
    app: &AppHandle,
    generation: u64,
    settings: Settings,
    ticks: u32,
    seen: &mut bool,
    ran: &mut bool,
) -> bool {
    let window = app.get_webview_window(LABEL);
    let step = show_step(*seen, window.is_some(), &settings, *ran, ticks);
    *seen |= window.is_some();
    *ran |= settings != Settings::Gone;
    let (frame, area, front) = match (step, settings) {
        (Show::Wait, _) => return true,
        (Show::Close, _) => {
            finish(app, generation, false);
            return false;
        }
        (Show::Hide, _) => {
            if let Some(w) = window.filter(|w| w.is_visible().unwrap_or(false)) {
                let _ = w.hide();
            }
            return true;
        }
        (_, Settings::Shown { frame, area, front }) => (frame, area, front),
        _ => return true,
    };
    let Some(height) = current()
        .as_ref()
        .filter(|c| c.generation == generation)
        .map(|c| c.height)
    else {
        return false;
    };
    let target = place(frame, area, WIDTH, height);
    match window {
        Some(w) => {
            if !w.is_visible().unwrap_or(true) {
                order_front(&w);
            }
            // Por cima só com os Ajustes na frente.
            let _ = w.set_always_on_top(front);
            refresh_shadow(&w);
            let spot = position(&w).and_then(|now| {
                let mut slot = current();
                let cur = slot.as_mut().filter(|c| c.generation == generation)?;
                let spot = cur.follow.next(now, Some(target));
                (spot != now).then_some(spot)
            });
            if let Some((x, y)) = spot {
                let _ = w.set_position(tauri::LogicalPosition::new(x, y));
            }
        }
        None => {
            // Perdeu para outro `open` que criou a mesma janela: vale.
            if !build(app, target, height, front) && app.get_webview_window(LABEL).is_none() {
                finish(app, generation, false);
                return false;
            }
            *seen = true;
            if let Some(cur) = current().as_mut().filter(|c| c.generation == generation) {
                cur.follow.placed_at(target);
            }
        }
    }
    let view = {
        let slot = current();
        let Some(cur) = slot.as_ref().filter(|c| c.generation == generation) else {
            // Cancelada enquanto a janela nascia: não fica órfã.
            if slot.is_none() {
                if let Some(w) = app.get_webview_window(LABEL) {
                    let _ = w.close();
                }
            }
            return false;
        };
        cur.view.clone()
    };
    let _ = app.emit_to(LABEL, EVENT_VIEW, &view);
    true
}

#[cfg(target_os = "macos")]
fn build(app: &AppHandle, at: (f64, f64), height: f64, front: bool) -> bool {
    let built = tauri::WebviewWindowBuilder::new(
        app,
        LABEL,
        tauri::WebviewUrl::App("permission-helper.html".into()),
    )
    .title(crate::profile::product_name(app.config()))
    .inner_size(WIDTH, height)
    .position(at.0, at.1)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .always_on_top(front)
    .skip_taskbar(true)
    // Nasce escondida: vira painel antes de aparecer, e aparece sem ativar
    // o TYBA. Os Ajustes seguem como janela principal; o primeiro clique na
    // janelinha (arraste ou botão) já vale.
    .visible(false)
    .focused(false)
    .accept_first_mouse(true)
    // Sem moldura: o cartão arredondado da página é a janela inteira, sobre
    // fundo transparente e com a sombra nativa (`make_clear`).
    .decorations(false)
    .build();
    match built {
        Ok(window) => {
            // AppKit só na main thread; este laço roda numa thread própria.
            let _ = window.with_webview(|webview| {
                super::helper_macos::clear_webview(webview.inner());
            });
            let target = window.clone();
            let _ = window.run_on_main_thread(move || {
                if let Ok(ns_window) = target.ns_window() {
                    super::helper_macos::make_clear(ns_window);
                    if !super::helper_macos::make_panel(ns_window) {
                        eprintln!("[tyba] janelinha das permissões ficou janela comum");
                    }
                    super::helper_macos::order_front(ns_window);
                }
            });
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
        finish(app, generation, action == HelperAction::Return);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, action);
}

/// A página mediu a altura do cartão: a janela fica dessa altura, na
/// largura única, com o topo no mesmo lugar (encostada nos Ajustes, ou onde
/// a pessoa a soltou). Não grava posição: quem encosta é só o laço; aqui o
/// tamanho muda numa operação só, com o topo fixo, e o [`Follow`] fica
/// avisado para a próxima comparação não contar como arraste. Roda na main
/// thread (comando síncrono).
pub fn fit(app: &AppHandle, h: f64) {
    let h = clamp_height(h);
    let Some(()) = current().as_mut().map(|c| {
        c.height = h;
        c.follow.resized();
    }) else {
        return;
    };
    #[cfg(target_os = "macos")]
    if let Some(window) = app.get_webview_window(LABEL) {
        if let Ok(ns_window) = window.ns_window() {
            super::helper_macos::resize_keep_top(ns_window, WIDTH, h);
        }
        refresh_shadow(&window);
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

    /// Tela de 1440×900 sem a barra de menus (25) nem o Dock (embaixo, 75).
    const AREA: Rect = Rect {
        x: 0.0,
        y: 25.0,
        w: 1440.0,
        h: 800.0,
    };

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    fn shown(front: bool) -> Settings {
        Settings::Shown {
            frame: rect(200.0, 100.0, 640.0, 520.0),
            area: AREA,
            front,
        }
    }

    fn labels(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn opening_a_permission_without_helper_closes_the_current_one() {
        let mut slot = None;
        assert!(begin(&mut slot, PermissionId::FullDiskAccess, "main", 1));
        let cur = slot.as_mut().unwrap();
        cur.height = 300.0;
        cur.follow.placed_at((10.0, 10.0));
        cur.follow.next((90.0, 10.0), None);
        // Outra com janelinha: reaproveita, geração nova, mesma altura, e
        // volta a seguir os Ajustes.
        assert!(begin(&mut slot, PermissionId::ScreenCapture, "tyba-a", 2));
        let cur = slot.as_ref().unwrap();
        assert_eq!(
            (cur.generation, cur.view.id, cur.height),
            (2, PermissionId::ScreenCapture, 300.0)
        );
        assert_eq!(cur.origin, "tyba-a");
        assert_eq!(cur.follow, Follow::default());
        // Sem janelinha: a aberta sai.
        assert!(!begin(&mut slot, PermissionId::AppData, "main", 3));
        assert!(slot.is_none());
        assert!(!begin(&mut slot, PermissionId::Microphone, "main", 4));
        assert!(slot.is_none());
    }

    #[test]
    fn waits_for_a_slow_settings_start_then_builds_beside_them() {
        let gone = &Settings::Gone;
        let hidden = &Settings::Hidden;
        // Partida lenta: espera o processo dos Ajustes até o limite.
        for t in 0..SETTINGS_WAIT {
            assert_eq!(show_step(false, false, gone, false, t), Show::Wait, "{t}");
        }
        assert_eq!(
            show_step(false, false, gone, false, SETTINGS_WAIT),
            Show::Close
        );
        // Rodando sem janela à vista: espera a janela, sem lugar para ir.
        assert_eq!(show_step(false, false, hidden, true, 9), Show::Wait);
        assert_eq!(show_step(false, false, &shown(true), false, 0), Show::Build);
        // A janela deles aparece no fim da espera: ainda cria.
        assert_eq!(
            show_step(false, false, &shown(true), true, SETTINGS_WAIT),
            Show::Build
        );
        assert_eq!(show_step(true, true, &shown(false), true, 5), Show::Move);
        // Reaproveitada de outra geração: já existe, só encosta.
        assert_eq!(show_step(false, true, &shown(true), false, 0), Show::Move);
    }

    #[test]
    fn settings_never_on_screen_end_the_loop_without_a_window() {
        // Rodando, mas sem janela à vista desde o começo: no limite, fecha
        // sem nunca ter criado a janelinha.
        let hidden = &Settings::Hidden;
        assert_eq!(
            show_step(false, false, hidden, true, SETTINGS_WAIT - 1),
            Show::Wait
        );
        assert_eq!(
            show_step(false, false, hidden, true, SETTINGS_WAIT),
            Show::Close
        );
        // Já criada: Ajustes fora da tela só escondem, por mais que demore.
        assert_eq!(show_step(true, true, hidden, true, 99), Show::Hide);
        assert_eq!(show_step(false, true, hidden, true, 99), Show::Hide);
    }

    #[test]
    fn hides_with_settings_off_screen_and_closes_with_them() {
        let gone = &Settings::Gone;
        let hidden = &Settings::Hidden;
        // Minimizados ou noutro espaço: esconde; voltaram: aparece.
        assert_eq!(show_step(true, true, hidden, true, 5), Show::Hide);
        assert_eq!(show_step(false, true, hidden, true, 0), Show::Hide);
        assert_eq!(show_step(true, true, &shown(true), true, 6), Show::Move);
        // Ajustes fechados depois de vistos rodando: fecha, mesmo dentro da
        // espera inicial.
        assert_eq!(show_step(true, true, gone, true, 1), Show::Close);
        assert_eq!(show_step(false, false, gone, true, 1), Show::Close);
        assert_eq!(show_step(false, true, gone, true, 0), Show::Close);
    }

    #[test]
    fn closed_from_outside_counts_as_cancel_and_is_not_rebuilt() {
        // Já vista e sumiu: fechada por fora, nunca recriada.
        assert_eq!(show_step(true, false, &shown(true), true, 5), Show::Close);
        assert_eq!(
            show_step(true, false, &Settings::Hidden, true, 9),
            Show::Close
        );
    }

    #[test]
    fn follows_settings_until_dragged_by_hand() {
        let mut f = Follow::default();
        // Primeira volta: vai para o lugar.
        assert_eq!(f.next((0.0, 0.0), Some((852.0, 100.0))), (852.0, 100.0));
        // Ainda onde o core pôs (arredondamento de pixel): segue os Ajustes.
        assert_eq!(f.next((852.4, 99.6), Some((900.0, 140.0))), (900.0, 140.0));
        // Sem os Ajustes à vista: fica onde está, sem contar como arraste.
        assert_eq!(f.next((900.0, 140.0), None), (900.0, 140.0));
        assert_eq!(f.next((900.0, 140.0), Some((950.0, 140.0))), (950.0, 140.0));
        // A pessoa arrastou: fica onde foi solta, até fechar.
        assert_eq!(f.next((400.0, 300.0), Some((950.0, 140.0))), (400.0, 300.0));
        assert_eq!(f.next((420.0, 310.0), Some((950.0, 140.0))), (420.0, 310.0));
        assert!(f.dragged);
    }

    #[test]
    fn a_resize_is_not_a_drag_but_a_real_move_is() {
        let mut f = Follow::default();
        assert_eq!(f.next((0.0, 0.0), Some((852.0, 100.0))), (852.0, 100.0));
        // Mudou de tamanho: o AppKit pode ter mexido no topo; não é arraste,
        // e volta para o lugar.
        f.resized();
        assert_eq!(f.next((852.0, 160.0), Some((852.0, 100.0))), (852.0, 100.0));
        assert!(!f.dragged);
        // O aviso vale uma comparação só.
        assert_eq!(f.next((852.0, 100.0), Some((852.0, 100.0))), (852.0, 100.0));
        // Moveu de verdade: é arraste.
        assert_eq!(f.next((500.0, 300.0), Some((852.0, 100.0))), (500.0, 300.0));
        assert!(f.dragged);
        // Arrastada, mudar de tamanho não a devolve aos Ajustes.
        f.resized();
        assert_eq!(f.next((500.0, 340.0), Some((852.0, 100.0))), (500.0, 340.0));
        assert!(f.dragged);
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
        assert!(!v.manual);
        assert_eq!(v.tick(PermissionState::Denied, 4), Step::Wait);
        assert!(!v.granted);
        assert_eq!(v.return_in, None);
        assert_eq!(v.tick(PermissionState::Granted, 3), Step::Wait);
        assert!(v.granted);
        assert_eq!(v.stale_panes, 3);
        assert_eq!(v.return_in, Some(3));
        assert_eq!(v.tick(PermissionState::Granted, 0), Step::Wait);
        assert_eq!(v.return_in, Some(2));
        // Confirmada não volta atrás, nem perde a contagem dos panes.
        assert_eq!(v.tick(PermissionState::Denied, 0), Step::Wait);
        assert_eq!(v.return_in, Some(1));
        assert!(v.granted);
        assert_eq!(v.stale_panes, 3);
        assert_eq!(v.tick(PermissionState::Unknown, 0), Step::Return);
    }

    /// Ferramentas de desenvolvedor: com a saída manual desde o começo, e a
    /// leitura, se chegar, ainda encerra a espera.
    #[test]
    fn developer_tools_can_be_closed_by_hand_or_confirmed_by_macos() {
        let mut v = HelperView::new(PermissionId::DeveloperTools);
        assert!(v.manual);
        for state in [PermissionState::NotAsked, PermissionState::Denied] {
            assert_eq!(v.tick(state, 0), Step::Wait);
            assert!(!v.granted);
        }
        assert_eq!(v.tick(PermissionState::Granted, 0), Step::Wait);
        assert!(v.granted);
        assert_eq!(v.return_in, Some(RETURN_SECS));
        // As outras com janelinha só esperam o macOS.
        assert!(!HelperView::new(PermissionId::FullDiskAccess).manual);
        assert!(!HelperView::new(PermissionId::ScreenCapture).manual);
    }

    #[test]
    fn sits_right_of_settings_top_aligned() {
        let settings = rect(200.0, 100.0, 640.0, 520.0);
        assert_eq!(place(settings, AREA, WIDTH, 260.0), (852.0, 100.0));
    }

    #[test]
    fn falls_to_the_left_then_over_the_sidebar() {
        // Sem espaço à direita: à esquerda, 12 de folga.
        let wide_right = rect(700.0, 100.0, 700.0, 520.0);
        assert_eq!(place(wide_right, AREA, WIDTH, 260.0), (368.0, 100.0));
        // Sem espaço dos dois lados: a borda direita na da barra lateral.
        let middle = rect(300.0, 100.0, 850.0, 520.0);
        assert_eq!(
            place(middle, AREA, WIDTH, 260.0),
            (300.0 + SETTINGS_SIDEBAR - WIDTH, 100.0)
        );
        // A barra começa perto demais da borda: na parte de baixo dos
        // Ajustes, alinhada à esquerda deles, base 12 acima da deles.
        let near_edge = rect(50.0, 100.0, 1300.0, 600.0);
        assert_eq!(
            place(near_edge, AREA, WIDTH, 260.0),
            (50.0, 100.0 + 600.0 - 260.0 - 12.0)
        );
    }

    #[test]
    fn maximized_settings_get_it_at_the_bottom_not_over_the_list() {
        // Antes: (0, 25), em cima da lista com o "+". Agora embaixo, à
        // esquerda, base 12 acima da dos Ajustes.
        let full = rect(0.0, 25.0, 1440.0, 800.0);
        assert_eq!(
            place(full, AREA, WIDTH, 260.0),
            (0.0, 25.0 + 800.0 - 260.0 - 12.0)
        );
        // Mais alta que os Ajustes baixos: presa à área visível.
        let short = rect(0.0, 25.0, 1440.0, 200.0);
        assert_eq!(place(short, AREA, WIDTH, 260.0), (0.0, 25.0));
    }

    #[test]
    fn stays_inside_the_visible_area() {
        // Ajustes baixos: sobe até caber acima do Dock, sem encolher.
        let low = rect(100.0, 700.0, 640.0, 520.0);
        assert_eq!(place(low, AREA, WIDTH, 260.0), (752.0, 565.0));
        // Tela secundária à esquerda da principal (x negativo), com a área
        // visível dela.
        let area = rect(-1920.0, 25.0, 1920.0, 1055.0);
        let settings = rect(-1000.0, 200.0, 640.0, 520.0);
        assert_eq!(
            place(settings, area, WIDTH, 260.0),
            (-1000.0 + 640.0 + 12.0, 200.0)
        );
        let edge = rect(-700.0, 200.0, 640.0, 520.0);
        assert_eq!(
            place(edge, area, WIDTH, 260.0),
            (-700.0 - 12.0 - WIDTH, 200.0)
        );
    }

    #[test]
    fn cocoa_rects_flip_to_the_top_of_the_main_screen() {
        // Área visível da principal (900 de altura): Dock 75, menu 25.
        assert_eq!(top_origin(0.0, 75.0, 1440.0, 800.0, 900.0), AREA);
        // Tela acima da principal: y negativo.
        assert_eq!(
            top_origin(0.0, 900.0, 1920.0, 1080.0, 900.0),
            rect(0.0, -1080.0, 1920.0, 1080.0)
        );
    }

    #[test]
    fn measured_height_is_clamped() {
        assert_eq!(clamp_height(260.0), 260.0);
        assert_eq!(clamp_height(10.0), MIN_H);
        assert_eq!(clamp_height(5000.0), MAX_H);
        assert_eq!(clamp_height(f64::NAN), MIN_H);
    }

    #[test]
    fn view_and_actions_serialize_for_the_page() {
        let v = HelperView::new(PermissionId::FullDiskAccess);
        assert_eq!(
            serde_json::to_value(&v).unwrap(),
            serde_json::json!({
                "id": "full_disk_access",
                "manual": false,
                "granted": false,
                "return_in": null,
                "stale_panes": 0,
            })
        );
        assert_eq!(
            serde_json::from_str::<HelperAction>("\"cancel\"").unwrap(),
            HelperAction::Cancel
        );
        assert_eq!(
            serde_json::from_str::<HelperAction>("\"return\"").unwrap(),
            HelperAction::Return
        );
        // "Ficar" é "cancel": não há mais ação própria.
        assert!(serde_json::from_str::<HelperAction>("\"stay\"").is_err());
        assert!(serde_json::from_str::<HelperAction>("\"open\"").is_err());
    }
}
