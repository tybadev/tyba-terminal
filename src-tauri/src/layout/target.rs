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
//! - **Troca inteira em cima da versão conhecida.** Cada gravação é um
//!   `Replace` com `expect`. Se outro cliente gravou no meio (`Stale`), ou o
//!   registro recomeçou, relê a versão e reaplica uma vez: o layout que vale
//!   é o que o dono vê na tela, como no SQLite de hoje. As mutações por
//!   `Change` ficam para a S2b-2b.
//! - **Avisos de outro cliente (S2b-2a):** a tela ouve `RegistryUpdated`
//!   numa conexão própria e relê o que não é dela
//!   (`LayoutManager::watch_daemon_registry`).
//! - **Falhou, a mudança fica na tela.** O erro volta ao `Registry` do app,
//!   que grava em modo `update_best_effort`: a memória já mudou.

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
pub(super) use daemon::DaemonRegistry;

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
    use std::sync::Arc;

    use parking_lot::Mutex;
    use tyba_registry::{Layout, Storage, StorageError};

    use crate::daemon::client::{DaemonClient, Failure, RegistryBase};

    /// O [`DaemonRegistry`] dividido entre o `Registry` do app (que grava
    /// por ele) e o [`super::Target`] (que o entrega aos avisos).
    pub(super) struct Shared(pub(super) Arc<DaemonRegistry>);

    impl Storage for Shared {
        fn load(&self) -> Result<Option<Layout>, StorageError> {
            self.0.load()
        }

        fn save(&self, layout: &Layout) -> Result<(), StorageError> {
            self.0.save(layout)
        }
    }

    /// O registro do daemon local como destino do layout.
    pub(in crate::layout) struct DaemonRegistry {
        client: Arc<DaemonClient>,
        /// Em cima de quê a próxima troca entra: a versão da última
        /// resposta, ou a migração.
        base: Mutex<RegistryBase>,
        /// Quantos `Get` a releitura fez (os testes contam).
        #[cfg(test)]
        pub(in crate::layout) rereads: std::sync::atomic::AtomicU64,
    }

    impl DaemonRegistry {
        /// Só o daemon local: o remoto nunca recebe o layout desta máquina.
        pub(in crate::layout) fn new(
            client: Arc<DaemonClient>,
            base: RegistryBase,
        ) -> Result<Self, String> {
            if client.is_remote() {
                return Err("o registro de sessões só vale no daemon local".into());
            }
            Ok(Self {
                client,
                base: Mutex::new(base),
                #[cfg(test)]
                rereads: Default::default(),
            })
        }

        pub(in crate::layout) fn client(&self) -> &Arc<DaemonClient> {
            &self.client
        }

        /// O `Get` da releitura (S2b-2).
        pub(in crate::layout) fn reread(
            &self,
        ) -> Result<(crate::daemon::protocol::RegistryVersion, Layout), String> {
            #[cfg(test)]
            self.rereads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.client.registry_get()
        }

        /// A versão do registro que a tela tem: a da última gravação deste
        /// app ou a da última releitura.
        pub(in crate::layout) fn base(&self) -> RegistryBase {
            *self.base.lock()
        }

        pub(in crate::layout) fn set_base(&self, base: RegistryBase) {
            *self.base.lock() = base;
        }
    }

    fn other(why: impl std::fmt::Display) -> StorageError {
        StorageError::Other(format!("registro do daemon: {why}"))
    }

    impl Storage for DaemonRegistry {
        fn load(&self) -> Result<Option<Layout>, StorageError> {
            let (version, layout) = self.client.registry_get().map_err(other)?;
            *self.base.lock() = RegistryBase::Version(version);
            Ok((version.generation > 0).then_some(layout))
        }

        fn save(&self, layout: &Layout) -> Result<(), StorageError> {
            let mut base = self.base.lock();
            let why = match self.client.registry_replace(layout, *base) {
                Ok(version) => {
                    *base = RegistryBase::Version(version);
                    return Ok(());
                }
                // Sem resposta: nada a reaplicar com certeza.
                Err(Failure::Uncertain(why)) => return Err(other(why)),
                Err(Failure::Refused(why)) => why,
            };
            // Recusado: outro cliente gravou no meio (`Stale`, `AlreadyWritten`),
            // o registro recomeçou (`Recreated`) — ou o conteúdo não cabe, e a
            // segunda volta recusa igual. Relê a versão e reaplica uma vez.
            let (version, _) = self.client.registry_get().map_err(other)?;
            let retry = match *base {
                RegistryBase::Migrate if version.generation == 0 => RegistryBase::Migrate,
                _ => RegistryBase::Version(version),
            };
            match self.client.registry_replace(layout, retry) {
                Ok(version) => {
                    eprintln!(
                        "[tyba] registro do daemon mudou por fora ({why}); layout reaplicado"
                    );
                    *base = RegistryBase::Version(version);
                    Ok(())
                }
                Err(e) => Err(other(e)),
            }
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
            let socket = dir.path().join("d.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let setup = with_registry.then(|| RegistrySetup {
                dir: dir.path().join("data").join("registry"),
                redact: Arc::new(|s: &str| s.to_string()),
            });
            let server = Server::with_registry(Arc::new(Host::new()), setup);
            let serving = Arc::clone(&server);
            std::thread::spawn(move || serving.serve(&listener));
            Daemon {
                server,
                socket,
                _dir: dir,
            }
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
        assert!(super::DaemonRegistry::new(daemon.remote_client(), RegistryBase::Migrate).is_err());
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
            let mgr = manager(&store);
            mgr.load_remapped(&valid, &HashMap::new());
            let ws = mgr.state().workspaces[0].id;
            mgr.rename_workspace(ws, &"n".repeat(600)).unwrap();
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

    /// O daemon recusou a gravação: a mudança continua na tela, e o erro
    /// volta a quem chamou.
    #[test]
    fn a_failed_save_keeps_the_change_on_screen() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        let mgr = manager(&store);
        boot(&mgr, daemon.client(), &valid);
        let ws = mgr.state().workspaces[0].id;
        let long = "n".repeat(600);
        assert!(mgr.rename_workspace(ws, &long).is_err());
        assert_eq!(mgr.state().workspaces[0].name, long);
        assert!(mgr.in_daemon_registry());
        assert_eq!(
            daemon.client().registry_get().unwrap().1.sessions[0].label,
            "dev"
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
    /// arrasto em curso, a gravação que falhou — a releitura não a apaga; a
    /// próxima gravação que dá certo leva a tela.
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
        assert_eq!(
            daemon.client().registry_get().unwrap().1.sessions[0].label,
            "dev"
        );

        let ws = mgr.state().workspaces[0].id;
        let long = "n".repeat(600);
        assert!(mgr.rename_workspace(ws, &long).is_err());
        rename_from_outside(&daemon, "de fora de novo");
        assert!(!mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        assert_eq!(mgr.state().workspaces[0].name, long);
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
}
