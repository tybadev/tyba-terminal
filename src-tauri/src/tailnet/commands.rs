//! Os comandos do Tauri do tailnet (T6b) e a montagem do
//! [`Service`](super::service::Service) no app. Só a ponte: a regra mora no
//! serviço. A sessão num aparelho pareado vai pelos comandos do R2
//! (`remote_session_create`/`remote_session_open` com o `host_id`
//! `tailnet:<chave>`); aqui só a lista das sessões dele.

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager};

use super::gate::LocalAgent;
use super::service::{
    Deps, DeviceView, Event, HereView, Service, Status, EVENT_DEVICES, EVENT_HERE,
};
use crate::error::AppError;

/// O serviço no estado do Tauri.
pub struct Tailnet(pub Arc<Service>);

/// O `tyba-ptyd` local, ao lado do executável do app (o bundle do release o
/// põe ali com o `tyba-tailnet`, T8). Sem ele, ou sem o hash compilado (build
/// de dev), o portão recusa sessão nova (sem o agente não há sessão, como sem
/// o `pre-push`).
///
/// O nome não é `tyba-ptyd` porque nenhum sidecar pode ter nome de pacote do
/// workspace: o `tauri-build` copia o `externalBin` para uma pasta onde o
/// Cargo novo guarda `build/<pacote>/` (ver `scripts/sidecars.sh`).
pub const LOCAL_PTYD: &str = "tyba-ptyd-local";

