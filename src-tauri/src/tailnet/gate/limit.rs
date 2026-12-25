//! Os tetos do portão (T5): antes do handshake, a taxa de tentativas por nó
//! e global e as vagas de conexão (em handshake no total e por nó, e no
//! total); depois, as sessões que o portão abriu ([`Sessions`]).
//!
//! A taxa é um balde de fichas por `StableNodeID` **e** um global: o
//! coordenador comprometido troca de identidade à vontade, e só o global o
//! segura. Uma tentativa gasta uma ficha dos dois baldes, ou de nenhum.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::tailnet::identity::PublicKey;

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
        // Laço de compare_exchange à mão: `fetch_update` está obsoleto no
        // Rust mais novo do CI e `try_update` não existe no daqui.
        let mut n = counter.load(Ordering::SeqCst);
        loop {
            if n >= max {
                return None;
            }
            match counter.compare_exchange_weak(n, n + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some(Slot(counter.clone())),
                Err(now) => n = now,
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Vagas por chave (o `StableNodeID`): um nó não pareado não ocupa sozinho
/// todas as vagas de handshake. O mapa só tem chave com vaga ocupada.
#[derive(Default)]
pub struct KeySlots(Mutex<HashMap<String, usize>>);

/// Uma vaga de [`KeySlots`]; solta no `drop`.
pub struct KeySlot {
    slots: Arc<KeySlots>,
    key: String,
}

impl KeySlots {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn take(slots: &Arc<KeySlots>, key: &str, max: usize) -> Option<KeySlot> {
        let mut m = slots.lock();
        let n = m.entry(key.to_string()).or_insert(0);
        if *n >= max {
            if *n == 0 {
                m.remove(key);
            }
            return None;
        }
        *n += 1;
        Some(KeySlot {
            slots: slots.clone(),
            key: key.to_string(),
        })
    }
}

impl Drop for KeySlot {
    fn drop(&mut self) {
        let mut m = self.slots.lock();
        if let Some(n) = m.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.key);
            }
        }
    }
}

/// Um `rid` da CLI remota em aberto: o aparelho e a ponte que o receberam.
struct Rid {
    device: PublicKey,
    conn: u64,
    at: Instant,
}

/// Os `rid` da CLI remota que o portão repassou e ainda esperam resposta
/// (fatia 7 da CLI remota). Um `RelayReply` só vai ao daemon se o `rid`
/// está aqui, para o MESMO aparelho e a MESMA ponte que receberam o
/// `RelayAsk`, e sai daqui ao passar (uso único). Teto por aparelho e no
/// total: acima dele o `RelayAsk` não é repassado (sem fila; o daemon
/// encerra o pedido no prazo dele). O `rid` vence em `ttl` (o prazo do
/// daemon e folga).
pub struct RelayRids {
    max_total: usize,
    max_per_device: usize,
    ttl: Duration,
    inner: Mutex<HashMap<String, Rid>>,
}

