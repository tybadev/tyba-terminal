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
            })
        }

        pub(in crate::layout) fn client(&self) -> &Arc<DaemonClient> {
            &self.client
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

    /// S2b-2: a gravação do próprio app volta como aviso com a versão que
    /// ele já tem — nem relê nem reaplica.
    #[test]
    fn the_app_does_not_reapply_its_own_change() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        let mgr = Arc::new(manager(&store));
        boot(&mgr, daemon.client(), &valid);
        let changed = watching(&mgr, &valid);

        let ws = mgr.state().workspaces[0].id;
        mgr.rename_workspace(ws, "da tela").unwrap();
        let own = daemon.client().registry_get().unwrap().0;
        assert!(!mgr.refresh_from_daemon_registry(Some(own), &valid).unwrap());
        assert!(!mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        assert!(changed.recv_timeout(Duration::from_millis(500)).is_err());
        assert_eq!(mgr.state().workspaces[0].name, "da tela");
    }

    /// S2b-2: o layout de fora é entrada não confiável — passa pela poda do
    /// boot (pane de PTY que este app não tem não entra) e a sessão ativa
    /// da tela fica onde estava.
    #[test]
    fn a_refresh_goes_through_the_boot_rules() {
        let daemon = Daemon::start(true);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let valid = sqlite_with_layout(&store);
        let mgr = Arc::new(manager(&store));
        boot(&mgr, daemon.client(), &valid);
        let ours = mgr.state().active_workspace;

        let other = daemon.client();
        let (version, mut layout) = other.registry_get().unwrap();
        let foreign = Uuid::new_v4();
        let mut copy = layout.clone();
        let id = copy
            .create_session("de fora", None, foreign, Default::default())
            .unwrap();
        layout.sessions = copy.sessions;
        layout.active_session = Some(id);
        other
            .registry_replace(&layout, RegistryBase::Version(version))
            .unwrap();

        assert!(mgr.refresh_from_daemon_registry(None, &valid).unwrap());
        let state = mgr.state();
        assert_eq!(state.active_workspace, ours);
        let outside = state.workspaces.iter().find(|w| w.id == id).unwrap();
        assert!(outside.tabs.iter().all(|t| t.root.is_none()));
        let shown = mgr.read(|l| l.locate_pty(foreign).is_some());
        assert!(!shown);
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

    /// S2b-2: a conexão do aviso que cai (aqui, um daemon sem registro, que
    /// recusa) não derruba nada: a tela segue, e a releitura falha limpa.
    #[test]
    fn a_daemon_without_the_registry_refuses_the_watch() {
        let daemon = Daemon::start(false);
        assert!(daemon.client().registry_watch().is_err());
    }
}