/// A pasta de dados privada: a da instância (`TYBA_DATA_DIR`) ou a do
/// perfil.
fn base_dir() -> Option<PathBuf> {
    std::env::var_os("TYBA_DATA_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(crate::lsp::resolve_data_dir)
}

fn account() -> Option<crate::remote::spawn::RemotePasswd> {
    let a = tyba_ptyd::remote::account()?;
    Some(crate::remote::spawn::RemotePasswd {
        user: a.user,
        home: a.home,
        shell: a.shell,
    })
}

/// O `tyba-ptyd` em `dir`, com o [`helper::verify`](super::helper::verify)
/// inteiro do auxiliar: sem symlink, dono eu ou root, sem escrita de
/// grupo/outros no arquivo, na pasta e nos ancestrais, e o sha256 compilado
/// no app (`TYBA_LOCAL_PTYD_SHA256`). Conferido a cada sessão nova. Quem
/// executa é o shell da sessão, pelo caminho (`TYBA_BIN`), não este
/// processo: o fd conferido não vale aqui, e o que fecha a janela até lá é a
/// regra dos ancestrais.
fn local_ptyd(dir: &std::path::Path, expected: Option<[u8; 32]>) -> Result<PathBuf, String> {
    let bin = dir.join(LOCAL_PTYD);
    super::helper::verify(&bin, expected).map_err(|e| format!("tyba-ptyd local: {e}"))?;
    Ok(bin)
}

fn local_agent() -> Result<LocalAgent, String> {
    let exe = std::env::current_exe().map_err(|_| "sem o executável")?;
    let bin = local_ptyd(
        exe.parent().ok_or("sem a pasta do executável")?,
        super::helper::expected_local_ptyd(),
    )?;
    let home = account().ok_or("account")?.home;
    Ok(LocalAgent {
        bin,
        wrapper_dir: super::gate::ensure_agent_dir(std::path::Path::new(&home))?,
        socket: crate::daemon::resolve_daemon_socket_path(),
    })
}

/// O interruptor "Entrar no tailnet" (T7), guardado entre execuções:
/// `on`/`off` nas configurações do banco. Ausente = desligado.
pub const KEY_UP: &str = "tailnet.up";
/// O nome deste aparelho na tela ("Este aparelho", T7). O nó segue
/// `tyba-<hex>`; o outro lado recebe este nome no pareamento (T7b, escolha
/// 4: o `HELLO` do [`super::pairing::flow`]).
pub const KEY_LABEL: &str = "tailnet.label";

/// O boot sobe o nó só com a flag **e** o interruptor ligados: desligar na
/// tela vale também para a próxima abertura.
pub fn boot_up(flag: bool, switch: Option<&str>) -> bool {
    flag && switch == Some("on")
}

/// O nome que a pessoa deu a este aparelho
/// ([`super::pairing::device_label`]: contado em `char`, emoji composto
/// aceito). Vazio = sem nome (a tela mostra o do nó). Inválido → `bad_label`.
pub fn clean_device_label(raw: &str) -> Result<Option<String>, String> {
    super::pairing::device_label(raw)
}

fn remember(app: &AppHandle, key: &str, value: &str) {
    if let Some(state) = app.try_state::<crate::AppState>() {
        if let Err(e) = state.store.set_setting(key, value) {
            eprintln!("[tyba] tailnet: não gravou {key} ({e})");
        }
    }
}

fn recall(app: &AppHandle, key: &str) -> Option<String> {
    app.try_state::<crate::AppState>()?
        .store
        .get_setting(key)
        .ok()
        .flatten()
}

/// A flag mudou no `config.toml` (o `emit_config_changes` do `lib.rs`).
/// Cada mudança solta uma thread, mas elas passam uma por vez
/// ([`Service::apply_flag`]) e cada uma lê a flag **atual** da config: duas
/// mudanças seguidas que rodam fora de ordem acabam no valor do fim.
pub fn flag_changed(app: &AppHandle, config: crate::config::SharedConfig) {
    let Ok(s) = service(app) else { return };
    let keep = app.clone();
    let _ = std::thread::Builder::new()
        .name("tailnet-flag".into())
        .spawn(move || {
            let current = || {
                super::enabled(
                    config
                        .get(crate::config::schema::KEY_EXPERIMENTAL_TAILNET)
                        .as_deref(),
                )
            };
            let switch = || recall(&keep, KEY_UP).as_deref() == Some("on");
            if let Err(e) = s.apply_flag(&current, &switch) {
                eprintln!("[tyba] tailnet: o nó não subiu ({})", redact(&e));
            }
        });
}

/// O nome de um aparelho pareado (`tailnet:<chave>`) para quem procura o
/// Host de uma sessão pelo `host_id`. `None` sem o serviço ou fora da lista.
pub fn device_name(app: &AppHandle, host_id: &str) -> Option<String> {
    service(app).ok()?.device_name(host_id)
}

/// Monta o serviço e o põe no estado. Com a flag e o interruptor ligados
/// ([`boot_up`]), sobe o nó numa thread (o boot não espera o Keychain nem o
/// auxiliar). Flag desligada: nada toca em disco.
pub fn install(app: &AppHandle, enabled: bool) {
    let up = boot_up(enabled, recall(app, KEY_UP).as_deref());
    // Sem pasta de dados (sem `HOME`), caminho vazio: a pasta do nó não
    // abre e a primeira ação falha, sem cair num temporário.
    let base = base_dir().unwrap_or_default();
    let key_base = base.clone();
    let deps = Deps {
        start_node: Box::new(|opts, on_change| super::Node::start(opts, on_change)),
        key: Box::new(move || {
            super::identity::load_or_create(&*super::identity::default_store(&key_base))
        }),
        daemon: Arc::new(|| UnixStream::connect(crate::daemon::resolve_daemon_socket_path())),
        account: Box::new(account),
        hooks: Arc::new(crate::session::ensure_git_hooks),
        agent: Arc::new(local_agent),
        registry: {
            let app = app.clone();
            Arc::new(move || registry_ready(&app))
        },
        window: super::pairing::flow::WINDOW,
    };
    let handle = app.clone();
    let service = Service::new(enabled, base, deps, move |e: Event| {
        let name = e.name();
        let _ = match e {
            Event::State(s) => handle.emit(name, s),
            Event::Pairing(p) => handle.emit(name, p),
            Event::Devices => handle.emit(EVENT_DEVICES, ()),
            Event::Here => handle.emit(EVENT_HERE, ()),
            Event::Entered(e) => {
                entered_notice(&handle, &e);
                handle.emit(name, e)
            }
        };
    });
    service.set_label(recall(app, KEY_LABEL));
    app.manage(Tailnet(service.clone()));
    if up {
        let _ = std::thread::Builder::new()
            .name("tailnet-boot".into())
            .spawn(move || {
                if let Err(e) = service.start() {
                    eprintln!("[tyba] tailnet: o nó não subiu ({})", redact(&e));
                }
            });
    }
}

/// O texto do aviso do SO quando um aparelho entra numa sessão (escolha
/// 25, quadro T4g): "work-laptop entrou em claude · tyba-service". Os nomes
/// vêm do par (o do aparelho, no pareamento; o da sessão, às vezes do
/// `Spawn` dele): redigidos.
pub fn entered_text(e: &super::service::Entered) -> String {
    let text = match &e.label {
        Some(l) => format!("{} entrou em {l}", e.device),
        None => format!("{} entrou numa sessão deste computador", e.device),
    };
    redact(&text)
}

fn entered_notice(app: &AppHandle, e: &super::service::Entered) {
    use tauri_plugin_notification::NotificationExt;
    let shown = app
        .notification()
        .builder()
        .title("Tyba — tailnet")
        .body(entered_text(e))
        .show();
    if let Err(err) = shown {
        eprintln!("[tyba] tailnet: aviso de entrada falhou ({err})");
    }
}

/// O portão serve a leitura do registro (S6) só depois do boot completo (os
/// literais do Orbit das sessões que voltaram já estão na redação) e com o
/// layout deste app gravando no registro do daemon (com a flag
/// `sessions_in_daemon` desligada, ou degradado para o SQLite, o registro do
/// daemon é uma cópia velha). Sem o estado do app ainda, não serve.
fn registry_ready(app: &AppHandle) -> bool {
    app.try_state::<crate::AppState>()
        .is_some_and(|s| registry_servable(&s.boot, s.layout.in_daemon_registry()))
}

/// A regra do [`registry_ready`]: o boot **completo** (não só "pronto", que
/// também abre quando a thread de boot morre antes do `restore_on_boot`) e
/// o layout no registro do daemon. Fail-closed.
fn registry_servable(boot: &crate::boot::BootGate, in_daemon_registry: bool) -> bool {
    boot.completed() && in_daemon_registry
}

fn redact(s: &str) -> String {
    crate::session::redact::redact(s).into_owned()
}

/// `disabled` vira `tailnet.disabled`; o resto, `tailnet.failed` com o
/// motivo (códigos, sem texto livre do par).
pub fn app_error(code: String) -> AppError {
    if code == "disabled" {
        AppError::new("tailnet.disabled")
    } else {
        AppError::new("tailnet.failed").with("reason", redact(&code))
    }
}

pub fn service(app: &AppHandle) -> Result<Arc<Service>, AppError> {
    app.try_state::<Tailnet>()
        .map(|t| t.0.clone())
        .ok_or_else(|| AppError::new("tailnet.disabled"))
}

/// Fora da thread do IPC: Keychain, disco e o auxiliar.
async fn blocking<T: Send + 'static>(
    app: AppHandle,
    run: impl FnOnce(&Arc<Service>) -> Result<T, String> + Send + 'static,
) -> Result<T, AppError> {
    let s = service(&app)?;
    tauri::async_runtime::spawn_blocking(move || run(&s).map_err(app_error))
        .await
        .map_err(|e| app_error(e.to_string()))?
}

