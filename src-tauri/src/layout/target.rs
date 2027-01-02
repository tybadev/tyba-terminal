//! Para onde o layout grava (S2b da ADR "as sessões passam a viver no
//! daemon"): o SQLite de sempre ou, com a flag
//! `[experimental] sessions_in_daemon` e o daemon local de pé, o registro de
//! sessões do daemon (protocolo v9).
//!
//! - **A redação completa é do app.** O que chega ao `save` já passou pela
//!   redação do [`tyba_registry::Registry`] do app (`session::redact`: os
//!   literais do Orbit já carregados nesta execução, as impressões dos
//!   segredos de snippet e os padrões). O daemon só conhece os padrões. A
//!   migração do boot sai antes do `secret::fill`/`restore_on_boot`, então
//!   ela não tem os literais do Orbit: requisito da S4/S6.
//! - **Migração só no daemon local.** Com o registro nunca gravado, a
//!   primeira gravação do boot é a migração (`Replace` com `migrate`), com o
//!   layout que o boot leu do SQLite. O cliente recusa `migrate` em conexão
//!   remota antes de mandar qualquer byte.
//! - **`Change` quando é exata, senão a troca inteira (S2b-2b).** Cada
//!   gravação sai em cima da versão conhecida (`expect`): as mutações à
//!   espera vão como `Change` quando, aplicadas à base, dão exatamente a
//!   tela ([`exact`]); senão um `Replace`. O boot (a migração) é sempre a
//!   troca inteira.
//! - **`Stale` resolve; queda não relê (S2b-2b).** Conflito de versão
//!   (`WriteError::Conflict`) relê e refaz as mutações em cima da versão
//!   nova ([`replay`]); o que não dá para refazer vai inteiro e o dono é
//!   avisado. Conexão caída (`WriteError::Down`) só devolve o erro; a volta
//!   do daemon é do `LayoutManager::recover_daemon_registry`.
//! - **Fora do lock do layout (S2b-2b).** A gravação no daemon sai depois
//!   que a mutação soltou o lock (`LayoutManager::flush`), uma por vez.
//! - **Avisos de outro cliente (S2b-2a):** a tela ouve `RegistryUpdated`
//!   numa conexão própria e relê o que não é dela
//!   (`LayoutManager::watch_daemon_registry`).
//! - **Falhou, a mudança fica na tela.** A memória já mudou; a mutação
//!   fica à espera, marcada como não gravada, e o erro vai para o log e o
//!   aviso ao dono — quem chamou recebe `Ok` e emite o layout (gate da
//!   S2b-2b). A `Change` recusada sai da fila e a tela volta ao registro
//!   para ela; o registro recriado (vazio) nunca entra por cima da tela.

use std::sync::Arc;

use parking_lot::RwLock;
use tyba_registry::{Layout, Storage, StorageError};

use super::sqlite::SqliteStorage;

/// O destino trocável: sem nada, o SQLite.
#[derive(Default)]
pub(super) struct Target {
    over: RwLock<Option<Box<dyn Storage>>>,
    /// O mesmo destino do `over`, com o tipo: os avisos de mudança (S2b-2)
    /// leem e trocam a versão conhecida dele.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    daemon: RwLock<Option<Arc<DaemonRegistry>>>,
}

impl Target {
    // Só o registro do daemon (Linux e macOS) troca o destino.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn attach(&self, registry: Arc<DaemonRegistry>) {
        *self.over.write() = Some(Box::new(daemon::Shared(Arc::clone(&registry))));
        *self.daemon.write() = Some(registry);
    }

    /// Volta ao SQLite. `true` se havia outro destino.
    pub(super) fn detach(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.daemon.write().take();
        self.over.write().take().is_some()
    }

    pub(super) fn attached(&self) -> bool {
        self.over.read().is_some()
    }

    /// O registro do daemon ligado agora, se há.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn daemon(&self) -> Option<Arc<DaemonRegistry>> {
        self.daemon.read().clone()
    }
}

/// O `Storage` que o `Registry` do app recebe.
pub(super) struct Routed {
    pub(super) sqlite: SqliteStorage,
    pub(super) target: Arc<Target>,
}

impl Storage for Routed {
    fn load(&self) -> Result<Option<Layout>, StorageError> {
        match self.target.over.read().as_ref() {
            Some(over) => over.load(),
            None => self.sqlite.load(),
        }
    }

    fn save(&self, layout: &Layout) -> Result<(), StorageError> {
        match self.target.over.read().as_ref() {
            Some(over) => over.save(layout),
            None => self.sqlite.save(layout),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) use daemon::{DaemonRegistry, Reconnect, WriteError};

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) use plan::{exact, replay};

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) use watch::{is_news, next_wait, Fetched, FIRST_WAIT};

