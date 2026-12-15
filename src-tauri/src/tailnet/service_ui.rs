//! O que a tela do tailnet (T7) pede ao serviço além do T6b: a flag em
//! runtime, "Sair do tailnet", "Recomeçar lista" e o nome de um aparelho
//! pareado para os lookups de Host. Num arquivo à parte para não misturar
//! com o ciclo do T6b; filho de `service`, vê o que é privado dele.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::{lock, parse_device_id, Event, Pairings, Service};
use crate::tailnet::pairing::device_label;

impl Service {
    /// A flag `[experimental] tailnet` mudou no `config.toml`. Desligar
    /// para o nó (as conexões do tailnet caem com o auxiliar), cancela o
    /// pareamento e larga o núcleo: daí em diante tudo recusa com
    /// `disabled`, como no boot com a flag desligada. Tudo sob `cycle`, com
    /// a flag gravada antes: um `start` que esperava o Keychain reconfere
    /// depois de pegar `cycle` e não sobe nada. Nunca abre o núcleo. Ligar só
    /// volta a aceitar ações; o nó sobe pelo interruptor.
    pub fn set_enabled(self: &Arc<Self>, on: bool) {
        let changed = {
            let _cycle = lock(&self.cycle);
            let was = self.enabled.swap(on, Ordering::SeqCst);
            if !on {
                self.halt();
                *lock(&self.core) = None;
            }
            was != on
        };
        if changed || !on {
            self.emit_state();
        }
    }

    /// Aplica a flag **atual** (lida agora por `current`, não a do momento
    /// em que a mudança foi vista) e, ligada, sobe o nó se o interruptor
    /// pede. Uma por vez: mudanças em sequência que chegam fora de ordem
    /// terminam no valor que vale no fim.
    pub fn apply_flag(
        self: &Arc<Self>,
        current: &dyn Fn() -> bool,
        switch_on: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        let _flag = lock(&self.flag);
        let on = current();
        self.set_enabled(on);
        if on && switch_on() {
            self.start()?;
        }
        Ok(())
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
        // Primeiro o portão: todos em "parear de novo" e nenhuma conexão
        // entra nos segundos em que o coordenador responde o logout.
        let local = core.gate.logout();
        let (remote, wiped) = {
            let _cycle = lock(&self.cycle);
            *lock(&self.dialer) = None;
            let node = lock(&self.node).take();
            // A tela já vê o nó fora (o `status` lê `self.node`) enquanto o
            // coordenador responde, que pode levar até o prazo do `Logout`.
            self.emit_state();
            let remote = match node {
                Some(n) => n.logout(),
                None => Err("not_running".to_string()),
            };
            // Ainda sob `cycle`: um `start` que esperava não sobe um nó na
            // pasta que está sendo apagada.
            (remote, super::super::statedir::wipe(&self.base))
        };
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
    /// recusada pelo conteúdo ([`crate::tailnet::pairing::content_error`]; I/O
    /// passageiro não conta). Põe o arquivo de lado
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
                Err(e) if crate::tailnet::pairing::content_error(&e) => {}
                Err(e) => return Err(e),
            }
            let pairings = Pairings::reset(true, &self.base)?;
            let core = Arc::new(self.open_core(Some(pairings))?);
            *lock(&self.core) = Some(core);
            *lock(&self.list_error) = None;
        }
        self.emit(Event::Devices);
        self.emit_state();
        Ok(())
    }

    /// O nome de um aparelho pareado (`tailnet:<chave>`), para quem procura
    /// o Host de uma sessão (aviso do SO, rótulo): o que o dono deu lá (T7b)
    /// ou, sem ele, o do nó. Não abre o núcleo: sem ele, `None`.
    pub fn device_name(&self, id: &str) -> Option<String> {
        let key = parse_device_id(id)?;
        let core = lock(&self.core).clone()?;
        core.pairings
            .list()
            .into_iter()
            .find(|d| d.device_pubkey == key)
            .and_then(|d| d.label.or(d.name))
    }

    /// O nome deste aparelho que vai ao outro lado no próximo pareamento
    /// (T7b). Só o que passa pelo [`device_label`]; o resto vira "sem nome".
    pub fn set_label(&self, label: Option<String>) {
        let clean = label.and_then(|l| device_label(&l).ok().flatten());
        *lock(&self.label) = clean;
    }

    pub(super) fn label(&self) -> Option<String> {
        lock(&self.label).clone()
    }
}