/// Também fora da thread do IPC: o `status` lê o estado do nó.
#[tauri::command]
pub async fn tailnet_status(app: AppHandle) -> Result<Status, AppError> {
    blocking(app, |s| Ok(s.status())).await
}

/// O interruptor ligado: sobe o nó e lembra para o próximo boot.
#[tauri::command]
pub async fn tailnet_start(app: AppHandle) -> Result<Status, AppError> {
    let keep = app.clone();
    blocking(app, move |s| {
        s.start()?;
        remember(&keep, KEY_UP, "on");
        Ok(s.status())
    })
    .await
}

/// O interruptor desligado: para o nó (sem sair do tailnet) e lembra.
#[tauri::command]
pub async fn tailnet_stop(app: AppHandle) -> Result<Status, AppError> {
    let keep = app.clone();
    blocking(app, move |s| {
        s.stop()?;
        remember(&keep, KEY_UP, "off");
        Ok(s.status())
    })
    .await
}

/// "Sair do tailnet" (T1f): o interruptor fica desligado depois.
#[tauri::command]
pub async fn tailnet_logout(app: AppHandle) -> Result<Status, AppError> {
    let keep = app.clone();
    blocking(app, move |s| {
        remember(&keep, KEY_UP, "off");
        s.logout()?;
        Ok(s.status())
    })
    .await
}

