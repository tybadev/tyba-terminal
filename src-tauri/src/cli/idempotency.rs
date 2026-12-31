//! `idempotency_key` do `tyba run` e do `tyba send`: o agente que repete o
//! pedido (timeout, conexão que caiu) não digita o comando duas vezes.
//!
//! Repetir a chave com o MESMO pedido devolve a resposta guardada — ok ou
//! erro, como veio da primeira vez; para tentar de novo, outra chave. A mesma
//! chave com outro pedido é recusada, e enquanto o primeiro ainda roda o
//! repetido é recusado (nunca roda em paralelo). Só em memória: some com o
//! app, com o prazo ([`TTL`]) ou quando a lista enche ([`MAX_KEYS`], sai a
//! mais velha já respondida).
//!
//! Cada chave pertence a uma origem ([`Origin`]): o `tyba` daqui ou a CLI
//! de uma sessão remota (`relay:<host_id>:`). Uma origem nunca lê a chave de
//! outra, e a remota só expulsa as próprias quando a lista enche.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::{ControlRequest, ControlResponse, EXIT_FAILURE, EXIT_USAGE};

pub const MAX_KEY_LEN: usize = 128;
pub const MAX_KEYS: usize = 256;
/// Chaves de um mesmo host remoto: um host não enche a lista dos outros
/// (revisão do ede81d94, B5). Cheia, ele expulsa só as próprias.
pub const MAX_KEYS_PER_HOST: usize = 64;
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

/// Quem pediu: o espaço de chaves do pedido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin<'a> {
    /// O `tyba` desta máquina (`control.sock`).
    Local,
    /// A CLI de uma sessão remota do host `host_id`, pelo relay.
    Relay { host_id: &'a str },
}

impl Origin<'_> {
    /// O prefixo das chaves da origem: vazio para a local, `relay:<host>:`
    /// para a remota.
    fn prefix(&self) -> String {
        match self {
            Origin::Local => String::new(),
            Origin::Relay { host_id } => format!("relay:{host_id}:"),
        }
    }
}

#[derive(Default)]
pub struct Cache {
    /// (prefixo da origem, `op\0chave`) → entrada. A origem fica fora do
    /// texto da chave: nenhum `op` ou `host_id` forja a chave de outra.
    entries: Mutex<HashMap<(String, String), Entry>>,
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
    slot: (String, String),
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
    /// Roda `f` uma vez por chave do `tyba` local. Sem chave, só roda.
    pub fn run(
        &self,
        request: &ControlRequest,
        f: impl FnOnce() -> ControlResponse,
    ) -> ControlResponse {
        self.run_for(Origin::Local, request, f)
    }

    /// [`Cache::run`] no espaço de chaves de `origin`.
    pub fn run_for(
        &self,
        origin: Origin<'_>,
        request: &ControlRequest,
        f: impl FnOnce() -> ControlResponse,
    ) -> ControlResponse {
        self.run_at(origin, request, Instant::now(), f)
    }

