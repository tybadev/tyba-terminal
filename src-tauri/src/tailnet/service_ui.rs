//! O que a tela do tailnet (T7) pede ao serviço além do T6b: a flag em
//! runtime, "Sair do tailnet", "Recomeçar lista" e o nome de um aparelho
//! pareado para os lookups de Host. Num arquivo à parte para não misturar
//! com o ciclo do T6b; filho de `service`, vê o que é privado dele.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::{lock, parse_device_id, Event, Pairings, Service};

impl Service {
    /// A flag `[experimental] tailnet` mudou no `config.toml`. Desligar
    /// para o nó (as conexões do tailnet caem com o auxiliar), cancela o
    /// pareamento e fecha o núcleo: daí em diante tudo recusa com
    /// `disabled`, como no boot com a flag desligada. Ligar só volta a
    /// aceitar ações; o nó sobe pelo interruptor da tela.
    pub fn set_enabled(self: &Arc<Self>, on: bool) {
        if on {
            if !self.enabled.swap(true, Ordering::SeqCst) {
                self.emit_state();
            }
            return;
        }
        if !self.enabled.load(Ordering::SeqCst) {
            return;
        }
        // Com o núcleo de pé, o `stop` cancela a tentativa de pareamento e
        // para o nó (sem núcleo não há nó: ele só sobe depois do núcleo).
        let _ = self.stop();
        self.enabled.store(false, Ordering::SeqCst);
        {
            // Um `start` que correu entre o `stop` e a flag: para também.
            let _cycle = lock(&self.cycle);
            *lock(&self.dialer) = None;
            let node = lock(&self.node).take();
            if let Some(n) = node {
                n.stop();
            }
            *lock(&self.core) = None;
        }
        self.emit_state();
    }

    /// "Sair do tailnet": a tentativa de pareamento acaba, o nó pede o
    /// `Logout` ao coordenador e para, toda ponte cai e toda sessão que o
    /// portão abriu morre ([`super::Gate::logout`]: todos os aparelhos ficam
    /// em "parear de novo"), e a identidade do nó é apagada
    /// ([`super::super::statedir::wipe`]). Sem o coordenador (fora do ar), o
    /// resto acontece do mesmo jeito: daqui o nó deixou de existir, e a tela
    /// lembra de removê-lo no console.
    pub fn logout(self: &Arc<Self>) -> Result<(), String> {
        let core = self.core()?;
        let current = lock(&self.pairing).as_ref().map(|a| a.id);
        if let Some(id) = current {
            let _ = self.pair_cancel(id);
        }
        let remote = {
            let _cycle = lock(&self.cycle);
            *lock(&self.dialer) = None;
            let node = lock(&self.node).take();
            match node {
                Some(n) => n.logout(),
                None => Err("not_running".to_string()),
            }
        };
        let local = core.gate.logout();
        let wiped = super::super::statedir::wipe(&self.base);
        self.emit_state();
        self.emit(Event::Devices);
        self.emit(Event::Here);
        if let Err(e) = remote {
            // Só o código (sem texto do coordenador).
            eprintln!("[tyba] tailnet: logout sem o coordenador ({e})");
        }
        local?;
        wiped
    }

    /// "Recomeçar lista" (T2c): só depois de a lista de aparelhos ser
    /// recusada (`pairings_*`). Põe o arquivo de lado
    /// ([`Pairings::reset`]) e abre o núcleo com a lista vazia: todos
    /// pareiam de novo. Com a lista boa (ou o núcleo já de pé), não mexe em
    /// nada.
    pub fn reset_pairings(self: &Arc<Self>) -> Result<(), String> {
        if !self.enabled.load(Ordering::SeqCst) {
            return Err("disabled".into());
        }
        {
            let _opening = lock(&self.opening);
            if lock(&self.core).is_some() {
                return Ok(());
            }
            match Pairings::open(true, &self.base) {
                // A lista abre: nada a recomeçar (o núcleo abre na próxima ação).
                Ok(_) => return Ok(()),
                Err(e) if e.starts_with("pairings_") => {}
                Err(e) => return Err(e),
            }
            let pairings = Pairings::reset(true, &self.base)?;
            let core = Arc::new(self.open_core(Some(pairings))?);
            *lock(&self.core) = Some(core);
        }
        self.emit(Event::Devices);
        self.emit_state();
        Ok(())
    }

    /// O nome de um aparelho pareado (`tailnet:<chave>`), para quem procura
    /// o Host de uma sessão (aviso do SO, rótulo). Não abre o núcleo: sem
    /// ele, `None`.
    pub fn device_name(&self, id: &str) -> Option<String> {
        let key = parse_device_id(id)?;
        let core = lock(&self.core).clone()?;
        core.pairings
            .list()
            .into_iter()
            .find(|d| d.device_pubkey == key)
            .and_then(|d| d.name)
    }
}
