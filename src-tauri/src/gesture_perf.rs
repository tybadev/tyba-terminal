//! Tempo dos gestos de painel no log de diagnóstico ([`crate::diag`]): o que o
//! webview mediu (do clique ao quadro na tela) e quanto cada operação levou no
//! core. Só com o modo ligado.
//!
//! Regra dura: só entram nomes de [`GESTURES`]/[`STEPS`] e números. Nunca
//! pasta, título, comando, id ou conteúdo; nome fora da lista é recusado, e a
//! recusa não o repete.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

const TARGET: &str = "gesto";

/// As mesmas listas de `src/lib/gesturePerf.ts` (o teste de lá compara).
const GESTURES: &[&str] = &[
    "split_direita",
    "split_abaixo",
    "aba_nova",
    "pane_fechar",
    "aba_fechar",
    "barra_lateral",
    "git_abrir",
    "git_fechar",
    "arquivos_abrir",
    "arquivos_fechar",
    "docker_abrir",
    "docker_fechar",
    "inbox_abrir",
    "inbox_fechar",
    "config_abrir",
    "config_fechar",
    "subagente_abrir",
    "subagente_fechar",
    "orbit_abrir",
    "orbit_fechar",
];
const STEPS: &[&str] = &[
    "gesto",
    "sessao_ok",
    "ipc_ok",
    "layout_recebido",
    "commit",
    "primeiro_quadro",
    "xterm_open",
    "fit_agendado",
    "fit",
    "anim_fim",
];

/// Teto de panes numa aba; acima disso o número não é uma contagem real.
const MAX_PANES: u32 = 99;

/// Teto de linhas do webview por [`RATE_WINDOW`].
const RATE_MAX: u32 = 30;
const RATE_WINDOW: Duration = Duration::from_secs(10);

/// Janela fixa: [`RATE_MAX`] linhas, e zera quando a janela passa.
struct Rate(Option<(Instant, u32)>);

impl Rate {
    fn allow(&mut self, now: Instant) -> bool {
        match &mut self.0 {
            Some((start, count)) if now.duration_since(*start) < RATE_WINDOW => {
                *count += 1;
                *count <= RATE_MAX
            }
            slot => {
                *slot = Some((now, 1));
                true
            }
        }
    }
}

static RATE: Mutex<Rate> = Mutex::new(Rate(None));

/// A linha do gesto, ou a recusa.
fn front_line(name: &str, panes: u32, steps: &[(String, u32)]) -> Result<String, &'static str> {
    if !GESTURES.contains(&name) {
        return Err("gesto desconhecido");
    }
    if panes > MAX_PANES {
        return Err("panes demais");
    }
    if steps.len() > STEPS.len() {
        return Err("etapas demais");
    }
    let mut line = format!("front {name} panes={panes}");
    for (step, ms) in steps {
        if !STEPS.contains(&step.as_str()) {
            return Err("etapa desconhecida");
        }
        let _ = write!(line, " {step}={ms}");
    }
    Ok(line)
}

/// Um gesto medido pelo webview.
pub fn record(name: &str, panes: u32, steps: &[(String, u32)]) -> Result<(), &'static str> {
    if !crate::diag::enabled() {
        return Ok(());
    }
    let line = front_line(name, panes, steps)?;
    if !RATE.lock().allow(Instant::now()) {
        return Err("gestos demais");
    }
    crate::diag!(TARGET, "{line}");
    Ok(())
}

/// Mede até sair do escopo, por qualquer caminho de retorno.
#[must_use]
pub struct CoreTimer(Option<(&'static str, Instant)>);

/// `let _t = gesture_perf::time("split_pane");` — desligado, nem lê o relógio.
pub fn time(op: &'static str) -> CoreTimer {
    CoreTimer(crate::diag::enabled().then(|| (op, Instant::now())))
}

impl Drop for CoreTimer {
    fn drop(&mut self) {
        if let Some((op, started)) = self.0 {
            let ms = started.elapsed().as_secs_f64() * 1000.0;
            crate::diag!(TARGET, "core {op}={ms:.1}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(list: &[(&str, u32)]) -> Vec<(String, u32)> {
        list.iter().map(|(s, ms)| (s.to_string(), *ms)).collect()
    }

    #[test]
    fn only_allowlisted_names_and_numbers_reach_the_log() {
        let capture = crate::diag::TestCapture::start();
        record("pane_fechar", 3, &steps(&[("gesto", 0), ("ipc_ok", 171)])).unwrap();
        record("aba_fechar", MAX_PANES, &[]).unwrap();
        let refused = [
            record("/home/fulano/segredo", 1, &steps(&[("gesto", 0)])),
            record("pane_fechar\nforjada", 1, &[]),
            record("pane_fechar", 1, &steps(&[("titulo-da-sessao", 1)])),
            record("pane_fechar", 1, &steps(&[("fit", 1); 11])),
            record("pane_fechar", MAX_PANES + 1, &[]),
        ];
        for r in refused {
            let e = r.unwrap_err();
            assert!(!e.contains("fulano") && !e.contains("titulo"), "{e}");
        }
        let text = capture.text();
        let front: Vec<&str> = text
            .lines()
            .filter_map(|l| l.split_once("[gesto] front ").map(|(_, rest)| rest))
            .collect();
        assert_eq!(
            front,
            [
                "pane_fechar panes=3 gesto=0 ipc_ok=171",
                "aba_fechar panes=99"
            ],
            "{text}"
        );
        for leaked in ["fulano", "forjada", "titulo"] {
            assert!(!text.contains(leaked), "{text}");
        }
    }

    #[test]
    fn core_timer_logs_the_operation_and_the_number() {
        let capture = crate::diag::TestCapture::start();
        drop(time("teste_do_timer"));
        let text = capture.text();
        let ms = text
            .lines()
            .find_map(|l| l.split_once("[gesto] core teste_do_timer="))
            .map(|(_, ms)| ms)
            .unwrap_or_else(|| panic!("{text}"));
        assert!(ms.parse::<f64>().is_ok(), "{ms}");
    }

    #[test]
    fn rate_limit_holds_a_flood_and_reopens() {
        let mut rate = Rate(None);
        let t0 = Instant::now();
        for _ in 0..RATE_MAX {
            assert!(rate.allow(t0));
        }
        assert!(!rate.allow(t0));
        assert!(rate.allow(t0 + RATE_WINDOW));
    }
}