/// Os avisos de mudança do registro (S2b-2) do lado do app: o que a
/// releitura traz, que aviso vale um `Get` e a espera para reabrir.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod watch {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::time::Duration;

    use tyba_registry::Layout;
    use uuid::Uuid;

    use super::DaemonRegistry;
    use crate::daemon::client::RegistryBase;
    use crate::daemon::protocol::RegistryVersion;

    /// A primeira espera para reabrir a inscrição que caiu.
    pub(in crate::layout) const FIRST_WAIT: Duration = Duration::from_millis(250);
    /// O teto da espera.
    const MAX_WAIT: Duration = Duration::from_secs(30);
    /// Quanto a inscrição precisa ter durado para a espera voltar ao começo
    /// (gate da S2b-2a): uma que é aceita e cai logo em seguida, em laço,
    /// segue esperando cada vez mais.
    const HEALTHY: Duration = Duration::from_secs(30);

    /// A espera depois de `wait`. `lasted`: quanto a inscrição durou
    /// (`None`: nem abriu).
    pub(in crate::layout) fn next_wait(wait: Duration, lasted: Option<Duration>) -> Duration {
        match lasted {
            Some(lasted) if lasted >= HEALTHY => FIRST_WAIT,
            _ => (wait * 2).min(MAX_WAIT),
        }
    }

    /// O aviso `told` traz versão mais nova que a que a tela tem (`seen`)?
    /// Do mesmo arquivo (`instance`), só geração maior; de outro (o
    /// registro recomeçou) ou com a tela ainda na migração, sim.
    pub(in crate::layout) fn is_news(told: RegistryVersion, seen: RegistryBase) -> bool {
        match seen {
            RegistryBase::Version(seen) => {
                told.instance != seen.instance || told.generation > seen.generation
            }
            RegistryBase::Migrate => true,
        }
    }

    /// O que a releitura trouxe do daemon, antes de ir à tela.
    pub(in crate::layout) struct Fetched {
        pub(in crate::layout) daemon: Arc<DaemonRegistry>,
        /// A versão que a tela tinha quando o `Get` saiu.
        pub(in crate::layout) seen: RegistryBase,
        pub(in crate::layout) version: RegistryVersion,
        pub(in crate::layout) layout: Layout,
        /// Os PTYs que o daemon segura, de qualquer instância.
        pub(in crate::layout) held: HashSet<Uuid>,
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn version(instance: Uuid, generation: u64) -> RegistryVersion {
            RegistryVersion {
                instance,
                generation,
            }
        }

        /// Gate da S2b-2a: aviso mais velho que a versão aplicada (ou igual,
        /// a própria gravação) não vale `Get`; o de outro arquivo vale.
        #[test]
        fn only_a_newer_version_is_news() {
            let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
            let seen = RegistryBase::Version(version(a, 5));
            assert!(!is_news(version(a, 4), seen));
            assert!(!is_news(version(a, 5), seen));
            assert!(is_news(version(a, 6), seen));
            assert!(is_news(version(b, 1), seen));
            assert!(is_news(version(a, 1), RegistryBase::Migrate));
        }

        /// Gate da S2b-2a: a espera só volta ao começo depois de uma
        /// inscrição que durou; a aceita que cai logo continua crescendo.
        #[test]
        fn the_wait_resets_only_after_a_lasting_watch() {
            let short = Some(Duration::from_millis(5));
            let mut wait = FIRST_WAIT;
            for _ in 0..3 {
                wait = next_wait(wait, short);
            }
            assert_eq!(wait, FIRST_WAIT * 8);
            assert_eq!(next_wait(wait, None), FIRST_WAIT * 16);
            assert_eq!(next_wait(Duration::from_secs(20), None), MAX_WAIT);
            assert_eq!(next_wait(wait, Some(HEALTHY)), FIRST_WAIT);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod daemon {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use parking_lot::{Mutex, MutexGuard, RwLock};
    use tyba_registry::{Change, Layout, RegistryError, Storage, StorageError};

    use crate::daemon::client::{DaemonClient, Failure, RegistryBase};
    use crate::daemon::protocol::RegistryVersion;

    /// O [`DaemonRegistry`] dividido entre o `Registry` do app (que grava
    /// por ele no boot) e o [`super::Target`] (que o entrega às gravações e
    /// aos avisos).
    pub(super) struct Shared(pub(super) Arc<DaemonRegistry>);

    impl Storage for Shared {
        fn load(&self) -> Result<Option<Layout>, StorageError> {
            self.0.load()
        }

        fn save(&self, layout: &Layout) -> Result<(), StorageError> {
            self.0.save(layout)
        }
    }

    /// Como abrir de novo a conexão com o daemon local quando ele cai e
    /// volta (S2b-2b): no app, o `connect_or_start`.
    pub(in crate::layout) type Reconnect =
        Box<dyn Fn() -> Result<Arc<DaemonClient>, String> + Send + Sync>;

    /// Por que um pedido ao registro do daemon não deu certo (S2b-2b).
    #[derive(Debug)]
    pub(in crate::layout) enum WriteError {
        /// Outro cliente gravou no meio, ou o registro recomeçou: relê e
        /// refaz em cima da versão nova.
        Conflict(String),
        /// Sem daemon: a conexão caiu ou ele não respondeu. Reler agora não
        /// adianta — espera ele voltar.
        Down(String),
        /// O daemon recusou o conteúdo (teto, id repetido): reler não muda
        /// nada.
        Refused(String),
        /// O daemon recusou uma `Change` da fila (a da cabeça): ela sai da
        /// fila e a tela volta ao registro para ela (gate da S2b-2b).
        RefusedChange(String),
    }

    impl std::fmt::Display for WriteError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                WriteError::Conflict(why)
                | WriteError::Down(why)
                | WriteError::Refused(why)
                | WriteError::RefusedChange(why) => f.write_str(why),
            }
        }
    }

    /// O começo do texto da conexão que caiu (`DaemonClient::request`).
    const DROPPED: &str = "a conexão com o daemon caiu";

    fn classify(failure: Failure) -> WriteError {
        match failure {
            Failure::Uncertain(why) => WriteError::Down(why),
            Failure::Refused(why) if RegistryError::is_conflict(&why) => WriteError::Conflict(why),
            Failure::Refused(why) if why.starts_with(DROPPED) => WriteError::Down(why),
            Failure::Refused(why) => WriteError::Refused(why),
        }
    }

    /// A falha que o teste encomenda para a próxima gravação.
    #[cfg(test)]
    #[derive(Clone, Copy)]
    pub(in crate::layout) enum Fail {
        /// O daemon aplica, mas a resposta não chega no prazo.
        LoseReply,
        /// O daemon não responde (nada sai).
        Down,
        /// O daemon recusa o conteúdo.
        Refuse,
    }

    /// O que este app sabe do registro do daemon.
    #[derive(Clone)]
    pub(in crate::layout) struct Synced {
        /// Em cima de quê a próxima gravação entra: a versão da última
        /// resposta ou releitura, ou a migração.
        pub(in crate::layout) base: RegistryBase,
        /// O layout do registro nessa versão (redigido), se o app sabe: é a
        /// base para ver se uma `Change` leva exatamente à tela.
        pub(in crate::layout) layout: Option<Layout>,
        /// O registro tem o que a tela não tem (uma mudança de fora que
        /// chegou com mudança local não gravada): a próxima gravação refaz
        /// as mudanças locais em cima dele, em vez de trocá-lo pela tela.
        pub(in crate::layout) behind: bool,
    }

    /// O registro do daemon local como destino do layout.
    pub(in crate::layout) struct DaemonRegistry {
        client: RwLock<Arc<DaemonClient>>,
        reconnect: RwLock<Option<Reconnect>>,
        synced: Mutex<Synced>,
        /// Uma gravação por vez, FORA do lock do layout (S2b-2b): a tela
        /// segue lendo e mudando na memória enquanto o daemon responde.
        writer: Mutex<()>,
        /// Um pedido achou o daemon fora; a volta relê antes de gravar.
        down: AtomicBool,
        /// Quantos `Get` a releitura fez (os testes contam).
        #[cfg(test)]
        pub(in crate::layout) rereads: std::sync::atomic::AtomicU64,
        /// O daemon lento do teste: espera antes de cada gravação.
        #[cfg(test)]
        pub(in crate::layout) slow: Mutex<std::time::Duration>,
        /// Quantas `Change` e trocas inteiras saíram (os testes contam).
        #[cfg(test)]
        pub(in crate::layout) sent: Mutex<(u64, u64)>,
        /// A falha encomendada para a próxima gravação (os testes).
        #[cfg(test)]
        pub(in crate::layout) fail_next: Mutex<Option<Fail>>,
    }

    impl DaemonRegistry {
        /// Só o daemon local: o remoto nunca recebe o layout desta máquina.
        pub(in crate::layout) fn new(
            client: Arc<DaemonClient>,
            base: RegistryBase,
            layout: Option<Layout>,
        ) -> Result<Self, String> {
            if client.is_remote() {
                return Err("o registro de sessões só vale no daemon local".into());
            }
            Ok(Self {
                client: RwLock::new(client),
                reconnect: RwLock::new(None),
                synced: Mutex::new(Synced {
                    base,
                    layout,
                    behind: false,
                }),
                writer: Mutex::new(()),
                down: AtomicBool::new(false),
                #[cfg(test)]
                rereads: Default::default(),
                #[cfg(test)]
                slow: Mutex::new(std::time::Duration::ZERO),
                #[cfg(test)]
                sent: Mutex::new((0, 0)),
                #[cfg(test)]
                fail_next: Mutex::new(None),
            })
        }

        pub(in crate::layout) fn client(&self) -> Arc<DaemonClient> {
            Arc::clone(&self.client.read())
        }

        pub(in crate::layout) fn set_reconnect(&self, reconnect: Reconnect) {
            *self.reconnect.write() = Some(reconnect);
        }

        /// Uma conexão nova com o daemon que serve agora (o que voltou), no
        /// lugar da velha.
        pub(in crate::layout) fn reconnect(&self) -> Result<(), String> {
            let client = match self.reconnect.read().as_ref() {
                Some(reconnect) => reconnect()?,
                None => return Err("sem como reconectar ao daemon".into()),
            };
            if client.is_remote() {
                return Err("o registro de sessões só vale no daemon local".into());
            }
            *self.client.write() = client;
            Ok(())
        }

        /// A gravação em curso (uma por vez).
        pub(in crate::layout) fn writer(&self) -> MutexGuard<'_, ()> {
            self.writer.lock()
        }

        pub(in crate::layout) fn is_down(&self) -> bool {
            self.down.load(Ordering::SeqCst)
        }

        /// Marca a queda; `true` se ela é nova (o aviso sai uma vez só).
        pub(in crate::layout) fn mark_down(&self) -> bool {
            !self.down.swap(true, Ordering::SeqCst)
        }

        pub(in crate::layout) fn mark_up(&self) {
            self.down.store(false, Ordering::SeqCst);
        }

        /// A versão do registro que a tela tem: a da última gravação deste
        /// app ou a da última releitura.
        pub(in crate::layout) fn base(&self) -> RegistryBase {
            self.synced.lock().base
        }

        pub(in crate::layout) fn synced(&self) -> Synced {
            self.synced.lock().clone()
        }

        pub(in crate::layout) fn set_synced(
            &self,
            base: RegistryBase,
            layout: Option<Layout>,
            behind: bool,
        ) {
            *self.synced.lock() = Synced {
                base,
                layout,
                behind,
            };
        }

        #[cfg(test)]
        fn wait_if_slow(&self) {
            let slow = *self.slow.lock();
            if !slow.is_zero() {
                std::thread::sleep(slow);
            }
        }

        #[cfg(not(test))]
        fn wait_if_slow(&self) {}

        /// A gravação com a falha encomendada pelo teste, se há.
        #[cfg(test)]
        fn sending<T>(&self, send: impl FnOnce() -> Result<T, Failure>) -> Result<T, WriteError> {
            match self.fail_next.lock().take() {
                None => send().map_err(classify),
                Some(Fail::LoseReply) => {
                    let _ = send();
                    Err(classify(Failure::Uncertain("sem resposta no prazo".into())))
                }
                Some(Fail::Down) => Err(classify(Failure::Uncertain("sem daemon".into()))),
                Some(Fail::Refuse) => Err(classify(Failure::Refused("recusado".into()))),
            }
        }

        #[cfg(not(test))]
        fn sending<T>(&self, send: impl FnOnce() -> Result<T, Failure>) -> Result<T, WriteError> {
            send().map_err(classify)
        }

        /// O `Get` da releitura (S2b-2).
        pub(in crate::layout) fn reread(&self) -> Result<(RegistryVersion, Layout), WriteError> {
            #[cfg(test)]
            self.rereads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.client().registry_get_or_fail().map_err(classify)
        }

        /// A troca inteira em cima de `base`.
        pub(in crate::layout) fn replace(
            &self,
            layout: &Layout,
            base: RegistryBase,
        ) -> Result<RegistryVersion, WriteError> {
            self.wait_if_slow();
            #[cfg(test)]
            {
                self.sent.lock().1 += 1;
            }
            self.sending(|| self.client().registry_replace(layout, base))
        }

        /// Uma mutação em cima de `expect` (S2b-2b).
        pub(in crate::layout) fn change(
            &self,
            change: &Change,
            expect: RegistryVersion,
        ) -> Result<RegistryVersion, WriteError> {
            self.wait_if_slow();
            #[cfg(test)]
            {
                self.sent.lock().0 += 1;
            }
            self.sending(|| self.client().registry_change(change, expect))
        }
    }

    fn other(why: impl std::fmt::Display) -> StorageError {
        StorageError::Other(format!("registro do daemon: {why}"))
    }

    /// O caminho do boot (a migração ou a primeira troca inteira). As
    /// gravações das mutações passam pelo `LayoutManager::flush`.
    impl Storage for DaemonRegistry {
        fn load(&self) -> Result<Option<Layout>, StorageError> {
            let (version, layout) = self.reread().map_err(other)?;
            self.set_synced(RegistryBase::Version(version), Some(layout.clone()), false);
            Ok((version.generation > 0).then_some(layout))
        }

        fn save(&self, layout: &Layout) -> Result<(), StorageError> {
            let base = self.base();
            let why = match self.replace(layout, base) {
                Ok(version) => {
                    self.set_synced(RegistryBase::Version(version), Some(layout.clone()), false);
                    return Ok(());
                }
                // Queda ou recusa do conteúdo: reler não adianta (S2b-2b).
                Err(
                    e @ (WriteError::Down(_)
                    | WriteError::Refused(_)
                    | WriteError::RefusedChange(_)),
                ) => return Err(other(e)),
                Err(WriteError::Conflict(why)) => why,
            };
            // Outro cliente gravou no meio (`Stale`, `AlreadyWritten`) ou o
            // registro recomeçou (`Recreated`): relê a versão e reaplica uma
            // vez.
            let (version, _) = self.reread().map_err(other)?;
            let retry = match base {
                RegistryBase::Migrate if version.generation == 0 => RegistryBase::Migrate,
                _ => RegistryBase::Version(version),
            };
            let version = self.replace(layout, retry).map_err(other)?;
            eprintln!("[tyba] registro do daemon mudou por fora ({why}); layout reaplicado");
            self.set_synced(RegistryBase::Version(version), Some(layout.clone()), false);
            Ok(())
        }
    }
}