/// "Recomeçar lista" (T2c), só depois de um `pairings_*`.
#[tauri::command]
pub async fn tailnet_reset_pairings(app: AppHandle) -> Result<(), AppError> {
    blocking(app, |s| s.reset_pairings()).await
}

/// O nome deste aparelho na tela; `None` = o do nó.
#[tauri::command]
pub async fn tailnet_label(app: AppHandle) -> Result<Option<String>, AppError> {
    service(&app)?;
    let label = recall(&app, KEY_LABEL);
    Ok(label.and_then(|l| clean_device_label(&l).ok().flatten()))
}

/// "Renomear": grava o nome limpo (vazio apaga).
#[tauri::command]
pub async fn tailnet_set_label(app: AppHandle, label: String) -> Result<Option<String>, AppError> {
    let s = service(&app)?;
    let clean = clean_device_label(&label).map_err(app_error)?;
    remember(&app, KEY_LABEL, clean.as_deref().unwrap_or(""));
    s.set_label(clean.clone());
    Ok(clean)
}

#[tauri::command]
pub async fn tailnet_devices(app: AppHandle) -> Result<Vec<DeviceView>, AppError> {
    blocking(app, |s| s.devices()).await
}

/// Revoga pelo portão e esquece o link deste lado com o aparelho.
#[tauri::command]
pub async fn tailnet_revoke(app: AppHandle, device: String) -> Result<bool, AppError> {
    let links = app.clone();
    blocking(app, move |s| {
        let r = s.revoke(&device);
        if let Some(l) = links.try_state::<crate::remote::link::Links>() {
            l.forget(&device);
        }
        r
    })
    .await
}

#[tauri::command]
pub async fn tailnet_drop_device(app: AppHandle, device: String) -> Result<(), AppError> {
    blocking(app, move |s| s.drop_device(&device)).await
}

#[tauri::command]
pub async fn tailnet_here(app: AppHandle) -> Result<Vec<HereView>, AppError> {
    blocking(app, |s| s.here()).await
}

#[tauri::command]
pub async fn tailnet_pair_open(app: AppHandle) -> Result<u64, AppError> {
    blocking(app, |s| s.pair_open()).await
}

#[tauri::command]
pub async fn tailnet_pair_dial(app: AppHandle, host: String) -> Result<u64, AppError> {
    blocking(app, move |s| s.pair_dial(&host)).await
}

#[tauri::command]
pub async fn tailnet_pair_confirm(app: AppHandle, attempt: u64) -> Result<(), AppError> {
    blocking(app, move |s| s.pair_confirm(attempt)).await
}

#[tauri::command]
pub async fn tailnet_pair_cancel(app: AppHandle, attempt: u64) -> Result<(), AppError> {
    blocking(app, move |s| s.pair_cancel(attempt)).await
}

