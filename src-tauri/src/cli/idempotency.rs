//! `idempotency_key` do `tyba run` e do `tyba send`: o agente que repete o
//! pedido (timeout, conexão que caiu) não digita o comando duas vezes.
//!
//! Repetir a chave com o MESMO pedido devolve a resposta guardada — ok ou
//! erro, como veio da primeira vez; para tentar de novo, outra chave. A mesma
//! chave com outro pedido é recusada, e enquanto o primeiro ainda roda o
//! repetido é recusado (nunca roda em paralelo). Só em memória: some com o
//! app, com o prazo ([`TTL`]) ou quando a lista enche ([`MAX_KEYS`], sai a
//! mais velha já respondida).

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::{ControlRequest, ControlResponse, EXIT_FAILURE, EXIT_USAGE};

pub const MAX_KEY_LEN: usize = 128;
pub const MAX_KEYS: usize = 256;
pub const TTL: Duration = Duration::from_secs(10 * 60);

/// Uma chave aceitável: 1–128 caracteres de `[A-Za-z0-9._:-]` (um UUID, um
/// hash, `build-42`). Nada de espaço nem controle: ela volta em mensagens.
pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_KEY_LEN
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

enum Entry {
    Running {
        fingerprint: String,
    },
    Done {
        fingerprint: String,
        at: Instant,
        response: ControlResponse,
    },
}

impl Entry {
    fn fingerprint(&self) -> &str {
        match self {
            Entry::Running { fingerprint } | Entry::Done { fingerprint, .. } => fingerprint,
        }
    }
}

#[derive(Default)]
pub struct Cache {
    entries: Mutex<HashMap<String, Entry>>,
}

static CACHE: LazyLock<Cache> = LazyLock::new(Cache::default);

/// A lista do app.
pub fn cache() -> &'static Cache {
    &CACHE
}

/// O pedido sem a chave: o que precisa ser igual para a repetição valer.
fn fingerprint(request: &ControlRequest) -> String {
    let mut bare = request.clone();
    bare.idempotency_key = None;
    serde_json::to_string(&bare).unwrap_or_default()
}

/// Tira a marca de "rodando" se o pedido não chegou ao fim (pânico).
struct RunningGuard<'a> {
    cache: &'a Cache,
    slot: String,
    finished: bool,
}

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.cache.entries.lock().remove(&self.slot);
        }
    }
}

impl Cache {
    /// Roda `f` uma vez por chave. Sem chave, só roda.
    pub fn run(
        &self,
        request: &ControlRequest,
        f: impl FnOnce() -> ControlResponse,
    ) -> ControlResponse {
        self.run_at(request, Instant::now(), f)
    }