/// As mudanças por `Change` (S2b-2b): quando a lista de mutações locais
/// leva a base do registro exatamente à tela, e quando ela pode ser refeita
/// em cima de uma versão mais nova.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod plan {
    use tyba_registry::{Change, Layout};

    use crate::layout::Pending;

    /// Acima disto a troca inteira sai mais barata que uma `Change` por vez
    /// (cada uma é uma volta e uma gravação no daemon).
    pub(in crate::layout) const MAX_CHANGES: usize = 8;

    /// O mesmo layout como vai ao fio (o histórico de abas não vai).
    pub(in crate::layout) fn same(a: &Layout, b: &Layout) -> bool {
        match (serde_json::to_value(a), serde_json::to_value(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }

    /// A mudança depende do histórico de abas, que não vai ao registro e é
    /// diferente em cada processo: voltar aba, ou fechar a aba ativa de uma
    /// sessão (a próxima ativa sai do histórico). Essas vão inteiras.
    fn reads_history(before: &Layout, after: &Layout, change: &Change) -> bool {
        if matches!(change, Change::BackTab) {
            return true;
        }
        before.sessions.iter().any(|s| {
            s.active_tab.is_some_and(|active| {
                after
                    .session(s.id)
                    .is_some_and(|now| !now.tabs.iter().any(|t| t.id == active))
            })
        })
    }

    /// `pending` aplicadas em cima de `base`, na ordem. `None` se alguma
    /// não é `Change`, não se aplica ali ou depende do histórico.
    pub(in crate::layout) fn replay(base: &Layout, pending: &[Pending]) -> Option<Layout> {
        let mut layout = base.clone();
        for change in pending {
            let change = change.as_ref()?;
            let before = layout.clone();
            layout.apply(change.clone()).ok()?;
            if reads_history(&before, &layout, change) {
                return None;
            }
        }
        Some(layout)
    }

    /// As `Change` a mandar, se aplicá-las à base dá exatamente `screen`;
    /// senão `None` (vai a troca inteira).
    pub(in crate::layout) fn exact(
        base: Option<&Layout>,
        pending: &[Pending],
        screen: &Layout,
    ) -> Option<Vec<Change>> {
        if pending.len() > MAX_CHANGES {
            return None;
        }
        let replayed = replay(base?, pending)?;
        same(&replayed, screen).then(|| pending.iter().flatten().cloned().collect())
    }

    #[cfg(test)]
    mod tests {
        use tyba_registry::{SplitKind, Tag};
        use uuid::Uuid;

        use super::*;

        /// Uma sessão com duas abas, a segunda com split.
        fn base() -> Layout {
            let mut l = Layout::default();
            let s = l
                .create_session("dev", None, Uuid::new_v4(), Tag::default())
                .unwrap();
            l.create_tab(Uuid::new_v4(), Some(s)).unwrap();
            let pane = l.focused_pane().unwrap();
            l.split_pane(pane, SplitKind::V, Uuid::new_v4()).unwrap();
            l
        }

        /// S2b-2b: renomear e focar levam a base exatamente à tela — vão
        /// como `Change`; o daemon aplicando as mesmas chega ao mesmo
        /// layout.
        #[test]
        fn a_change_that_reaches_the_screen_goes_as_a_change() {
            let base = base();
            let s = base.sessions[0].id;
            let first = base.sessions[0].tabs[0].id;
            let pending = vec![
                Some(Change::RenameSession {
                    session: s,
                    label: "api".into(),
                }),
                Some(Change::ActivateTab { tab: first }),
            ];
            let mut screen = base.clone();
            screen.rename_session(s, "api").unwrap();
            screen.activate_tab(first).unwrap();
            let sent = exact(Some(&base), &pending, &screen).expect("vai como Change");
            let mut daemon = base.clone();
            for change in sent {
                daemon.apply(change).unwrap();
            }
            assert!(same(&daemon, &screen));
        }

        /// S2b-2b: o que a `Change` não leva exatamente à tela vai inteiro —
        /// os ids que o daemon geraria no `create`/`split`, o ajuste próprio
        /// do app depois da mutação (aqui, o zoom), a mutação sem `Change`,
        /// a que depende do histórico e a base desconhecida.
        #[test]
        fn anything_else_falls_back_to_the_whole_layout() {
            let base = base();
            let s = base.sessions[0].id;
            let tabs: Vec<_> = base.sessions[0].tabs.iter().map(|t| t.id).collect();

            let pty = Uuid::new_v4();
            let mut screen = base.clone();
            screen.create_tab(pty, Some(s)).unwrap();
            let create = vec![Some(Change::CreateTab {
                pty,
                session: Some(s),
            })];
            assert!(exact(Some(&base), &create, &screen).is_none());

            let mut screen = base.clone();
            screen.activate_tab(tabs[0]).unwrap();
            screen.sessions[0].tabs[1].zoomed = screen.sessions[0].tabs[1].active_pane;
            let activate = vec![Some(Change::ActivateTab { tab: tabs[0] })];
            assert!(exact(Some(&base), &activate, &screen).is_none());

            assert!(exact(Some(&base), &[None], &base).is_none());

            // Fechar a aba ativa: a próxima sai do histórico.
            let mut screen = base.clone();
            screen.close_tab(tabs[1]).unwrap();
            let close = vec![Some(Change::CloseTab { tab: tabs[1] })];
            assert!(exact(Some(&base), &close, &screen).is_none());
            // A que não é a ativa vai como `Change`.
            let mut screen = base.clone();
            screen.close_tab(tabs[0]).unwrap();
            let close = vec![Some(Change::CloseTab { tab: tabs[0] })];
            assert!(exact(Some(&base), &close, &screen).is_some());

            assert!(exact(None, &activate, &base).is_none());
        }

        /// S2b-2b: a mudança local é refeita em cima da versão nova (outro
        /// cliente renomeou); a que não cabe mais nela (a aba fechada lá)
        /// não.
        #[test]
        fn local_changes_replay_on_a_newer_version() {
            let base = base();
            let s = base.sessions[0].id;
            let first = base.sessions[0].tabs[0].id;
            let mut newer = base.clone();
            newer.rename_session(s, "de fora").unwrap();
            let pending = vec![Some(Change::ActivateTab { tab: first })];
            let merged = replay(&newer, &pending).unwrap();
            assert_eq!(merged.sessions[0].label, "de fora");
            assert_eq!(merged.sessions[0].active_tab, Some(first));

            newer.close_tab(first).unwrap();
            assert!(replay(&newer, &pending).is_none());
        }
    }
}

/// Contra o servidor real do daemon num socket temporário próprio e com a
/// pasta do registro num temporário próprio — nunca o socket nem os dados do
/// dono. Fixtures sintéticas.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use tyba_ptyd::host::Host;
    use tyba_ptyd::registry_host::RegistrySetup;
    use tyba_ptyd::server::Server;
    use uuid::Uuid;

    use super::super::{LayoutManager, SplitKind};
    use crate::daemon::client::{Connector, DaemonClient, Failure, RegistryBase};
    use crate::session::store::Store;

    struct Daemon {
        server: Arc<Server>,
        socket: PathBuf,
        _dir: tempfile::TempDir,
        /// Quantas vezes subiu (o nome do socket da vez).
        lives: u32,
    }

    impl Daemon {
        /// `with_registry`: sem ele, o daemon recusa os pedidos de registro
        /// (o `tyba-ptyd` remoto, ou um que não abriu a pasta). A redação do
        /// lado do daemon é nenhuma: o que chega lá é o que o app mandou.
        fn start(with_registry: bool) -> Self {
            // Pasta curta: o caminho do socket tem teto de ~104 bytes.
            let dir = tempfile::Builder::new()
                .prefix("ts2b")
                .tempdir_in("/tmp")
                .unwrap();
            let (server, socket) = Self::serve(dir.path(), 0, with_registry);
            Daemon {
                server,
                socket,
                _dir: dir,
                lives: 0,
            }
        }

        fn serve(dir: &std::path::Path, life: u32, with_registry: bool) -> (Arc<Server>, PathBuf) {
            let socket = dir.join(format!("d{life}.sock"));
            let listener = UnixListener::bind(&socket).unwrap();
            let setup = with_registry.then(|| RegistrySetup {
                dir: dir.join("data").join("registry"),
                redact: Arc::new(|s: &str| s.to_string()),
            });
            let server = Server::with_registry(Arc::new(Host::new()), setup);
            let serving = Arc::clone(&server);
            std::thread::spawn(move || serving.serve(&listener));
            (server, socket)
        }

        /// O daemon some: para de aceitar, o socket sai, e a conexão de
        /// controle do app (`app`) cai — como quando o processo morre.
        fn die(&self, app: &LayoutManager) {
            self.server.stop(&self.socket);
            let _ = std::fs::remove_file(&self.socket);
            app.target.daemon().unwrap().client().break_control();
        }

        /// Um daemon novo no mesmo perfil (a mesma pasta do registro), num
        /// socket novo: a conexão velha não volta a ele sozinha.
        fn come_back(&mut self) {
            self.lives += 1;
            let (server, socket) = Self::serve(self._dir.path(), self.lives, true);
            self.server = server;
            self.socket = socket;
        }

        /// Como o app reconecta: ao socket da vez.
        fn reconnect(&self) -> super::Reconnect {
            let dir = self._dir.path().to_path_buf();
            Box::new(move || {
                let newest = (0..100)
                    .rev()
                    .map(|n| dir.join(format!("d{n}.sock")))
                    .find(|p| p.exists())
                    .ok_or("sem daemon")?;
                DaemonClient::connect(&newest)
            })
        }

        fn client(&self) -> Arc<DaemonClient> {
            DaemonClient::connect(&self.socket).unwrap()
        }

        /// O mesmo socket, visto como o de um host (o `-O forward` do SSH).
        fn remote_client(&self) -> Arc<DaemonClient> {
            DaemonClient::connect_via(
                Connector::Forwarded(self.socket.clone()),
                Duration::from_secs(10),
            )
            .map_err(String::from)
            .unwrap()
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            self.server.stop(&self.socket);
        }
    }

    fn manager(store: &Arc<Store>) -> LayoutManager {
        LayoutManager::new(Arc::clone(store))
    }

    /// Um layout no SQLite (o de antes da flag): sessão "dev" com split e o
    /// pane da direita maximizado. Devolve os PTYs (o `valid` do boot).
    fn sqlite_with_layout(store: &Arc<Store>) -> HashSet<Uuid> {
        let mgr = manager(store);
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        mgr.create_workspace("dev", None, a).unwrap();
        let pane = mgr.pane_of_session(a).unwrap();
        let right = mgr.split_pane(pane, SplitKind::V, b).unwrap();
        assert!(mgr.toggle_zoom(right).unwrap());
        HashSet::from([a, b])
    }

    fn boot(mgr: &LayoutManager, client: Arc<DaemonClient>, valid: &HashSet<Uuid>) {
        let from = mgr.attach_daemon_registry(client, true).unwrap();
        mgr.load_remapped_from(valid, &HashMap::new(), from);
    }

    fn zoomed(mgr: &LayoutManager) -> Option<Uuid> {
        mgr.state().workspaces[0].tabs[0].zoomed
    }

    /// Registro vazio + SQLite com layout: a primeira gravação do boot migra
    /// (com o zoom). Depois o SQLite fica como estava, e o boot seguinte lê o
    /// registro — sem migrar de novo.
    #[test]
    fn an_empty_registry_takes_the_sqlite_layout_once() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        let legacy = store.load_layout().unwrap();

        let mgr = manager(&store);
        assert_eq!(
            mgr.attach_daemon_registry(daemon.client(), true).unwrap(),
            None
        );
        mgr.load_remapped(&valid, &HashMap::new());
        assert!(mgr.in_daemon_registry());
        let zoom = zoomed(&mgr).expect("zoom do SQLite");

        let (version, layout) = daemon.client().registry_get().unwrap();
        assert_eq!(version.generation, 1);
        assert_eq!(layout.sessions.len(), 1);
        assert_eq!(layout.sessions[0].label, "dev");
        assert_eq!(layout.sessions[0].tabs[0].zoomed, Some(zoom));

        // Mutação vai ao registro; o SQLite de layout fica congelado.
        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "api").unwrap();
        assert_eq!(
            daemon.client().registry_get().unwrap().1.sessions[0].label,
            "api"
        );
        let names = |rows: &super::super::LayoutRows| -> Vec<String> {
            rows.workspaces.iter().map(|w| w.name.clone()).collect()
        };
        assert_eq!(names(&store.load_layout().unwrap()), names(&legacy));

        // Já migrado: o próximo boot lê o registro, e `migrate` é recusado.
        let next = manager(&store);
        boot(&next, daemon.client(), &valid);
        assert_eq!(next.state().workspaces[0].name, "api");
        assert_eq!(zoomed(&next), Some(zoom));
        assert!(matches!(
            daemon
                .client()
                .registry_replace(&layout, RegistryBase::Migrate),
            Err(Failure::Refused(_))
        ));
        assert_eq!(
            daemon.client().registry_get().unwrap().1.sessions[0].label,
            "api"
        );
    }

    /// Pela conexão de um host, nem o registro liga nem a migração sai.
    #[test]
    fn a_remote_connection_never_migrates() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        let mgr = manager(&store);
        assert!(mgr
            .attach_daemon_registry(daemon.remote_client(), true)
            .is_err());
        mgr.load_remapped(&valid, &HashMap::new());
        assert!(!mgr.in_daemon_registry());

        let layout = super::Storage::load(&super::super::sqlite::SqliteStorage::new(Arc::clone(
            &store,
        )))
        .unwrap()
        .unwrap();
        assert!(matches!(
            daemon
                .remote_client()
                .registry_replace(&layout, RegistryBase::Migrate),
            Err(Failure::Refused(_))
        ));
        assert!(
            super::DaemonRegistry::new(daemon.remote_client(), RegistryBase::Migrate, None)
                .is_err()
        );
        assert_eq!(daemon.client().registry_get().unwrap().0.generation, 0);
    }

    /// Outro cliente gravou no meio (`Stale`): a gravação relê a versão e
    /// reaplica o layout da tela.
    #[test]
    fn a_stale_save_reloads_and_reapplies() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        let mgr = manager(&store);
        boot(&mgr, daemon.client(), &valid);

        let other = daemon.client();
        let (version, mut layout) = other.registry_get().unwrap();
        layout.sessions[0].label = "de outro cliente".into();
        other
            .registry_replace(&layout, RegistryBase::Version(version))
            .unwrap();

        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "da tela").unwrap();
        let (after, layout) = daemon.client().registry_get().unwrap();
        assert_eq!(layout.sessions[0].label, "da tela");
        assert_eq!(after.generation, version.generation + 2);
    }

    /// Daemon que não serve o registro: o layout segue no SQLite, cheio.
    #[test]
    fn a_daemon_without_the_registry_leaves_the_layout_in_sqlite() {
        let daemon = Daemon::start(false);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        let mgr = manager(&store);
        assert!(mgr.attach_daemon_registry(daemon.client(), true).is_err());
        mgr.load_remapped(&valid, &HashMap::new());
        assert!(!mgr.in_daemon_registry());
        assert_eq!(mgr.state().workspaces.len(), 1);
        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "api").unwrap();
        assert_eq!(store.load_layout().unwrap().workspaces[0].name, "api");
    }

    /// A migração recusada no boot (aqui, um nome acima do teto do registro)
    /// volta o layout ao SQLite nesta execução: nada some da tela.
    #[test]
    fn a_refused_migration_falls_back_to_sqlite() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        {
            // O nome acima do teto, gravado por um build de antes do teto
            // no `rename_workspace`.
            let mut rows = store.load_layout().unwrap();
            rows.workspaces[0].name = "n".repeat(600);
            store.save_layout(&rows).unwrap();
        }
        let mgr = manager(&store);
        boot(&mgr, daemon.client(), &valid);
        assert!(!mgr.in_daemon_registry());
        assert_eq!(mgr.state().workspaces.len(), 1);
        assert_eq!(daemon.client().registry_get().unwrap().0.generation, 0);
        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "api").unwrap();
        assert_eq!(store.load_layout().unwrap().workspaces[0].name, "api");
    }

    /// Gate da S2b-2b: o nome acima do teto do registro é recusado no core,
    /// antes de aplicar — nada muda na tela nem no registro, e o erro diz o
    /// porquê.
    #[test]
    fn a_name_over_the_limit_is_refused_before_applying() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        let mgr = manager(&store);
        boot(&mgr, daemon.client(), &valid);
        let ws = mgr.state().workspaces[0].id;
        let err = mgr.rename_workspace(ws, &"n".repeat(513)).unwrap_err();
        assert!(err.to_string().contains("512"), "{err}");
        assert_eq!(mgr.state().workspaces[0].name, "dev");
        mgr.rename_workspace(ws, &"n".repeat(512)).unwrap();
        assert_eq!(
            daemon.client().registry_get().unwrap().1.sessions[0].label,
            "n".repeat(512)
        );
    }

    /// Gate da S2b-1: boot sem confiança (banco em memória, sessões não
    /// lidas) com o registro nunca gravado: não migra o layout vazio, e a
    /// execução fica no SQLite.
    #[test]
    fn an_untrusted_boot_never_migrates() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mgr = manager(&store);
        assert!(mgr.attach_daemon_registry(daemon.client(), false).is_err());
        mgr.load_remapped(&HashSet::new(), &HashMap::new());
        assert!(!mgr.in_daemon_registry());
        mgr.create_workspace("dev", None, Uuid::new_v4()).unwrap();
        assert_eq!(daemon.client().registry_get().unwrap().0.generation, 0);
        assert!(!mgr.migrated_to_daemon());
    }

    /// Gate da S2b-1: com o registro já gravado, o boot sem confiança — o
    /// banco em memória (nada lido), ou o do disco com as sessões não lidas
    /// (`valid` vazio) — não grava a poda no registro nem o sobrescreve
    /// depois.
    #[test]
    fn an_untrusted_boot_never_prunes_the_registry() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        boot(&manager(&store), daemon.client(), &valid);
        let before = daemon.client().registry_get().unwrap();
        assert_eq!(before.1.sessions.len(), 1);

        let dir = tempfile::tempdir().unwrap();
        let on_disk = Arc::new(Store::open(&dir.path().join("tyba.db")).unwrap());
        sqlite_with_layout(&on_disk);
        for store in [Arc::new(Store::open_in_memory().unwrap()), on_disk] {
            let mgr = manager(&store);
            assert!(mgr.attach_daemon_registry(daemon.client(), false).is_err());
            mgr.load_remapped(&HashSet::new(), &HashMap::new());
            assert!(!mgr.in_daemon_registry());
            mgr.create_workspace("outra", None, Uuid::new_v4()).unwrap();
            assert_eq!(daemon.client().registry_get().unwrap(), before);
        }
    }

    /// Gate da S2b-1, a sequência do revisor: workspace com tela de Arquivos
    /// criado com o registro → boot degradado (cópia antiga do SQLite) que
    /// muda algo → boot com o registro: a tela continua lá.
    #[test]
    fn a_degraded_boot_keeps_the_file_screens_of_the_registry() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut valid = sqlite_with_layout(&store);
        let c = Uuid::new_v4();
        valid.insert(c);
        let view = super::super::editor_view(c, "src/main.rs");
        let a = *valid.iter().find(|id| **id != c).unwrap();
        let view_a = super::super::editor_view(a, "README.md");
        {
            let mgr = manager(&store);
            boot(&mgr, daemon.client(), &valid);
            mgr.open_file_screen(a, &view_a, false).unwrap();
            mgr.create_workspace("so no registro", None, c).unwrap();
            mgr.open_file_screen(c, &view, false).unwrap();
        }

        let degraded = manager(&store);
        degraded.load_remapped(&valid, &HashMap::new());
        assert!(degraded.migrated_to_daemon());
        assert!(!degraded.in_daemon_registry());
        assert_eq!(degraded.state().workspaces.len(), 1);
        let ws = degraded.state().workspaces[0].id;
        degraded.rename_workspace(ws, "mexido").unwrap();
        // Fechar ali o workspace que o registro também tem não apaga a tela
        // dele.
        degraded.close_workspace(ws).unwrap();

        let next = manager(&store);
        boot(&next, daemon.client(), &valid);
        let state = next.state();
        let only = state
            .workspaces
            .iter()
            .find(|w| w.name == "so no registro")
            .expect("o workspace do registro");
        assert_eq!(only.screens.files.active.as_deref(), Some(view.as_str()));
        let dev = state.workspaces.iter().find(|w| w.name == "dev").unwrap();
        assert_eq!(dev.screens.files.active.as_deref(), Some(view_a.as_str()));
    }

    /// Gate da S2b-1: o `Replace` do boot no daemon deu certo e só a
    /// gravação das telas no SQLite falhou — o registro continua ligado.
    #[test]
    fn a_sqlite_error_on_the_screens_keeps_the_registry() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        store.fail_setting_writes_for_test(super::super::KEY_FILE_SCREENS);
        let mgr = manager(&store);
        boot(&mgr, daemon.client(), &valid);
        assert!(mgr.in_daemon_registry());
        assert_eq!(daemon.client().registry_get().unwrap().0.generation, 1);
    }

    /// A redação completa é a do app: o literal do Orbit (que o daemon não
    /// conhece) nunca chega a ele — os literais já carregados nesta
    /// execução. No boot real o `secret::fill`/`restore_on_boot` vem depois
    /// da migração, então o teste carrega o literal depois do boot.
    #[test]
    fn an_orbit_literal_never_reaches_the_daemon() {
        let slot = "teste:s2b_orbit_literal";
        let literal = "fixture-orbit-literal-Kp27Vx";
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        let mgr = manager(&store);
        boot(&mgr, daemon.client(), &valid);
        crate::session::redact::set_literal(slot, literal);
        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, &format!("deploy {literal}"))
            .unwrap();
        let label = daemon.client().registry_get().unwrap().1.sessions[0]
            .label
            .clone();
        crate::session::redact::forget_literal(slot);
        assert!(!label.contains(literal), "{label}");
        assert!(label.starts_with("deploy "), "{label}");
    }

    /// A tela de `mgr` ouvindo os avisos; cada mudança aplicada manda um
    /// `()` no canal.
    fn watching(mgr: &Arc<LayoutManager>, valid: &HashSet<Uuid>) -> std::sync::mpsc::Receiver<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        let valid = valid.clone();
        let tx = parking_lot::Mutex::new(tx);
        mgr.watch_daemon_registry(
            move || valid.clone(),
            move || {
                let _ = tx.lock().send(());
            },
        );
        rx
    }

    /// Outro cliente troca o rótulo da sessão no registro.
    fn rename_from_outside(
        daemon: &Daemon,
        label: &str,
    ) -> crate::daemon::protocol::RegistryVersion {
        let other = daemon.client();
        let (version, mut layout) = other.registry_get().unwrap();
        layout.sessions[0].label = label.into();
        other
            .registry_replace(&layout, RegistryBase::Version(version))
            .unwrap()
    }

    /// S2b-2: dois clientes no mesmo daemon — um muda, a tela do outro
    /// recebe o aviso, relê e aplica; a gravação seguinte dela entra em cima
    /// da versão relida, sem `Stale`.
    #[test]
    fn a_change_by_another_client_reaches_the_screen() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        let mgr = Arc::new(manager(&store));
        boot(&mgr, daemon.client(), &valid);
        let changed = watching(&mgr, &valid);

        let version = rename_from_outside(&daemon, "de outro cliente");
        changed
            .recv_timeout(Duration::from_secs(10))
            .expect("o aviso chegou à tela");
        assert_eq!(mgr.state().workspaces[0].name, "de outro cliente");
        // O zoom do registro veio junto.
        assert!(zoomed(&mgr).is_some());

        let ws = mgr.state().workspaces[0].id;
        mgr.activate_workspace(ws).unwrap();
        let after = daemon.client().registry_get().unwrap().0;
        assert_eq!(after.generation, version.generation + 1);
    }

    /// S3: outro cliente fecha, pelo registro, a sessão que uma janela que
    /// não é a da vez mostrava: a releitura a passa à vizinha, e a janela da
    /// vez fica onde estava.
    #[test]
    fn a_session_closed_by_another_client_moves_the_window_to_the_neighbor() {
        let daemon = Daemon::start(true);
        let (_store, mut valid, mgr) = booted(&daemon);
        // Decisão 5 (janela separada desligada).
        mgr.windows.lock().separate = false;
        let first = mgr.state().workspaces[0].id;
        let (b, c) = (Uuid::new_v4(), Uuid::new_v4());
        let second = mgr.create_workspace("b", None, b).unwrap();
        let third = mgr.create_workspace("c", None, c).unwrap();
        valid.extend([b, c]);
        mgr.activate_workspace_in("um", second).unwrap();
        mgr.activate_workspace_in("dois", first).unwrap();

        let version = change_from_outside(&daemon, |layout| {
            layout.sessions.retain(|s| s.id != second);
        });
        assert!(mgr
            .refresh_from_daemon_registry(Some(version), &valid)
            .unwrap());
        assert_eq!(mgr.state_for_window("um").active_workspace, Some(third));
        assert_eq!(mgr.state_for_window("dois").active_workspace, Some(first));
    }

    /// Gate da S3a: outro cliente fecha a sessão que a janela da vez
    /// mostrava: ela vai à vizinha (a seguinte), a mesma regra das outras
    /// janelas — nem a primeira, nem a ativa do outro cliente.
    #[test]
    fn a_session_closed_by_another_client_moves_the_current_window_to_the_neighbor() {
        let daemon = Daemon::start(true);
        let (_store, mut valid, mgr) = booted(&daemon);
        let first = mgr.state().workspaces[0].id;
        let (b, c) = (Uuid::new_v4(), Uuid::new_v4());
        let second = mgr.create_workspace("b", None, b).unwrap();
        let third = mgr.create_workspace("c", None, c).unwrap();
        valid.extend([b, c]);
        mgr.activate_workspace_in("um", second).unwrap();

        let version = change_from_outside(&daemon, |layout| {
            layout.sessions.retain(|s| s.id != second);
            layout.active_session = Some(first);
        });
        assert!(mgr
            .refresh_from_daemon_registry(Some(version), &valid)
            .unwrap());
        assert_eq!(mgr.state().active_workspace, Some(third));
        assert_eq!(mgr.state_for_window("um").active_workspace, Some(third));
    }

    /// Os `Get` que a releitura de `mgr` fez.
    fn rereads(mgr: &LayoutManager) -> u64 {
        mgr.target
            .daemon()
            .unwrap()
            .rereads
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Outro cliente muda o layout do registro em cima da versão de agora.
    fn change_from_outside(
        daemon: &Daemon,
        f: impl FnOnce(&mut tyba_registry::Layout),
    ) -> crate::daemon::protocol::RegistryVersion {
        let other = daemon.client();
        let (version, mut layout) = other.registry_get().unwrap();
        f(&mut layout);
        other
            .registry_replace(&layout, RegistryBase::Version(version))
            .unwrap()
    }

    fn booted(daemon: &Daemon) -> (Arc<Store>, HashSet<Uuid>, Arc<LayoutManager>) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        let mgr = Arc::new(manager(&store));
        boot(&mgr, daemon.client(), &valid);
        (store, valid, mgr)
    }

    /// S2b-2: a gravação do próprio app volta como aviso com a versão que
    /// ele já tem — nem relê (nenhum `Get`) nem reaplica.
    #[test]
    fn the_app_does_not_reapply_its_own_change() {
        let daemon = Daemon::start(true);
        let (_store, valid, mgr) = booted(&daemon);
        let watch = daemon.client().registry_watch().unwrap();

        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "da tela").unwrap();
        let own = watch.next().unwrap();
        assert_eq!(own, daemon.client().registry_get().unwrap().0);
        assert!(!mgr.refresh_from_daemon_registry(Some(own), &valid).unwrap());
        assert_eq!(rereads(&mgr), 0);
        assert_eq!(mgr.state().workspaces[0].name, "da tela");
    }

    /// Gate da S2b-2a: N avisos de fora viram um `Get` só — o primeiro já
    /// traz a versão mais nova, e os mais velhos que ela não releem.
    #[test]
    fn many_notices_make_one_get() {
        let daemon = Daemon::start(true);
        let (_store, valid, mgr) = booted(&daemon);
        let watch = daemon.client().registry_watch().unwrap();

        let versions: Vec<_> = (0..5)
            .map(|n| rename_from_outside(&daemon, &format!("fora {n}")))
            .collect();
        loop {
            let told = watch.next().unwrap();
            mgr.refresh_from_daemon_registry(Some(told), &valid)
                .unwrap();
            if Some(&told) == versions.last() {
                break;
            }
        }
        assert_eq!(rereads(&mgr), 1);
        assert_eq!(mgr.state().workspaces[0].name, "fora 4");
        // Um aviso atrasado, mais velho que o aplicado: nem `Get`.
        assert!(!mgr
            .refresh_from_daemon_registry(Some(versions[0]), &valid)
            .unwrap());
        assert_eq!(rereads(&mgr), 1);
    }

    /// Gate da S2b-2a: a releitura nunca muda o foco desta janela — nem para
    /// onde outro cliente foi, nem para o vizinho do pane focado que outro
    /// cliente fechou (aí nenhum pane fica com o teclado).
    #[test]
    fn a_refresh_never_moves_the_focus() {
        let daemon = Daemon::start(true);
        let (_store, valid, mgr) = booted(&daemon);
        let focused = mgr.read(|l| l.focused_pane()).unwrap();
        let ws = mgr.state().active_workspace;
        let other_pane = mgr.read(|l| {
            let root = l.sessions[0].tabs[0].root.clone().unwrap();
            let mut panes = Vec::new();
            root.collect_ids(&mut panes, &mut Vec::new());
            panes
                .into_iter()
                .find(|p| *p != focused && root.is_leaf(*p))
                .unwrap()
        });

        change_from_outside(&daemon, |l| {
            l.sessions[0].tabs[0].active_pane = Some(other_pane);
            l.sessions[0].tabs[0].zoomed = None;
            l.create_session("outra", None, Uuid::new_v4(), Default::default())
                .unwrap();
        });
        assert!(mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        assert_eq!(mgr.state().active_workspace, ws);
        assert_eq!(mgr.read(|l| l.focused_pane()), Some(focused));

        change_from_outside(&daemon, |l| {
            l.close_pane(focused).unwrap();
        });
        assert!(mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        assert_eq!(mgr.state().active_workspace, ws);
        let tab = mgr.state().workspaces[0].tabs[0].clone();
        assert!(tab.root.is_some());
        assert_eq!(tab.active_pane, None);
    }

    /// Gate da S2b-2a, o cenário do revisor: o detalhe do subagente aberto
    /// na lateral e o histórico de abas desta janela ficam depois da
    /// releitura, e a gravação seguinte não leva a lateral removida.
    #[test]
    fn a_refresh_keeps_the_agents_panel_and_the_tab_history() {
        let daemon = Daemon::start(true);
        let (_store, mut valid, mgr) = booted(&daemon);
        let ws = mgr.state().workspaces[0].id;
        let first = mgr.state().workspaces[0].tabs[0].id;
        let c = Uuid::new_v4();
        valid.insert(c);
        mgr.create_tab(c, Some(ws)).unwrap();
        let view = super::super::agents_view(c);
        assert!(mgr.open_side_view_beside(c, &view).unwrap());
        let history = || mgr.read(|l| l.sessions[0].history.clone());
        assert_eq!(history(), vec![first]);

        rename_from_outside(&daemon, "de fora");
        assert!(mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        assert_eq!(mgr.state().workspaces[0].name, "de fora");
        assert_eq!(
            mgr.state().workspaces[0].side_view.as_deref(),
            Some(view.as_str())
        );
        assert_eq!(history(), vec![first]);

        mgr.rename_workspace(ws, "da tela").unwrap();
        let saved = daemon.client().registry_get().unwrap().1;
        assert_eq!(saved.sessions[0].side_view.as_deref(), Some(view.as_str()));
    }

    /// Gate da S2b-2a: duas instâncias no mesmo daemon — a aba que a outra
    /// abriu (PTY vivo no daemon, que esta não tem) fica no layout e volta
    /// intacta na gravação desta; antes, a releitura a podava e a gravação
    /// seguinte a apagava do registro.
    #[test]
    fn a_refresh_never_prunes_a_pane_held_by_the_daemon() {
        use crate::daemon::protocol::Sweep;
        use portable_pty::{CommandBuilder, PtySize};

        let daemon = Daemon::start(true);
        let (_store, valid, mgr) = booted(&daemon);
        let ws = mgr.state().workspaces[0].id;
        let other = daemon.client();
        let theirs = Uuid::new_v4();
        let mut cmd = CommandBuilder::new("/bin/sleep");
        cmd.arg("30");
        cmd.env_clear();
        let _pair = other
            .spawn(theirs, &cmd, PtySize::default(), Sweep::Never, None)
            .map_err(|_| "spawn")
            .unwrap();
        change_from_outside(&daemon, |l| {
            l.create_tab(theirs, Some(ws)).unwrap();
        });

        assert!(mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        assert!(mgr.read(|l| l.locate_pty(theirs).is_some()));
        mgr.rename_workspace(ws, "da tela").unwrap();
        let saved = daemon.client().registry_get().unwrap().1;
        assert_eq!(saved.sessions[0].label, "da tela");
        assert!(saved.locate_pty(theirs).is_some());
        let _ = other.kill(theirs);
    }

    /// S2b-2: o layout de fora é entrada não confiável — pane de PTY que
    /// ninguém tem (nem este app nem o daemon) é podado como no boot, e a
    /// sessão ativa da tela fica onde estava. Gate da S2b-2a: o workspace
    /// que a poda deixaria sem aba fica como veio (não é gravado vazio).
    #[test]
    fn a_refresh_goes_through_the_boot_rules() {
        let daemon = Daemon::start(true);
        let (_store, valid, mgr) = booted(&daemon);
        let ours = mgr.state().active_workspace;
        let focused = mgr.read(|l| l.focused_pane()).unwrap();
        let (dead, alone) = (Uuid::new_v4(), Uuid::new_v4());
        let mut id = None;
        change_from_outside(&daemon, |l| {
            l.split_pane(focused, SplitKind::H, dead).unwrap();
            id = Some(
                l.create_session("de fora", None, alone, Default::default())
                    .unwrap(),
            );
        });

        assert!(mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        let state = mgr.state();
        assert_eq!(state.active_workspace, ours);
        assert!(!mgr.read(|l| l.locate_pty(dead).is_some()));
        let outside = state.workspaces.iter().find(|w| Some(w.id) == id).unwrap();
        assert_eq!(outside.tabs.len(), 1);
        assert!(mgr.read(|l| l.locate_pty(alone).is_some()));
    }

    /// Gate da S2b-2a: com mudança na tela que não chegou ao registro — o
    /// arrasto em curso, a gravação que falhou — a releitura não a apaga.
    /// S2b-2b: a gravação seguinte refaz a mudança da tela em cima da versão
    /// de fora (rebase) — as duas ficam, no registro e na tela.
    #[test]
    fn a_refresh_never_overwrites_an_unsaved_change() {
        let daemon = Daemon::start(true);
        let (_store, valid, mgr) = booted(&daemon);
        let split = mgr.read(|l| l.sessions[0].tabs[0].root.as_ref().unwrap().id());
        mgr.set_split_ratio(split, 0.3, false).unwrap();
        rename_from_outside(&daemon, "de fora");
        assert!(!mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        assert_eq!(mgr.state().workspaces[0].name, "dev");
        mgr.set_split_ratio(split, 0.3, true).unwrap();
        let saved = daemon.client().registry_get().unwrap().1;
        assert_eq!(saved.sessions[0].label, "de fora");
        let ratio = |l: &tyba_registry::Layout| match l.sessions[0].tabs[0].root.as_ref() {
            Some(tyba_registry::PaneNode::Split { ratio, .. }) => *ratio,
            _ => panic!("split"),
        };
        assert_eq!(ratio(&saved), 0.3);
        assert_eq!(mgr.state().workspaces[0].name, "de fora");
        assert_eq!(mgr.read(ratio), 0.3);

        let ws = mgr.state().workspaces[0].id;
        fail_next(&mgr, super::daemon::Fail::Down);
        mgr.rename_workspace(ws, "nao gravado").unwrap();
        rename_from_outside(&daemon, "de fora de novo");
        assert!(!mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        assert_eq!(mgr.state().workspaces[0].name, "nao gravado");
    }

    /// Gate da S2b-2a: a tela gravou entre o `Get` da releitura e a
    /// aplicação — o que o `Get` trouxe não entra por cima.
    #[test]
    fn a_refresh_does_not_apply_over_a_save_in_between() {
        let daemon = Daemon::start(true);
        let (_store, valid, mgr) = booted(&daemon);
        rename_from_outside(&daemon, "de fora");
        let fetched = mgr.fetch_registry(None).unwrap().unwrap();
        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "da tela").unwrap();
        assert!(!mgr.apply_registry(fetched, &valid).unwrap());
        assert_eq!(mgr.state().workspaces[0].name, "da tela");
    }

    /// Gate da S2b-2a: o workspace que chegou pela releitura (de outra
    /// instância) não tem a tela de Arquivos gravada por esta — a entrada
    /// dele continua a que a dona gravou.
    #[test]
    fn a_refresh_never_blanks_the_file_screens_of_another_instance() {
        let daemon = Daemon::start(true);
        let (store, valid, mgr) = booted(&daemon);
        let theirs = Uuid::new_v4();
        let mut id = None;
        change_from_outside(&daemon, |l| {
            id = Some(
                l.create_session("de fora", None, theirs, Default::default())
                    .unwrap(),
            );
        });
        let key = super::super::KEY_FILE_SCREENS;
        let mut files = super::super::screens::FilesScreen::default();
        files.open(&super::super::editor_view(theirs, "src/lib.rs"), false);
        let mut saved: HashMap<String, serde_json::Value> =
            serde_json::from_str(&store.get_setting(key).unwrap().unwrap()).unwrap();
        let entry = serde_json::to_value(&files).unwrap();
        saved.insert(id.unwrap().to_string(), entry.clone());
        store
            .set_setting(key, &serde_json::to_string(&saved).unwrap())
            .unwrap();

        assert!(mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        let ws = mgr.state().active_workspace.unwrap();
        mgr.rename_workspace(ws, "da tela").unwrap();
        let saved: HashMap<String, serde_json::Value> =
            serde_json::from_str(&store.get_setting(key).unwrap().unwrap()).unwrap();
        assert_eq!(saved.get(&id.unwrap().to_string()), Some(&entry));
    }

    /// Gate da S2b-2a: o painel de diff com o foco em outra sessão fecha no
    /// boot e na releitura, como em toda mutação.
    #[test]
    fn a_stale_diff_panel_closes_on_boot_and_on_refresh() {
        let daemon = Daemon::start(true);
        let (store, valid, mgr) = booted(&daemon);
        let focused = mgr.read(|l| {
            l.sessions[0].tabs[0]
                .root
                .as_ref()
                .unwrap()
                .leaf_pty(l.focused_pane().unwrap())
                .unwrap()
        });
        let away = *valid.iter().find(|s| **s != focused).unwrap();
        let stale = Some(super::super::diff_view(away));
        change_from_outside(&daemon, |l| l.sessions[0].side_view = stale.clone());

        let next = manager(&store);
        boot(&next, daemon.client(), &valid);
        assert_eq!(next.state().workspaces[0].side_view, None);

        change_from_outside(&daemon, |l| l.sessions[0].side_view = stale.clone());
        assert!(mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        assert_eq!(mgr.state().workspaces[0].side_view, None);
    }

    /// Espera até `done` ou falha em 10 s.
    fn eventually(what: &str, done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Gate da S2b-2a: a conexão do aviso que cai é reaberta, e o que mudou
    /// enquanto ela estava fora chega à tela na releitura da volta.
    #[test]
    fn a_dropped_watch_reconnects_and_rereads() {
        let daemon = Daemon::start(true);
        let (_store, valid, mgr) = booted(&daemon);
        let (opened, streams) = std::sync::mpsc::channel();
        let opened = parking_lot::Mutex::new(opened);
        let known = valid.clone();
        mgr.watch_registry_with(
            move |d| {
                let watch = d.client().registry_watch()?;
                let _ = opened.lock().send(watch.stream());
                Ok(watch)
            },
            move || known.clone(),
            || {},
        );
        let first = streams.recv_timeout(Duration::from_secs(10)).unwrap();
        rename_from_outside(&daemon, "com aviso");
        eventually("o aviso chegou", || {
            mgr.state().workspaces[0].name == "com aviso"
        });

        first.shutdown(std::net::Shutdown::Both).unwrap();
        rename_from_outside(&daemon, "sem aviso");
        streams
            .recv_timeout(Duration::from_secs(10))
            .expect("a inscrição reabriu");
        eventually("a releitura da volta", || {
            mgr.state().workspaces[0].name == "sem aviso"
        });
    }

    /// S2b-2: pela conexão de um host não há aviso — recusado no cliente,
    /// antes de sair byte.
    #[test]
    fn a_remote_connection_gets_no_registry_events() {
        let daemon = Daemon::start(true);
        let err = daemon.remote_client().registry_watch().err().unwrap();
        assert!(err.contains("daemon local"), "{err}");
        assert!(daemon.client().registry_watch().is_ok());
    }

    /// S2b-2: a inscrição recusada (aqui, por um daemon sem registro) não
    /// derruba nada: o laço segue tentando, a tela fica como estava e as
    /// mudanças dela continuam indo ao registro.
    #[test]
    fn a_daemon_without_the_registry_refuses_the_watch() {
        let daemon = Daemon::start(true);
        let bare = Daemon::start(false);
        let (_store, valid, mgr) = booted(&daemon);
        let before = mgr.state();
        let (tried, tries) = std::sync::mpsc::channel();
        let tried = parking_lot::Mutex::new(tried);
        let refusing = bare.client();
        let known = valid.clone();
        mgr.watch_registry_with(
            move |_| {
                let result = refusing.registry_watch();
                let _ = tried.lock().send(result.is_err());
                result
            },
            move || known.clone(),
            || {},
        );
        for _ in 0..2 {
            assert!(tries.recv_timeout(Duration::from_secs(10)).unwrap());
        }
        let after = mgr.state();
        assert_eq!(after.workspaces.len(), before.workspaces.len());
        assert_eq!(after.workspaces[0].name, before.workspaces[0].name);
        assert_eq!(after.active_workspace, before.active_workspace);
        assert!(mgr.in_daemon_registry());
        let ws = after.workspaces[0].id;
        mgr.rename_workspace(ws, "segue").unwrap();
        assert_eq!(
            daemon.client().registry_get().unwrap().1.sessions[0].label,
            "segue"
        );
    }

    /// A próxima gravação de `mgr` falha como pedido.
    fn fail_next(mgr: &LayoutManager, fail: super::daemon::Fail) {
        *mgr.target.daemon().unwrap().fail_next.lock() = Some(fail);
    }

    /// As `Change` e trocas inteiras que `mgr` mandou.
    fn sent(mgr: &LayoutManager) -> (u64, u64) {
        *mgr.target.daemon().unwrap().sent.lock()
    }

    /// Os avisos ao dono, num canal.
    fn notices(mgr: &LayoutManager) -> std::sync::mpsc::Receiver<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = parking_lot::Mutex::new(tx);
        mgr.on_registry_notice(move |m| {
            let _ = tx.lock().send(m.to_string());
        });
        rx
    }

    /// S2b-2b: a mutação que a `Change` leva exatamente à tela vai como
    /// `Change`; a que o daemon faria diferente (o split, em que ele gera
    /// os ids) vai inteira. Nos dois casos o registro fica igual à tela.
    #[test]
    fn a_mutation_goes_as_a_change_only_when_exact() {
        let daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        let before = sent(&mgr);
        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "api").unwrap();
        let focused = mgr.read(|l| l.focused_pane()).unwrap();
        mgr.focus_pane(focused).unwrap();
        assert_eq!(sent(&mgr), (before.0 + 2, before.1));

        mgr.split_pane(focused, SplitKind::H, Uuid::new_v4())
            .unwrap();
        assert_eq!(sent(&mgr), (before.0 + 2, before.1 + 1));
        let saved = daemon.client().registry_get().unwrap().1;
        let screen = mgr.registry.snapshot_redacted().1;
        assert!(super::plan::same(&saved, &screen));
    }

    /// S2b-2b: conexão caída não é conflito — a gravação erra sem `Get` nem
    /// troca inteira, a mudança fica na tela e o dono é avisado uma vez.
    #[test]
    fn a_dropped_daemon_is_not_reread() {
        let daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        let told = notices(&mgr);
        daemon.die(&mgr);
        let before = sent(&mgr);
        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "fora").unwrap();
        mgr.rename_workspace(ws, "fora 2").unwrap();
        assert_eq!(rereads(&mgr), 0);
        assert_eq!(sent(&mgr), (before.0 + 2, before.1));
        assert_eq!(mgr.state().workspaces[0].name, "fora 2");
        assert_eq!(told.try_recv().unwrap(), super::super::NOTICE_DAEMON_DOWN);
        assert!(told.try_recv().is_err());
    }

    /// S2b-2b: com o daemon lento, a gravação sai fora do lock do layout —
    /// a tela lê (e muda a memória) enquanto ele responde.
    #[test]
    fn a_slow_daemon_never_holds_the_layout_lock() {
        let daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        *mgr.target.daemon().unwrap().slow.lock() = Duration::from_millis(1500);
        let ws = mgr.state().workspaces[0].id;
        let writer = {
            let mgr = Arc::clone(&mgr);
            std::thread::spawn(move || mgr.rename_workspace(ws, "devagar"))
        };
        eventually("a memória mudou", || {
            mgr.state().workspaces[0].name == "devagar"
        });
        let started = std::time::Instant::now();
        for _ in 0..5 {
            let _ = mgr.state();
        }
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(!writer.is_finished());
        writer.join().unwrap().unwrap();
        assert_eq!(
            daemon.client().registry_get().unwrap().1.sessions[0].label,
            "devagar"
        );
    }

    /// S3b: com a gravação em segundo plano, o comando de layout volta sem
    /// esperar o daemon lento — e a mudança chega a ele depois.
    #[test]
    fn a_slow_daemon_never_holds_the_command() {
        let daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        mgr.write_in_background(|| {});
        *mgr.target.daemon().unwrap().slow.lock() = Duration::from_millis(1500);
        let ws = mgr.state().workspaces[0].id;
        let started = std::time::Instant::now();
        mgr.rename_workspace(ws, "sem esperar").unwrap();
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(mgr.state().workspaces[0].name, "sem esperar");
        mgr.wait_written();
        assert_eq!(
            daemon.client().registry_get().unwrap().1.sessions[0].label,
            "sem esperar"
        );
    }

    /// S3b: mutações que chegam com uma gravação em curso (daemon lento)
    /// — a ordem vale (a última chega ao registro) e nenhuma se perde.
    #[test]
    fn background_writes_keep_the_order() {
        let daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        mgr.write_in_background(|| {});
        *mgr.target.daemon().unwrap().slow.lock() = Duration::from_millis(300);
        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "n0").unwrap();
        eventually("a gravação de n0 está em curso", || {
            mgr.extras.read().in_flight > 0
        });
        for i in 1..20 {
            mgr.rename_workspace(ws, &format!("n{i}")).unwrap();
        }
        mgr.create_tab(Uuid::new_v4(), Some(ws)).unwrap();
        mgr.wait_written();
        assert!(mgr.extras.read().pending.is_empty());
        let (_, got) = daemon.client().registry_get().unwrap();
        assert_eq!(got.sessions[0].label, "n19");
        assert_eq!(got.sessions[0].tabs.len(), 2);
    }

    /// S3b: o ⌘Q com o daemon fora não espera o prazo do cliente.
    #[test]
    fn flush_now_with_the_daemon_down_returns_at_once() {
        let daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        daemon.die(&mgr);
        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "fora").unwrap();
        let started = std::time::Instant::now();
        mgr.flush_now();
        assert!(started.elapsed() < Duration::from_millis(200));
    }

    /// S3b: na volta do daemon, quem pediu (o `PtyPool`) recebe a conexão
    /// nova — os PTYs seguintes nascem no daemon que serve agora.
    #[test]
    fn a_daemon_that_comes_back_hands_over_the_new_client() {
        let mut daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        mgr.reconnect_daemon_registry_with(daemon.reconnect());
        let got: Arc<parking_lot::Mutex<Vec<Arc<DaemonClient>>>> = Arc::default();
        let into = Arc::clone(&got);
        mgr.on_daemon_reconnected(move |client| into.lock().push(Arc::clone(client)));
        let old = mgr.target.daemon().unwrap().client();
        daemon.die(&mgr);
        assert!(mgr.recover_daemon_registry().is_err());
        assert!(got.lock().is_empty());

        daemon.come_back();
        mgr.recover_daemon_registry().unwrap();
        let got = got.lock();
        assert_eq!(got.len(), 1);
        assert!(!Arc::ptr_eq(&got[0], &old));
        assert!(Arc::ptr_eq(&got[0], &mgr.target.daemon().unwrap().client()));
    }

    /// S2b-2b: o daemon cai e volta (um processo novo, noutro socket) sem o
    /// registro mudar — a tela vence: o que ela mudou enquanto ele estava
    /// fora chega ao registro na volta.
    #[test]
    fn a_daemon_that_comes_back_takes_the_screen() {
        let mut daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        mgr.reconnect_daemon_registry_with(daemon.reconnect());
        daemon.die(&mgr);
        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "offline").unwrap();
        assert!(mgr.recover_daemon_registry().is_err());

        daemon.come_back();
        assert!(!mgr.recover_daemon_registry().unwrap());
        assert_eq!(
            daemon.client().registry_get().unwrap().1.sessions[0].label,
            "offline"
        );
        mgr.rename_workspace(ws, "de volta").unwrap();
        assert_eq!(
            daemon.client().registry_get().unwrap().1.sessions[0].label,
            "de volta"
        );
    }

    /// S2b-2b: o daemon cai e, na volta, o registro mudou (outro cliente
    /// gravou) de um jeito em que a fila não cabe (fechou a aba que a tela
    /// ativou) — o registro vence, a mudança da tela feita nesse meio sai e
    /// o dono é avisado.
    #[test]
    fn a_daemon_that_comes_back_changed_wins() {
        let mut daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        let told = notices(&mgr);
        mgr.reconnect_daemon_registry_with(daemon.reconnect());
        let ws = mgr.state().workspaces[0].id;
        let first = mgr.state().workspaces[0].tabs[0].id;
        mgr.create_tab(Uuid::new_v4(), Some(ws)).unwrap();
        let second = mgr.state().workspaces[0].tabs[1].id;
        mgr.activate_tab(first).unwrap();
        daemon.die(&mgr);
        mgr.activate_tab(second).unwrap();
        assert_eq!(told.try_recv().unwrap(), super::super::NOTICE_DAEMON_DOWN);

        daemon.come_back();
        change_from_outside(&daemon, |l| {
            l.close_tab(second).unwrap();
            l.sessions[0].label = "de fora".into();
        });
        assert!(mgr.recover_daemon_registry().unwrap());
        assert_eq!(mgr.state().workspaces[0].name, "de fora");
        assert_eq!(mgr.state().workspaces[0].tabs.len(), 1);
        assert_eq!(told.try_recv().unwrap(), super::super::NOTICE_REGISTRY_WON);
        mgr.rename_workspace(ws, "depois").unwrap();
        assert_eq!(
            daemon.client().registry_get().unwrap().1.sessions[0].label,
            "depois"
        );
    }

    /// S2b-2b: os avisos também passam ao daemon novo — antes, a
    /// conferência de pid os deixava parados no velho para sempre.
    #[test]
    fn the_watch_follows_the_daemon_that_came_back() {
        let mut daemon = Daemon::start(true);
        let (_store, valid, mgr) = booted(&daemon);
        mgr.reconnect_daemon_registry_with(daemon.reconnect());
        let (opened, streams) = std::sync::mpsc::channel();
        let opened = parking_lot::Mutex::new(opened);
        let known = valid.clone();
        mgr.watch_registry_with(
            move |d| {
                let watch = d.client().registry_watch()?;
                let _ = opened.lock().send(watch.stream());
                Ok(watch)
            },
            move || known.clone(),
            || {},
        );
        let first = streams.recv_timeout(Duration::from_secs(10)).unwrap();
        daemon.die(&mgr);
        first.shutdown(std::net::Shutdown::Both).unwrap();
        daemon.come_back();
        streams
            .recv_timeout(Duration::from_secs(20))
            .expect("a inscrição reabriu no daemon novo");
        rename_from_outside(&daemon, "no daemon novo");
        eventually("o aviso do daemon novo chegou", || {
            mgr.state().workspaces[0].name == "no daemon novo"
        });
    }

    /// S2b-2b: outro cliente mudou no meio — a `Change` desta tela volta
    /// `Stale` e é refeita em cima da versão nova (as duas ficam, e a tela
    /// passa a ter a de fora); a mutação que não dá para refazer (o split)
    /// grava a tela inteira, e o dono é avisado.
    #[test]
    fn a_stale_change_is_rebased_or_the_screen_wins_and_tells() {
        let daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        let told = notices(&mgr);
        let tab = mgr.state().workspaces[0].tabs[0].id;
        let other = Uuid::new_v4();
        mgr.create_tab(other, None).unwrap();
        rename_from_outside(&daemon, "de fora");
        mgr.activate_tab(tab).unwrap();
        let saved = daemon.client().registry_get().unwrap().1;
        assert_eq!(saved.sessions[0].label, "de fora");
        assert_eq!(saved.sessions[0].active_tab, Some(tab));
        assert_eq!(mgr.state().workspaces[0].name, "de fora");
        assert!(told.try_recv().is_err());

        rename_from_outside(&daemon, "de fora de novo");
        let focused = mgr.read(|l| l.focused_pane()).unwrap();
        mgr.split_pane(focused, SplitKind::H, Uuid::new_v4())
            .unwrap();
        let saved = daemon.client().registry_get().unwrap().1;
        assert_eq!(saved.sessions[0].label, "de fora");
        assert_eq!(told.try_recv().unwrap(), super::super::NOTICE_SCREEN_WON);
    }

    /// O rótulo da sessão no registro do daemon.
    fn saved_label(daemon: &Daemon) -> String {
        daemon.client().registry_get().unwrap().1.sessions[0]
            .label
            .clone()
    }

    /// A proporção do split da primeira aba.
    fn ratio(l: &tyba_registry::Layout) -> f64 {
        match l.sessions[0].tabs[0].root.as_ref() {
            Some(tyba_registry::PaneNode::Split { ratio, .. }) => *ratio,
            _ => panic!("split"),
        }
    }

    /// Gate da S2b-2b: o daemon volta com o registro recriado (vazio — aqui,
    /// a pasta do registro movida, o procedimento de recuperação) — a tela
    /// nunca é trocada por ele: fica intacta e é gravada como migração, e o
    /// dono é avisado. Vale na releitura da inscrição e na volta.
    #[test]
    fn a_recreated_registry_never_blanks_the_screen() {
        let mut daemon = Daemon::start(true);
        let (_store, valid, mgr) = booted(&daemon);
        let told = notices(&mgr);
        mgr.reconnect_daemon_registry_with(daemon.reconnect());
        let json = |m: &LayoutManager| serde_json::to_value(m.state()).unwrap();
        let before = json(&mgr);
        let registry = daemon._dir.path().join("data").join("registry");

        // A releitura da inscrição (o `refresh(None)` ao reabrir).
        daemon.die(&mgr);
        std::fs::rename(&registry, daemon._dir.path().join("movido-1")).unwrap();
        daemon.come_back();
        mgr.target.daemon().unwrap().reconnect().unwrap();
        assert!(!mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        assert_eq!(json(&mgr), before);
        let (version, saved) = daemon.client().registry_get().unwrap();
        assert_eq!(version.generation, 1);
        assert_eq!(saved.sessions.len(), 1);
        assert_eq!(saved.sessions[0].label, "dev");
        assert_eq!(
            told.try_recv().unwrap(),
            super::super::NOTICE_REGISTRY_EMPTY
        );

        // A volta do daemon.
        daemon.die(&mgr);
        std::fs::rename(&registry, daemon._dir.path().join("movido-2")).unwrap();
        daemon.come_back();
        assert!(!mgr.recover_daemon_registry().unwrap());
        assert_eq!(json(&mgr), before);
        assert_eq!(saved_label(&daemon), "dev");
        assert_eq!(
            told.try_recv().unwrap(),
            super::super::NOTICE_REGISTRY_EMPTY
        );
    }

    /// Gate da S2b-2b: a gravação de M entra no daemon mas a resposta
    /// estoura o prazo (vira queda); M2 e M3 ficam na fila com o daemon
    /// fora. Na volta o registro "mudou" — foi a própria gravação: a fila é
    /// refeita por cima e M, M2 e M3 ficam no registro e na tela, sem o aviso
    /// de que o registro venceu.
    #[test]
    fn a_lost_reply_keeps_the_queue_on_the_way_back() {
        let mut daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        let told = notices(&mgr);
        mgr.reconnect_daemon_registry_with(daemon.reconnect());
        let ws = mgr.state().workspaces[0].id;
        let first = mgr.state().workspaces[0].tabs[0].id;
        let split = mgr.read(|l| l.sessions[0].tabs[0].root.as_ref().unwrap().id());
        mgr.create_tab(Uuid::new_v4(), Some(ws)).unwrap();

        fail_next(&mgr, super::daemon::Fail::LoseReply);
        mgr.rename_workspace(ws, "um").unwrap();
        assert_eq!(saved_label(&daemon), "um");
        daemon.die(&mgr);
        mgr.set_split_ratio(split, 0.3, true).unwrap();
        mgr.activate_tab(first).unwrap();
        assert_eq!(told.try_recv().unwrap(), super::super::NOTICE_DAEMON_DOWN);

        daemon.come_back();
        mgr.recover_daemon_registry().unwrap();
        let saved = daemon.client().registry_get().unwrap().1;
        assert_eq!(saved.sessions[0].label, "um");
        assert_eq!(ratio(&saved), 0.3);
        assert_eq!(saved.sessions[0].active_tab, Some(first));
        let state = mgr.state();
        assert_eq!(state.workspaces[0].name, "um");
        assert_eq!(mgr.read(ratio), 0.3);
        assert_eq!(mgr.read(|l| l.sessions[0].active_tab), Some(first));
        assert!(told.try_recv().is_err());
    }

    /// Gate da S2b-2b: na volta, a tela vence com a fila atrás (uma mudança
    /// de fora chegou com o arrasto em curso) — a gravação traz a de fora
    /// para a tela, e a volta diz que a tela mudou (quem chama emite o
    /// layout).
    #[test]
    fn the_way_back_tells_when_the_screen_changed() {
        let mut daemon = Daemon::start(true);
        let (_store, valid, mgr) = booted(&daemon);
        mgr.reconnect_daemon_registry_with(daemon.reconnect());
        let split = mgr.read(|l| l.sessions[0].tabs[0].root.as_ref().unwrap().id());
        mgr.set_split_ratio(split, 0.3, false).unwrap();
        rename_from_outside(&daemon, "de fora");
        assert!(!mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        daemon.die(&mgr);
        daemon.come_back();

        assert!(mgr.recover_daemon_registry().unwrap());
        assert_eq!(mgr.state().workspaces[0].name, "de fora");
        let saved = daemon.client().registry_get().unwrap().1;
        assert_eq!(saved.sessions[0].label, "de fora");
        assert_eq!(ratio(&saved), 0.3);
    }

    /// Gate da S2b-2b: com o daemon fora, os comandos de layout (ativar e
    /// mover aba, fechar aba e pane) dão `Ok` — a mudança está na memória e
    /// o comando emite o layout; fechar devolve as sessões para descartar.
    /// Só o erro da própria mudança volta.
    #[test]
    fn layout_commands_succeed_with_the_daemon_down() {
        let daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        let ws = mgr.state().workspaces[0].id;
        let first = mgr.state().workspaces[0].tabs[0].id;
        let (b, c) = (Uuid::new_v4(), Uuid::new_v4());
        mgr.create_tab(b, Some(ws)).unwrap();
        mgr.create_tab(c, Some(ws)).unwrap();
        let tabs: Vec<_> = mgr.state().workspaces[0]
            .tabs
            .iter()
            .map(|t| t.id)
            .collect();
        daemon.die(&mgr);

        mgr.activate_tab(first).unwrap();
        assert_eq!(mgr.read(|l| l.sessions[0].active_tab), Some(first));
        mgr.move_tab(first, 2).unwrap();
        assert_eq!(mgr.state().workspaces[0].tabs[2].id, first);
        assert_eq!(mgr.close_tab(tabs[2]).unwrap(), vec![c]);
        assert!(!mgr.state().workspaces[0]
            .tabs
            .iter()
            .any(|t| t.id == tabs[2]));
        let pane = mgr.pane_of_session(b).unwrap();
        assert_eq!(mgr.close_pane(pane).unwrap(), vec![b]);
        assert!(mgr.pane_of_session(b).is_none());
        // O erro da própria mudança (antes de aplicar) ainda volta.
        assert!(mgr.activate_tab(Uuid::new_v4()).is_err());
    }

    /// O `ClosePane` do registro não conhece o histórico de foco: o pane que
    /// herdou o foco na tela é o que fica gravado no daemon.
    #[test]
    fn the_focus_after_closing_reaches_the_daemon() {
        let daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        let mut panes = vec![mgr.focused_pane().unwrap()];
        for _ in 0..3 {
            let last = *panes.last().unwrap();
            let kind = tyba_registry::SplitKind::V;
            panes.push(mgr.split_pane(last, kind, Uuid::new_v4()).unwrap());
        }
        mgr.close_pane(panes[3]).unwrap();
        assert_eq!(mgr.focused_pane(), Some(panes[2]));
        let saved = daemon.client().registry_get().unwrap().1;
        assert_eq!(saved.focused_pane(), Some(panes[2]));
        assert!(!mgr.extras.read().unsaved());
    }

    /// Gate da S2b-2b: o daemon recusa uma `Change` — ela sai da fila, a
    /// tela volta ao registro para ela, o dono é avisado e a fila segue.
    #[test]
    fn a_refused_change_leaves_the_queue_and_the_screen() {
        let daemon = Daemon::start(true);
        let (_store, _valid, mgr) = booted(&daemon);
        let told = notices(&mgr);
        let split = mgr.read(|l| l.sessions[0].tabs[0].root.as_ref().unwrap().id());
        let before = mgr.read(ratio);
        fail_next(&mgr, super::daemon::Fail::Refuse);
        mgr.set_split_ratio(split, 0.3, true).unwrap();
        assert_eq!(
            told.try_recv().unwrap(),
            super::super::NOTICE_CHANGE_REFUSED
        );
        assert_eq!(mgr.read(ratio), before);
        assert_eq!(ratio(&daemon.client().registry_get().unwrap().1), before);

        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "depois").unwrap();
        assert_eq!(saved_label(&daemon), "depois");
        assert_eq!(mgr.read(ratio), before);
        assert!(told.try_recv().is_err());
    }
}