/// O link de pé com o aparelho `host_id` (`tailnet:<chave>`), ou um novo
/// pelo [`TailnetDial`](super::connect::TailnetDial). Devolve também o nome
/// do aparelho (o rótulo da aba).
pub fn link(
    app: &AppHandle,
    host_id: &str,
) -> Result<(Arc<crate::remote::link::Link>, String), AppError> {
    let s = service(app)?;
    let (dial, name) = s.dial_for(host_id).map_err(app_error)?;
    let links = app
        .try_state::<crate::remote::link::Links>()
        .ok_or_else(|| AppError::new("remote.unsupported_platform"))?;
    let link = links
        .connect_tailnet(host_id, Arc::new(dial))
        .map_err(|e| e.to_app_error())?;
    // A CLI remota das sessões deste aparelho (fatia 7), como no SSH
    // (`remote::flow`): antes de qualquer `attach` pelo link, que vai com
    // `relay: true` a partir daqui. Repetir num link já de pé só troca o
    // sink por outro igual.
    link.client().set_relay_sink(crate::remote::relay::sink(
        crate::relay_backend(app),
        host_id.to_string(),
        Arc::downgrade(link.client()),
    ));
    Ok((link, name.unwrap_or_else(|| "tailnet".into())))
}

/// As sessões do daemon do aparelho (a lista para "Abrir"), como a do R2:
/// sem `pid` nem `meta`, o Orbit marcado.
#[tauri::command]
pub async fn tailnet_device_sessions(
    app: AppHandle,
    device: String,
) -> Result<Vec<crate::remote::hello_list::RemoteSession>, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let (link, _) = link(&app, &device)?;
        let list = link
            .client()
            .list()
            .map_err(|e| AppError::new("remote.daemon_failed").with("detail", redact(&e)))?;
        Ok(list.into_iter().map(Into::into).collect())
    })
    .await
    .map_err(|e| app_error(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// O boot só sobe o nó com a flag e o interruptor ligados.
    #[test]
    fn boot_needs_the_flag_and_the_switch() {
        assert!(boot_up(true, Some("on")));
        assert!(!boot_up(true, Some("off")));
        assert!(!boot_up(true, None), "padrão: desligado");
        assert!(!boot_up(false, Some("on")), "sem a flag, nunca");
    }

    #[test]
    fn entered_text_names_device_and_session_and_redacts() {
        let e = |label: Option<&str>| super::super::service::Entered {
            session_id: uuid::Uuid::nil(),
            device: "work-laptop".into(),
            label: label.map(String::from),
        };
        assert_eq!(
            entered_text(&e(Some("claude · tyba-service"))),
            "work-laptop entrou em claude · tyba-service"
        );
        assert_eq!(
            entered_text(&e(None)),
            "work-laptop entrou numa sessão deste computador"
        );
        let leaked = entered_text(&e(Some("AKIAABCDEFGHIJKLMNOP")));
        assert!(!leaked.contains("AKIAABCDEFGHIJKLMNOP"), "{leaked}");
    }

    #[test]
    fn device_label_is_trimmed_bounded_and_clean() {
        assert_eq!(
            clean_device_label("  studio-mac "),
            Ok(Some("studio-mac".into()))
        );
        assert_eq!(clean_device_label("   "), Ok(None));
        assert_eq!(
            clean_device_label("Mac do estúdio"),
            Ok(Some("Mac do estúdio".into()))
        );
        assert!(clean_device_label("a\u{7}b").is_err());
        assert!(clean_device_label("a\nb").is_err());
        assert!(clean_device_label(&"x".repeat(41)).is_err());
        assert!(clean_device_label("\u{202e}evil").is_err(), "bidi");
        // Gate do T7a: emoji composto (FE0F/ZWJ) passa, como na S6a.
        assert_eq!(clean_device_label("⚙️ infra"), Ok(Some("⚙️ infra".into())));
        assert_eq!(clean_device_label("👩‍💻"), Ok(Some("👩‍💻".into())));
    }

    /// S6: o boot que morre entre religar o registro e o `restore_on_boot`
    /// do Orbit abre o `ready`, mas o portão não serve o registro; nem o
    /// boot completo com o layout fora do daemon.
    #[test]
    fn a_failed_boot_never_serves_the_registry() {
        let boot = crate::boot::BootGate::new();
        assert!(!registry_servable(&boot, true), "boot em curso");
        boot.mark_failed("pânico antes do restore_on_boot");
        assert!(boot.is_ready());
        assert!(!registry_servable(&boot, true), "boot que falhou");
        let ok = crate::boot::BootGate::new();
        ok.mark_completed();
        ok.mark_ready();
        assert!(registry_servable(&ok, true));
        assert!(!registry_servable(&ok, false), "layout fora do daemon");
    }

    fn mode(p: &std::path::Path, m: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    }

    /// O `tyba-ptyd` local passa pelo mesmo `verify` do auxiliar: sem o hash
    /// compilado, hash diferente, symlink, arquivo ou pasta com escrita de
    /// outros são recusados.
    #[test]
    fn local_ptyd_is_checked_like_the_helper() {
        use sha2::{Digest, Sha256};

        let d = tempfile::tempdir().unwrap();
        mode(d.path(), 0o700);
        let bin = d.path().join(LOCAL_PTYD);
        let body = b"#!/bin/sh\n";
        let good: [u8; 32] = Sha256::digest(body).into();
        let check = |h| local_ptyd(d.path(), h);
        assert!(check(Some(good)).is_err(), "sem o arquivo");
        std::fs::write(&bin, body).unwrap();
        mode(&bin, 0o755);
        assert_eq!(check(Some(good)), Ok(bin.clone()));
        assert!(check(None).is_err(), "build sem o hash");
        assert!(check(Some([7; 32])).is_err(), "hash diferente");

        // Escrita de outros (a de grupo depende do grupo privado: testada em
        // `helper::tests`).
        mode(&bin, 0o757);
        assert!(check(Some(good)).is_err(), "arquivo com escrita de outros");
        mode(&bin, 0o755);
        mode(d.path(), 0o707);
        assert!(check(Some(good)).is_err(), "pasta com escrita de outros");
        mode(d.path(), 0o700);

        // Um symlink no lugar do binário, mesmo apontando para um bom.
        let other = tempfile::tempdir().unwrap();
        mode(other.path(), 0o700);
        std::fs::rename(&bin, other.path().join("real")).unwrap();
        std::os::unix::fs::symlink(other.path().join("real"), &bin).unwrap();
        assert!(check(Some(good)).is_err(), "symlink");
    }

    /// Nenhum sidecar tem nome de pacote do workspace (o `tauri-build` morre
    /// com `IsADirectory` no layout novo do Cargo, ensaio dry-v2.0.0-4), e os
    /// nomes que o app procura são os que `scripts/sidecars.sh` põe no bundle.
    #[test]
    fn sidecar_names_never_collide_with_workspace_packages() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut manifests = vec![root.join("Cargo.toml")];
        for e in std::fs::read_dir(root.join("crates")).unwrap() {
            let m = e.unwrap().path().join("Cargo.toml");
            if m.exists() {
                manifests.push(m);
            }
        }
        let packages: Vec<String> = manifests
            .iter()
            .filter_map(|m| {
                let text = std::fs::read_to_string(m).unwrap();
                let pkg = text.split("[package]").nth(1)?;
                let line = pkg.lines().find(|l| l.trim_start().starts_with("name"))?;
                Some(line.split('"').nth(1)?.to_string())
            })
            .collect();
        assert!(packages.contains(&"tyba-ptyd".to_string()), "{packages:?}");
        for sidecar in [LOCAL_PTYD, super::super::helper::BINARY] {
            assert!(
                !packages.iter().any(|p| p == sidecar),
                "{sidecar} × {packages:?}"
            );
        }
        let script = std::fs::read_to_string(root.join("../scripts/sidecars.sh")).unwrap();
        for sidecar in [LOCAL_PTYD, super::super::helper::BINARY] {
            assert!(
                script.contains(&format!("\"MacOS/{sidecar}\"")),
                "{sidecar} no macOS"
            );
            assert!(
                script.contains(&format!("\"sidecars/{sidecar}\"")),
                "{sidecar} no Linux"
            );
        }
    }
}