    fn run_at(
        &self,
        origin: Origin<'_>,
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
                    "the idempotency key must be 1 to {MAX_KEY_LEN} characters of A-Z, a-z, 0-9, '.', '_', ':' or '-'"
                ),
            );
        }
        let prefix = origin.prefix();
        let slot = (prefix.clone(), format!("{}\0{key}", request.op));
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
                        "this idempotency key was already used with a different request",
                    );
                }
                return match entry {
                    Entry::Done { response, .. } => response.clone(),
                    Entry::Running { .. } => ControlResponse::error(
                        EXIT_FAILURE,
                        "the request with this key is still running",
                    ),
                };
            }
            let own = |owner: &String| *owner == prefix;
            let full_for_host = origin != Origin::Local
                && entries.keys().filter(|(owner, _)| own(owner)).count() >= MAX_KEYS_PER_HOST;
            if full_for_host || entries.len() >= MAX_KEYS {
                // A local expulsa qualquer uma; a remota, só as próprias.
                let oldest = entries
                    .iter()
                    .filter(|((owner, _), _)| origin == Origin::Local || own(owner))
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
                            "too many keyed requests in progress; try again",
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
        cache.run_at(Origin::Local, &req, start, || ok(1));
        let later = start + TTL + Duration::from_secs(1);
        assert_eq!(
            cache.run_at(Origin::Local, &req, later, || ok(2)),
            ok(2),
            "expirou"
        );

        for i in 0..MAX_KEYS + 10 {
            let key = format!("k{i}");
            let at = later + Duration::from_millis(i as u64);
            cache.run_at(
                Origin::Local,
                &request("run", Some(&key), "make"),
                at,
                || ok(0),
            );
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

    const HOST: Origin<'static> = Origin::Relay {
        host_id: "tailnet:00aa",
    };

    #[test]
    fn a_relay_key_never_reads_a_local_entry() {
        let cache = Cache::default();
        let req = request("run", Some("k"), "make");
        assert_eq!(cache.run(&req, || ok(1)), ok(1));
        // A mesma chave e o mesmo pedido, vindos do remoto: roda de novo, no
        // espaço dele, sem ver a resposta local.
        assert_eq!(cache.run_for(HOST, &req, || ok(2)), ok(2));
        assert_eq!(cache.run_for(HOST, &req, || ok(3)), ok(2));
        assert_eq!(cache.run(&req, || ok(4)), ok(1));
        // Outro host é outro espaço também.
        let other = Origin::Relay {
            host_id: "tailnet:00bb",
        };
        assert_eq!(cache.run_for(other, &req, || ok(5)), ok(5));
        // E a local segue com o próprio pedido guardado.
        let changed = request("run", Some("k"), "rm -rf build");
        assert_eq!(cache.run(&changed, || ok(6)).code, Some(EXIT_USAGE));
    }

    #[test]
    fn a_relay_origin_cannot_forge_a_local_slot() {
        let cache = Cache::default();
        let req = request("run", Some("k"), "make");
        cache.run(&req, || ok(1));
        // Um host cujo id imita o formato da chave local não alcança a local.
        for host_id in ["", "run\0k", ":"] {
            let origin = Origin::Relay { host_id };
            assert_eq!(cache.run_for(origin, &req, || ok(7)), ok(7), "{host_id:?}");
        }
    }

    #[test]
    fn a_full_list_makes_the_relay_evict_only_its_own_entries() {
        let cache = Cache::default();
        let start = Instant::now();
        for i in 0..MAX_KEYS {
            let at = start + Duration::from_millis(i as u64);
            let key = format!("l{i}");
            cache.run_at(
                Origin::Local,
                &request("run", Some(&key), "make"),
                at,
                || ok(0),
            );
        }
        let later = start + Duration::from_secs(1);
        // Lista cheia só de chaves locais: o remoto é recusado, nada sai.
        let refused = cache.run_at(HOST, &request("run", Some("r"), "make"), later, || ok(1));
        assert_eq!(refused.code, Some(EXIT_FAILURE));
        assert_eq!(cache.entries.lock().len(), MAX_KEYS);
        assert!(cache
            .entries
            .lock()
            .contains_key(&(String::new(), "run\0l0".into())));

        // Com uma chave própria na lista, o remoto expulsa essa, não a local.
        let cache = Cache::default();
        cache.run_at(HOST, &request("run", Some("r0"), "make"), start, || ok(0));
        for i in 1..MAX_KEYS {
            let at = start + Duration::from_millis(i as u64);
            let key = format!("l{i}");
            cache.run_at(
                Origin::Local,
                &request("run", Some(&key), "make"),
                at,
                || ok(0),
            );
        }
        let fresh = cache.run_at(HOST, &request("run", Some("r1"), "make"), later, || ok(9));
        assert_eq!(fresh, ok(9));
        let entries = cache.entries.lock();
        assert_eq!(entries.len(), MAX_KEYS);
        assert!(!entries.contains_key(&("relay:tailnet:00aa:".into(), "run\0r0".into())));
        assert!(entries.contains_key(&(String::new(), "run\0l1".into())));
    }

    #[test]
    fn a_relay_host_keeps_at_most_its_quota_of_keys() {
        let cache = Cache::default();
        let start = Instant::now();
        let other = Origin::Relay { host_id: "h-outro" };
        cache.run_at(other, &request("run", Some("o"), "make"), start, || ok(0));
        for i in 0..MAX_KEYS_PER_HOST + 10 {
            let at = start + Duration::from_millis(1 + i as u64);
            let key = format!("r{i}");
            assert_eq!(
                cache.run_at(HOST, &request("run", Some(&key), "make"), at, || ok(1)),
                ok(1)
            );
        }
        let entries = cache.entries.lock();
        let mine = entries
            .keys()
            .filter(|(owner, _)| owner == "relay:tailnet:00aa:")
            .count();
        assert_eq!(mine, MAX_KEYS_PER_HOST);
        // As mais velhas dele saíram; a do outro host ficou.
        assert!(!entries.contains_key(&("relay:tailnet:00aa:".into(), "run\0r0".into())));
        assert!(entries.contains_key(&("relay:h-outro:".into(), "run\0o".into())));
    }
}
