//! Os tetos do portão (T5) antes do handshake: taxa de tentativas por nó e
//! global, e as vagas de conexão (em handshake e no total).
//!
//! A taxa é um balde de fichas por `StableNodeID` **e** um global: o
//! coordenador comprometido troca de identidade à vontade, e só o global o
//! segura. Uma tentativa gasta uma ficha dos dois baldes, ou de nenhum.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Quantos nós o mapa da taxa guarda; cheio, saem os de balde cheio (que
/// não fazem diferença), e se nenhum estiver cheio a tentativa é recusada.
pub const MAX_NODES: usize = 1024;

#[derive(Debug, Clone, Copy)]
pub struct Rate {
    pub burst: f64,
    pub per_sec: f64,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn full(r: Rate, now: Instant) -> Bucket {
        Bucket {
            tokens: r.burst,
            at: now,
        }
    }

    fn refill(&mut self, r: Rate, now: Instant) {
        let dt = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + dt * r.per_sec).min(r.burst);
        self.at = now;
    }
}

struct Buckets {
    global: Bucket,
    nodes: HashMap<String, Bucket>,
}

pub struct RateLimit {
    node: Rate,
    global: Rate,
    inner: Mutex<Buckets>,
}

impl RateLimit {
    pub fn new(node: Rate, global: Rate) -> RateLimit {
        let now = Instant::now();
        RateLimit {
            node,
            global,
            inner: Mutex::new(Buckets {
                global: Bucket::full(global, now),
                nodes: HashMap::new(),
            }),
        }
    }

    /// Uma tentativa de `node` agora.
    pub fn take(&self, node: &str, now: Instant) -> bool {
        let mut b = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        b.global.refill(self.global, now);
        if b.global.tokens < 1.0 {
            return false;
        }
        if !b.nodes.contains_key(node) && b.nodes.len() >= MAX_NODES {
            let r = self.node;
            b.nodes.retain(|_, k| {
                k.refill(r, now);
                k.tokens < r.burst
            });
            if b.nodes.len() >= MAX_NODES {
                return false;
            }
        }
        let r = self.node;
        let k = b
            .nodes
            .entry(node.to_string())
            .or_insert_with(|| Bucket::full(r, now));
        k.refill(r, now);
        if k.tokens < 1.0 {
            return false;
        }
        k.tokens -= 1.0;
        b.global.tokens -= 1.0;
        true
    }
}

/// Uma vaga num contador com teto; solta no `drop`.
pub struct Slot(Arc<AtomicUsize>);

impl Slot {
    pub fn take(counter: &Arc<AtomicUsize>, max: usize) -> Option<Slot> {
        counter
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < max).then_some(n + 1)
            })
            .ok()
            .map(|_| Slot(counter.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const NODE: Rate = Rate {
        burst: 3.0,
        per_sec: 1.0,
    };
    const GLOBAL: Rate = Rate {
        burst: 5.0,
        per_sec: 2.0,
    };

    #[test]
    fn per_node_burst_then_refill() {
        let r = RateLimit::new(NODE, GLOBAL);
        let t = Instant::now();
        assert!((0..3).all(|_| r.take("nA", t)));
        assert!(!r.take("nA", t));
        // Outro nó ainda passa: o teto é por nó.
        assert!(r.take("nB", t));
        assert!(r.take("nA", t + Duration::from_millis(1100)));
    }

    /// O coordenador comprometido troca de nó a cada tentativa: só o global
    /// segura, e um nó recusado pelo global não gasta a própria ficha.
    #[test]
    fn global_caps_identity_switching() {
        let r = RateLimit::new(NODE, GLOBAL);
        let t = Instant::now();
        let passed = (0..100).filter(|i| r.take(&format!("n{i}"), t)).count();
        assert_eq!(passed, 5);
        assert!(!r.take("nLEGIT", t));
        let later = t + Duration::from_secs(1);
        assert!(r.take("nLEGIT", later));
    }

    #[test]
    fn full_map_evicts_idle_nodes_or_refuses() {
        let r = RateLimit::new(
            NODE,
            Rate {
                burst: 1e9,
                per_sec: 1e9,
            },
        );
        let t = Instant::now();
        for i in 0..MAX_NODES {
            assert!(r.take(&format!("n{i}"), t));
        }
        // Todos gastaram uma ficha agora: ninguém sai, o novo é recusado.
        assert!(!r.take("nNEW", t));
        // Depois de recarregarem, saem e o novo entra.
        assert!(r.take("nNEW", t + Duration::from_secs(5)));
    }

    #[test]
    fn slots_cap_and_free_on_drop() {
        let c = Arc::new(AtomicUsize::new(0));
        let a = Slot::take(&c, 2).unwrap();
        let _b = Slot::take(&c, 2).unwrap();
        assert!(Slot::take(&c, 2).is_none());
        drop(a);
        assert!(Slot::take(&c, 2).is_some());
    }
}
