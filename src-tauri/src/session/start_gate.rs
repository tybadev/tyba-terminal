//! Uma abertura por vez a partir da tela de início de cada janela.
//!
//! A tela só sai do ar quando a sessão nasce, então cliques espaçados, em linhas
//! diferentes, ou Enter segurado chegavam ao core como N pedidos e viravam N
//! sessões. Enquanto o pedido da janela está em andamento, o segundo é recusado.
//! Quem libera é o `Drop` do [`Ticket`] — sucesso, erro ou cancelamento.

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::Mutex;

/// Código do erro do pedido recusado; o webview o ignora em silêncio.
pub const BUSY: &str = "session.start_in_progress";

#[derive(Default)]
pub struct StartGate {
    windows: Mutex<HashSet<String>>,
}

pub type SharedStartGate = Arc<StartGate>;

impl StartGate {
    /// Entra se a janela `label` não tem abertura em andamento.
    pub fn begin(self: &Arc<Self>, label: &str) -> Result<Ticket, crate::error::AppError> {
        if !self.windows.lock().insert(label.to_string()) {
            return Err(crate::error::AppError::new(BUSY));
        }
        Ok(Ticket {
            gate: Arc::clone(self),
            label: label.to_string(),
        })
    }
}

/// A vez de uma janela: solto, ela pode abrir de novo.
pub struct Ticket {
    gate: Arc<StartGate>,
    label: String,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.gate.windows.lock().remove(&self.label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_opening_of_the_same_window_is_refused_until_the_first_ends() {
        let gate = Arc::new(StartGate::default());
        let first = gate.begin("main").unwrap();
        assert_eq!(gate.begin("main").err().unwrap().code, BUSY);
        // A recusa não pode soltar a vez de quem está abrindo.
        assert!(gate.begin("main").is_err());
        drop(first);
        assert!(gate.begin("main").is_ok());
    }

    #[test]
    fn windows_are_independent() {
        let gate = Arc::new(StartGate::default());
        let _main = gate.begin("main").unwrap();
        assert!(gate.begin("w2").is_ok());
    }

    #[test]
    fn concurrent_requests_admit_exactly_one() {
        let gate = Arc::new(StartGate::default());
        let tickets: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..16)
                .map(|_| s.spawn(|| gate.begin("main").ok()))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(tickets.iter().flatten().count(), 1);
    }
}