    fn run_at(
        &self,
        request: &ControlRequest,
        now: Instant,
        f: impl FnOnce() -> ControlResponse,
    ) -> ControlResponse {
        let Some(key) = request.idempotency_key.as_deref() else {
            return f();
        };
        if !valid_key(key) {
            return ControlResponse::error(
                EXIT_USAGE,
                format!(
                    "a chave de idempotência tem de ter 1 a {MAX_KEY_LEN} caracteres de A-Z, a-z, 0-9, '.', '_', ':' ou '-'"
                ),
            );
        }
        let slot = format!("{}\0{key}", request.op);
        let print = fingerprint(request);
        {
            let mut entries = self.entries.lock();
            entries.retain(|_, e| match e {
                Entry::Done { at, .. } => now.saturating_duration_since(*at) < TTL,
                Entry::Running { .. } => true,
            });
            if let Some(entry) = entries.get(&slot) {
                if entry.fingerprint() != print {
                    return ControlResponse::error(
                        EXIT_USAGE,
                        "essa chave de idempotência já foi usada com outro pedido",
                    );
                }
                return match entry {
                    Entry::Done { response, .. } => response.clone(),
                    Entry::Running { .. } => ControlResponse::error(
                        EXIT_FAILURE,
                        "o pedido com essa chave ainda está rodando",
                    ),
                };
            }
            if entries.len() >= MAX_KEYS {
                let oldest = entries
                    .iter()
                    .filter_map(|(k, e)| match e {
                        Entry::Done { at, .. } => Some((k.clone(), *at)),
                        Entry::Running { .. } => None,
                    })
                    .min_by_key(|(_, at)| *at)
                    .map(|(k, _)| k);
                match oldest {
                    Some(k) => {
                        entries.remove(&k);
                    }
                    None => {
                        return ControlResponse::error(
                            EXIT_FAILURE,
                            "pedidos demais com chave em andamento; tente de novo",
                        )
                    }
                }
            }
            entries.insert(
                slot.clone(),
                Entry::Running {
                    fingerprint: print.clone(),
                },
            );
        }
        let mut guard = RunningGuard {
            cache: self,
            slot,
            finished: false,
        };
        let response = f();
        self.entries.lock().insert(
            guard.slot.clone(),
            Entry::Done {
                fingerprint: print,
                at: now.max(Instant::now()),
                response: response.clone(),
            },
        );
        guard.finished = true;
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn request(op: &str, key: Option<&str>, command: &str) -> ControlRequest {
        ControlRequest {
            v: super::super::PROTOCOL_VERSION,
            op: op.into(),
            command: Some(command.into()),
            idempotency_key: key.map(Into::into),
            ..Default::default()
        }
    }

    fn ok(n: u32) -> ControlResponse {
        ControlResponse::ok(serde_json::json!({ "n": n }))
    }

    #[test]
    fn the_same_key_and_request_runs_once_and_replays_the_answer() {
        let cache = Cache::default();
        let calls = Cell::new(0);
        let req = request("run", Some("k-1"), "make");
        let call = || {
            calls.set(calls.get() + 1);
            ok(calls.get())
        };
        let first = cache.run(&req, call);
        let again = cache.run(&req, call);
        assert_eq!(first, ok(1));
        assert_eq!(again, ok(1));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn errors_are_replayed_too() {
        let cache = Cache::default();
        let req = request("send", Some("k"), "oi");
        let refused = ControlResponse::error(EXIT_FAILURE, "agente ocupado");
        assert_eq!(cache.run(&req, || refused.clone()), refused);
        assert_eq!(cache.run(&req, || ok(2)), refused);
    }

    #[test]
    fn without_a_key_every_call_runs() {
        let cache = Cache::default();
        let calls = Cell::new(0);
        let req = request("run", None, "make");
        for _ in 0..3 {
            cache.run(&req, || {
                calls.set(calls.get() + 1);
                ok(0)
            });
        }
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn the_same_key_with_another_request_is_refused() {
        let cache = Cache::default();
        cache.run(&request("run", Some("k"), "make"), || ok(1));
        let other = cache.run(&request("run", Some("k"), "rm -rf build"), || ok(2));
        assert_eq!(other.code, Some(EXIT_USAGE));
        // Outra operação é outro espaço de chaves.
        assert_eq!(cache.run(&request("send", Some("k"), "x"), || ok(3)), ok(3));
    }

    #[test]
    fn a_repeat_while_the_first_still_runs_is_refused_not_run() {
        let cache = Cache::default();
        let req = request("run", Some("k"), "sleep 9");
        let inner = cache.run(&req, || {
            let nested = cache.run(&req, || ok(99));
            assert_eq!(nested.code, Some(EXIT_FAILURE));
            ok(1)
        });
        assert_eq!(inner, ok(1));
    }

    #[test]
    fn bad_keys_are_usage_errors() {
        let cache = Cache::default();
        for key in [
            "",
            "com espaço",
            "quebra\nde linha",
            &"x".repeat(MAX_KEY_LEN + 1),
        ] {
            let response = cache.run(&request("run", Some(key), "make"), || ok(1));
            assert_eq!(response.code, Some(EXIT_USAGE), "{key:?}");
        }
        assert!(valid_key(&"x".repeat(MAX_KEY_LEN)));
        assert!(valid_key("0a1b2c3d-0000-4000-8000-00000000aaa1"));
    }

    #[test]
    fn keys_expire_and_the_list_is_capped() {
        let cache = Cache::default();
        let start = Instant::now();
        let req = request("run", Some("velha"), "make");
        cache.run_at(&req, start, || ok(1));
        let later = start + TTL + Duration::from_secs(1);
        assert_eq!(cache.run_at(&req, later, || ok(2)), ok(2), "expirou");

        for i in 0..MAX_KEYS + 10 {
            let key = format!("k{i}");
            let at = later + Duration::from_millis(i as u64);
            cache.run_at(&request("run", Some(&key), "make"), at, || ok(0));
        }
        assert!(cache.entries.lock().len() <= MAX_KEYS);
    }

    #[test]
    fn a_panic_does_not_leave_the_key_stuck_running() {
        let cache = Cache::default();
        let req = request("run", Some("k"), "make");
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            cache.run(&req, || panic!("boom"));
        }));
        assert!(panicked.is_err());
        assert_eq!(cache.run(&req, || ok(1)), ok(1));
    }
}