impl RelayRids {
    pub fn new(max_total: usize, max_per_device: usize, ttl: Duration) -> RelayRids {
        RelayRids {
            max_total,
            max_per_device,
            ttl,
            inner: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Rid>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// O `RelayAsk` com este `rid` vai sair para `device` pela ponte `conn`.
    /// `false` (não sai): `rid` repetido, ou o teto do aparelho ou do total.
    pub fn issue(&self, rid: &str, device: &PublicKey, conn: u64, now: Instant) -> bool {
        let mut m = self.lock();
        m.retain(|_, r| now.saturating_duration_since(r.at) < self.ttl);
        if m.contains_key(rid) {
            return false;
        }
        let mine = m.values().filter(|r| r.device == *device).count();
        if m.len() >= self.max_total || mine >= self.max_per_device {
            return false;
        }
        m.insert(
            rid.to_string(),
            Rid {
                device: *device,
                conn,
                at: now,
            },
        );
        true
    }

    /// O `RelayReply` de `device` pela ponte `conn` pode ir ao daemon? Só
    /// uma vez, só de quem recebeu o `RelayAsk`, e dentro do prazo. A
    /// tentativa de outro aparelho (ou de outra ponte) não gasta o `rid`.
    pub fn redeem(&self, rid: &str, device: &PublicKey, conn: u64, now: Instant) -> bool {
        let mut m = self.lock();
        match m.get(rid) {
            Some(r) if r.device == *device && r.conn == conn => {}
            _ => return false,
        }
        m.remove(rid)
            .is_some_and(|r| now.saturating_duration_since(r.at) < self.ttl)
    }

    /// A ponte `conn` acabou: os `rid` dela não voltam mais (o daemon já os
    /// falhou) e deixam de contar no teto do aparelho.
    pub fn forget_conn(&self, conn: u64) {
        self.lock().retain(|_, r| r.conn != conn);
    }

    #[cfg(test)]
    pub fn open(&self) -> usize {
        self.lock().len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// O spawn foi ao daemon, sem resposta ainda.
    Opening,
    Open,
}

/// Por que o portão não reserva a sessão.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Full {
    /// O teto (no total ou do aparelho).
    Cap,
    /// O id já está na tabela.
    Taken,
    /// A tabela não foi guardada ([`super::owners`]): sem isso, depois de o
    /// app reiniciar, a revogação não mataria esta sessão.
    Store,
}

/// Grava a tabela inteira (id → aparelho), a cada mudança.
pub type Store = Box<dyn Fn(&[(Uuid, PublicKey)]) -> Result<(), String> + Send + Sync>;

/// As sessões que o portão abriu, com o aparelho de cada uma (id →
/// aparelho): o teto no total e por aparelho, o que a revogação mata e o
/// "aparelho X nesta sessão" da T7. Só um `Spawned` (o id é novo no daemon)
/// põe uma sessão como aberta; a que está abrindo conta no teto, mas nunca
/// é morta (o id pode ser o de uma sessão que não é do portão, e o daemon
/// vai recusá-lo).
pub struct Sessions {
    max_total: usize,
    max_per_device: usize,
    inner: Mutex<HashMap<Uuid, (PublicKey, Phase)>>,
    store: Option<Store>,
}

impl Sessions {
    pub fn new(max_total: usize, max_per_device: usize) -> Sessions {
        Sessions {
            max_total,
            max_per_device,
            inner: Mutex::default(),
            store: None,
        }
    }

    /// Com a tabela guardada: `loaded` (a de antes de o app reiniciar) entra
    /// aberta, e cada mudança é gravada por `store`. A reserva que não é
    /// gravada não acontece; as remoções que falham ao gravar ficam só na
    /// memória (no pior caso, o próximo app tenta matar um id que já não
    /// existe).
    pub fn with_store(
        max_total: usize,
        max_per_device: usize,
        loaded: Vec<(Uuid, PublicKey)>,
        store: Store,
    ) -> Sessions {
        let inner = loaded
            .into_iter()
            .map(|(id, k)| (id, (k, Phase::Open)))
            .collect();
        Sessions {
            max_total,
            max_per_device,
            inner: Mutex::new(inner),
            store: Some(store),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, (PublicKey, Phase)>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Grava a tabela (sob a trava: as gravações saem na ordem das
    /// mudanças). A que está abrindo também vai: o spawn dela pode ter
    /// chegado ao daemon.
    fn persist(&self, m: &HashMap<Uuid, (PublicKey, Phase)>) -> Result<(), String> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let all: Vec<(Uuid, PublicKey)> = m.iter().map(|(id, (k, _))| (*id, *k)).collect();
        store(&all)
    }

    /// Reserva `id` para `device`, antes de mandar o spawn.
    pub fn reserve(&self, id: Uuid, device: &PublicKey) -> Result<(), Full> {
        let mut m = self.lock();
        if m.contains_key(&id) {
            return Err(Full::Taken);
        }
        let mine = m.values().filter(|(k, _)| k == device).count();
        if m.len() >= self.max_total || mine >= self.max_per_device {
            return Err(Full::Cap);
        }
        m.insert(id, (*device, Phase::Opening));
        if self.persist(&m).is_err() {
            m.remove(&id);
            return Err(Full::Store);
        }
        Ok(())
    }

    /// O `Spawned` chegou. `false`: a reserva não está mais aqui (o aparelho
    /// foi revogado no meio): a sessão é do portão e tem de morrer.
    pub fn confirm(&self, id: Uuid) -> bool {
        match self.lock().get_mut(&id) {
            Some((_, phase @ Phase::Opening)) => {
                *phase = Phase::Open;
                true
            }
            _ => false,
        }
    }

    /// O spawn não aconteceu: solta a reserva (nunca uma sessão aberta).
    pub fn cancel(&self, id: Uuid) {
        let mut m = self.lock();
        if m.get(&id).is_some_and(|(_, p)| *p == Phase::Opening) {
            m.remove(&id);
            let _ = self.persist(&m);
        }
    }

    /// A sessão morreu (o portão a matou): sai da tabela, aberta ou não.
    pub fn forget(&self, id: Uuid) {
        let mut m = self.lock();
        if m.remove(&id).is_some() {
            let _ = self.persist(&m);
        }
    }

    /// Tira da tabela as sessões de `device` (todas, com `None`) e devolve
    /// as abertas, para matar. As que estão abrindo saem sem morrer: o
    /// `Spawned` delas acha a tabela sem a reserva ([`Sessions::confirm`]).
    pub fn take(&self, device: Option<&PublicKey>) -> Vec<Uuid> {
        let mut m = self.lock();
        let before = m.len();
        let mut open = Vec::new();
        m.retain(|id, (k, phase)| {
            if device.is_some_and(|d| d != k) {
                return true;
            }
            if *phase == Phase::Open {
                open.push(*id);
            }
            false
        });
        if m.len() != before {
            let _ = self.persist(&m);
        }
        open
    }

    /// Esquece as abertas que o daemon não tem mais vivas. `true` se
    /// alguma saiu.
    pub fn retain_alive(&self, alive: &[Uuid]) -> bool {
        let mut m = self.lock();
        let before = m.len();
        m.retain(|id, (_, phase)| *phase == Phase::Opening || alive.contains(id));
        let changed = m.len() != before;
        if changed {
            let _ = self.persist(&m);
        }
        changed
    }

    /// A sessão `id` foi aberta pelo portão para `device` (e já abriu)?
    /// Sessão da grade, de outro aparelho ou ainda abrindo: não.
    pub fn opened_by(&self, id: Uuid, device: &PublicKey) -> bool {
        self.lock()
            .get(&id)
            .is_some_and(|(k, p)| k == device && *p == Phase::Open)
    }

    /// As sessões abertas e o aparelho de cada uma (para a T7).
    pub fn open(&self) -> Vec<(Uuid, PublicKey)> {
        self.lock()
            .iter()
            .filter(|(_, (_, p))| *p == Phase::Open)
            .map(|(id, (k, _))| (*id, *k))
            .collect()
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

    fn device(n: u8) -> PublicKey {
        PublicKey::from_slice(&[n; 32]).unwrap()
    }

    const TTL: Duration = Duration::from_secs(40);
    // Sintéticos, no formato do daemon (128 bits em hex).
    const RID_A: &str = "000000000000000000000000000000a1";
    const RID_B: &str = "000000000000000000000000000000b2";

    /// O `rid` é de quem recebeu o `RelayAsk`: outro aparelho, outra ponte
    /// do mesmo aparelho e um `rid` que o portão nunca repassou não passam,
    /// e a tentativa alheia não gasta o `rid` do dono.
    #[test]
    fn a_rid_only_answers_for_the_device_and_bridge_it_went_to() {
        let rids = RelayRids::new(8, 4, TTL);
        let t = Instant::now();
        let (a, b) = (device(1), device(2));
        assert!(rids.issue(RID_A, &a, 7, t));
        assert!(!rids.redeem(RID_A, &b, 9, t), "outro aparelho");
        assert!(!rids.redeem(RID_A, &b, 7, t), "outro aparelho, mesma ponte");
        assert!(
            !rids.redeem(RID_A, &a, 8, t),
            "outra ponte do mesmo aparelho"
        );
        assert!(!rids.redeem(RID_B, &a, 7, t), "rid que nunca saiu");
        assert!(rids.redeem(RID_A, &a, 7, t), "o dono ainda responde");
    }

    /// Uso único: a segunda resposta com o mesmo `rid` não passa, e um
    /// `rid` repetido pelo daemon não é repassado de novo.
    #[test]
    fn a_rid_is_single_use() {
        let rids = RelayRids::new(8, 4, TTL);
        let t = Instant::now();
        let a = device(1);
        assert!(rids.issue(RID_A, &a, 7, t));
        assert!(!rids.issue(RID_A, &device(2), 9, t), "rid repetido");
        assert!(rids.redeem(RID_A, &a, 7, t));
        assert!(!rids.redeem(RID_A, &a, 7, t), "já usado");
        assert_eq!(rids.open(), 0);
    }

    /// Teto por aparelho e no total: acima dele, recusa na hora (sem fila);
    /// a resposta, o prazo e o fim da ponte devolvem a vaga.
    #[test]
    fn open_rids_are_capped_per_device_and_in_total() {
        let rids = RelayRids::new(3, 2, TTL);
        let t = Instant::now();
        let (a, b, c) = (device(1), device(2), device(3));
        let rid = |n: u32| format!("{n:032x}");
        assert!(rids.issue(&rid(1), &a, 1, t));
        assert!(rids.issue(&rid(2), &a, 1, t));
        assert!(!rids.issue(&rid(3), &a, 1, t), "teto do aparelho");
        assert!(rids.issue(&rid(4), &b, 2, t), "outro aparelho tem as dele");
        assert!(!rids.issue(&rid(5), &c, 3, t), "teto do total");
        // A resposta devolve a vaga.
        assert!(rids.redeem(&rid(1), &a, 1, t));
        assert!(rids.issue(&rid(6), &c, 3, t));
        // O fim da ponte também.
        rids.forget_conn(1);
        assert!(rids.issue(&rid(7), &a, 4, t));
        assert!(!rids.redeem(&rid(2), &a, 1, t), "o rid da ponte que caiu");
        // E o prazo: vencido, não responde e não conta mais.
        let late = t + TTL;
        assert!(!rids.redeem(&rid(4), &b, 2, late), "vencido");
        assert!(rids.issue(&rid(8), &b, 2, late));
        assert!(rids.issue(&rid(9), &b, 2, late));
        assert_eq!(rids.open(), 2, "os vencidos saíram");
    }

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

    #[test]
    fn key_slots_cap_per_key_and_free_on_drop() {
        let s = Arc::new(KeySlots::default());
        let a = KeySlots::take(&s, "nA", 2).unwrap();
        let _b = KeySlots::take(&s, "nA", 2).unwrap();
        assert!(KeySlots::take(&s, "nA", 2).is_none());
        // Outro nó tem vaga própria.
        let c = KeySlots::take(&s, "nB", 2).unwrap();
        drop(a);
        assert!(KeySlots::take(&s, "nA", 2).is_some());
        drop(c);
        assert!(!s.lock().contains_key("nB"), "chave sem vaga sai do mapa");
        assert!(KeySlots::take(&s, "nC", 0).is_none());
        assert!(!s.lock().contains_key("nC"));
    }

    #[test]
    fn sessions_cap_total_and_per_device() {
        let (a, b) = (PublicKey([1; 32]), PublicKey([2; 32]));
        let s = Sessions::new(3, 2);
        let id = Uuid::from_u128;
        assert_eq!(s.reserve(id(1), &a), Ok(()));
        assert_eq!(s.reserve(id(1), &b), Err(Full::Taken));
        assert_eq!(s.reserve(id(2), &a), Ok(()));
        assert_eq!(s.reserve(id(3), &a), Err(Full::Cap), "teto do aparelho");
        assert_eq!(s.reserve(id(3), &b), Ok(()));
        assert_eq!(s.reserve(id(4), &b), Err(Full::Cap), "teto total");
        // A reserva que não vira sessão solta a vaga.
        s.cancel(id(3));
        assert_eq!(s.reserve(id(4), &b), Ok(()));
        // Aberta, o `cancel` não a tira; o daemon sem ela, sim.
        assert!(s.confirm(id(1)));
        s.cancel(id(1));
        assert_eq!(s.open(), vec![(id(1), a)]);
        s.retain_alive(&[]);
        assert!(s.open().is_empty());
        assert_eq!(s.reserve(id(5), &a), Ok(()), "a vaga voltou");
    }

    /// Com a tabela guardada: a de antes entra aberta e conta no teto, cada
    /// mudança grava, e a reserva que não grava não acontece.
    #[test]
    fn a_stored_table_loads_open_counts_and_refuses_when_unsaved() {
        let (a, b) = (PublicKey([1; 32]), PublicKey([2; 32]));
        let id = Uuid::from_u128;
        let saved: Arc<Mutex<Vec<(Uuid, PublicKey)>>> = Arc::default();
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (log, broken) = (saved.clone(), fail.clone());
        let s = Sessions::with_store(
            16,
            2,
            vec![(id(1), a)],
            Box::new(move |all| {
                if broken.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err("x".into());
                }
                let mut all = all.to_vec();
                all.sort_by_key(|(id, _)| *id);
                *log.lock().unwrap() = all;
                Ok(())
            }),
        );
        assert_eq!(s.open(), vec![(id(1), a)]);
        assert_eq!(s.reserve(id(2), &a), Ok(()));
        assert_eq!(*saved.lock().unwrap(), vec![(id(1), a), (id(2), a)]);
        assert_eq!(s.reserve(id(3), &a), Err(Full::Cap), "a de antes conta");
        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(s.reserve(id(4), &b), Err(Full::Store));
        assert!(s.confirm(id(2)));
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(s.reserve(id(4), &b), Ok(()), "a recusada não ficou");
        s.forget(id(2));
        assert_eq!(s.take(Some(&a)), vec![id(1)]);
        assert_eq!(*saved.lock().unwrap(), vec![(id(4), b)]);
    }

    #[test]
    fn take_returns_only_open_sessions_and_a_late_spawned_is_orphan() {
        let (a, b) = (PublicKey([1; 32]), PublicKey([2; 32]));
        let s = Sessions::new(16, 8);
        let id = Uuid::from_u128;
        for (n, k) in [(1, a), (2, a), (3, b)] {
            s.reserve(id(n), &k).unwrap();
            assert!(s.confirm(id(n)));
        }
        s.reserve(id(4), &a).unwrap(); // abrindo
        let mut killed = s.take(Some(&a));
        killed.sort();
        assert_eq!(killed, vec![id(1), id(2)], "a que abre não morre aqui");
        assert_eq!(s.open(), vec![(id(3), b)]);
        // O `Spawned` dela chega depois: não há reserva, quem chama mata.
        assert!(!s.confirm(id(4)));
        assert_eq!(s.take(None), vec![id(3)]);
        assert!(s.open().is_empty());
    }
}
