//! F2 do auto-update: baixa no fundo e instala só no clique (ADR
//! `2026-07-13-update-pede-confirmacao-nunca-silencioso`).
//!
//! Onde vale (decidido aqui, nunca no webview): setup NSIS no Windows e
//! AppImage no Linux, fora do perfil de dev e só com a chave pública no
//! `tauri.conf.json` (`plugins.updater.pubkey`). Fora disso — MSI, .deb,
//! .rpm, tar.gz, macOS, TYBA Dev ou chave vazia — fica o aviso de sempre.
//!
//! O fluxo: o `update_check` de sempre acha versão nova e não dispensada → o
//! `latest.json` é consultado pelo plugin, o arquivo é baixado uma vez por
//! versão para a pasta de cache e conferido (assinatura do plugin + o nome
//! assinado tem de ser o desta versão e desta plataforma) → "pronta". Só o
//! clique em "Reiniciar" lê o arquivo, confere de novo e instala.

use std::path::{Path, PathBuf};

use base64::Engine;
use minisign_verify::{PublicKey, Signature};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

use super::parse_version;

pub const EVENT: &str = "update://install";
const CACHE_DIR: &str = "update";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    Windows,
    Other,
}

/// Como o app em execução foi instalado (o tipo que o bundler grava no
/// binário de cada pacote).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    AppImage,
    Nsis,
    Other,
}

/// O que acontece com os terminais abertos ao reiniciar. Windows: sem daemon,
/// o fim do app derruba todos. Linux: o daemon é por versão do app, então os
/// do daemon seguem rodando na versão anterior e os de fora dele morrem —
/// nos dois casos não voltam na nova.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Terminals {
    Closed,
    NotRestored,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum InstallState {
    #[default]
    None,
    Downloading {
        version: String,
    },
    Ready {
        version: String,
        terminals: Terminals,
    },
    Error {
        version: String,
        message: String,
    },
}

/// O estado com um contador: evento e resposta de comando não chegam em
/// ordem garantida, e o front fica com o de `seq` maior.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub seq: u64,
    #[serde(flatten)]
    pub state: InstallState,
}

pub fn applies(os: Os, kind: InstallKind, appimage_env: bool, is_dev: bool, pubkey: &str) -> bool {
    if is_dev || pubkey.trim().is_empty() {
        return false;
    }
    match (os, kind) {
        (Os::Linux, InstallKind::AppImage) => appimage_env,
        (Os::Windows, InstallKind::Nsis) => true,
        _ => false,
    }
}

pub fn terminals_on_restart(os: Os) -> Terminals {
    match os {
        Os::Windows => Terminals::Closed,
        _ => Terminals::NotRestored,
    }
}

/// Baixar de novo só se a versão não está baixando nem pronta.
pub fn should_download(current: &InstallState, version: &str) -> bool {
    match current {
        InstallState::Downloading { version: v } | InstallState::Ready { version: v, .. } => {
            v != version
        }
        InstallState::None | InstallState::Error { .. } => true,
    }
}

/// O nome assinado (o `file:` do comentário confiável) tem de ser o artefato
/// desta versão e desta plataforma. Sem isso, um `latest.json` adulterado
/// casaria a versão nova com o artefato assinado de uma versão antiga
/// (downgrade) ou de outro pacote: o `tauri signer` 2.11 não grava a versão
/// na assinatura, então o `require_signed_version` do plugin não serve.
pub fn signed_name_fits(name: &str, version: &str, os: Os) -> bool {
    let kind = match os {
        Os::Linux => name.ends_with(".AppImage"),
        Os::Windows => name.ends_with("-setup.exe"),
        Os::Other => false,
    };
    kind && name.contains(&format!("_{version}_"))
}

fn decode_text(b64: &str, what: &str) -> Result<String, String> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|_| format!("{what}: base64 inválido"))?;
    String::from_utf8(raw).map_err(|_| format!("{what}: não é texto"))
}

/// A mesma conferência do plugin (minisign com a chave embutida) mais o nome
/// assinado. Roda depois do download e de novo antes de instalar, sobre os
/// bytes que vão ser instalados.
pub fn verify(
    bytes: &[u8],
    signature_b64: &str,
    pubkey_b64: &str,
    version: &str,
    os: Os,
) -> Result<(), String> {
    let pubkey = PublicKey::decode(&decode_text(pubkey_b64, "chave pública")?)
        .map_err(|e| format!("chave pública: {e}"))?;
    let signature = Signature::decode(&decode_text(signature_b64, "assinatura")?)
        .map_err(|e| format!("assinatura: {e}"))?;
    pubkey
        .verify(bytes, &signature, false)
        .map_err(|e| format!("assinatura não confere: {e}"))?;
    // Só depois do `verify`: a assinatura global cobre o comentário confiável.
    let name = signature
        .trusted_comment()
        .split('\t')
        .find_map(|field| field.strip_prefix("file:"))
        .unwrap_or_default();
    if !signed_name_fits(name, version, os) {
        return Err(format!(
            "a assinatura é de \"{name}\", não do pacote da versão {version}"
        ));
    }
    Ok(())
}

fn current_os() -> Os {
    if cfg!(target_os = "linux") {
        Os::Linux
    } else if cfg!(windows) {
        Os::Windows
    } else {
        Os::Other
    }
}

fn current_kind() -> InstallKind {
    use tauri::utils::config::BundleType;
    match tauri::utils::platform::bundle_type() {
        Some(BundleType::AppImage) => InstallKind::AppImage,
        Some(BundleType::Nsis) => InstallKind::Nsis,
        _ => InstallKind::Other,
    }
}

/// A chave de `plugins.updater.pubkey`, se a instalação no app vale aqui.
fn enabled_pubkey(app: &AppHandle) -> Option<String> {
    let pubkey = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|u| u.get("pubkey"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    let appimage = std::env::var_os("APPIMAGE").is_some();
    applies(
        current_os(),
        current_kind(),
        appimage,
        crate::profile::IS_DEV,
        &pubkey,
    )
    .then_some(pubkey)
}

#[derive(Default)]
struct Slot {
    snapshot: Snapshot,
    update: Option<Update>,
}

static SLOT: parking_lot::Mutex<Option<Slot>> = parking_lot::Mutex::new(None);

fn with_slot<T>(f: impl FnOnce(&mut Slot) -> T) -> T {
    let mut guard = SLOT.lock();
    f(guard.get_or_insert_with(Slot::default))
}

fn set_state(slot: &mut Slot, state: InstallState) {
    slot.snapshot.seq += 1;
    slot.snapshot.state = state;
}

pub fn snapshot() -> Snapshot {
    with_slot(|slot| slot.snapshot.clone())
}

fn emit(app: &AppHandle) {
    let _ = app.emit(EVENT, snapshot());
}

fn cache_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_cache_dir()
        .map(|dir| dir.join(CACHE_DIR))
        .map_err(|e| e.to_string())
}

fn cache_file(dir: &Path, version: &str) -> Result<PathBuf, String> {
    // A versão vem do `latest.json`: só X.Y.Z vira nome de arquivo.
    if parse_version(version).is_none() {
        return Err(format!("versão fora do formato: {version}"));
    }
    Ok(dir.join(format!("{version}.bin")))
}

/// Um pacote por vez na pasta: o de outra versão sai.
fn store_cache(dir: &Path, file: &Path, bytes: &[u8]) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let part = file.with_extension("part");
    std::fs::write(&part, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&part, file).map_err(|e| e.to_string())
}

/// Chamado pelo `update_check` com a versão nova não dispensada do aviso.
/// Fora de onde vale, não faz nada (fica o aviso). Uma vez por versão.
pub fn start(app: &AppHandle, notice_version: &str) {
    let Some(pubkey) = enabled_pubkey(app) else {
        return;
    };
    let claimed = with_slot(|slot| {
        if !should_download(&slot.snapshot.state, notice_version) {
            return false;
        }
        slot.update = None;
        set_state(
            slot,
            InstallState::Downloading {
                version: notice_version.to_string(),
            },
        );
        true
    });
    if !claimed {
        return;
    }
    let app = app.clone();
    let notice_version = notice_version.to_string();
    tauri::async_runtime::spawn(async move {
        let outcome = prepare(&app, &pubkey).await;
        with_slot(|slot| match outcome {
            Ok(update) => {
                let version = update.version.clone();
                slot.update = Some(update);
                set_state(
                    slot,
                    InstallState::Ready {
                        version,
                        terminals: terminals_on_restart(current_os()),
                    },
                );
            }
            Err(message) => {
                eprintln!("[update] baixar a versão {notice_version}: {message}");
                set_state(
                    slot,
                    InstallState::Error {
                        version: notice_version,
                        message,
                    },
                );
            }
        });
        emit(&app);
    });
}

async fn prepare(app: &AppHandle, pubkey: &str) -> Result<Update, String> {
    let handle = app.clone();
    let updater = app
        .updater_builder()
        // Windows: o plugin sai com `process::exit` logo depois de abrir o
        // setup, sem `RunEvent::Exit` — o fim de sempre do app roda aqui.
        .on_before_exit(move || {
            crate::shutdown_for_exit(&handle);
            handle.cleanup_before_exit();
        })
        .build()
        .map_err(|e| e.to_string())?;
    let update = updater
        .check()
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "o latest.json não traz versão mais nova".to_string())?;
    let os = current_os();
    let dir = cache_dir(app)?;
    let file = cache_file(&dir, &update.version)?;
    if let Ok(bytes) = std::fs::read(&file) {
        if verify(&bytes, &update.signature, pubkey, &update.version, os).is_ok() {
            return Ok(update);
        }
    }
    let bytes = update
        .download(|_, _| {}, || {})
        .await
        .map_err(|e| e.to_string())?;
    verify(&bytes, &update.signature, pubkey, &update.version, os)?;
    store_cache(&dir, &file, &bytes)?;
    Ok(update)
}

/// O clique em "Reiniciar". Windows: o plugin abre o setup NSIS e sai (o
/// setup reabre o app). Linux: troca a AppImage e reinicia pelo caminho de
/// saída de sempre (`RunEvent::Exit`).
pub fn install_and_restart(app: &AppHandle) -> Result<(), String> {
    let result = install(app);
    if let Err(message) = &result {
        with_slot(|slot| {
            let version = match &slot.snapshot.state {
                InstallState::Ready { version, .. } => version.clone(),
                _ => String::new(),
            };
            slot.update = None;
            set_state(
                slot,
                InstallState::Error {
                    version,
                    message: message.clone(),
                },
            );
        });
        emit(app);
    }
    result
}

fn install(app: &AppHandle) -> Result<(), String> {
    let pubkey = enabled_pubkey(app).ok_or("atualização pelo app desligada aqui")?;
    let (update, version) = with_slot(|slot| match (&slot.snapshot.state, &slot.update) {
        (InstallState::Ready { version, .. }, Some(update)) => {
            Some((update.clone(), version.clone()))
        }
        _ => None,
    })
    .ok_or("nenhuma atualização pronta")?;
    let file = cache_file(&cache_dir(app)?, &version)?;
    let bytes = std::fs::read(&file).map_err(|e| e.to_string())?;
    verify(&bytes, &update.signature, &pubkey, &version, current_os())?;
    update.install(&bytes).map_err(|e| e.to_string())?;
    app.request_restart();
    Ok(())
}

/// O dono dispensou a versão: o pacote baixado sai do disco.
pub fn dismiss(app: &AppHandle, version: &str) {
    let dropped = with_slot(|slot| match &slot.snapshot.state {
        InstallState::Ready { version: v, .. } if v == version => {
            slot.update = None;
            set_state(slot, InstallState::None);
            true
        }
        _ => false,
    });
    if dropped {
        if let Ok(dir) = cache_dir(app) {
            let _ = std::fs::remove_dir_all(dir);
        }
        emit(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Chave DESCARTÁVEL (`tauri signer generate --ci -p ""`, privada apagada
    // logo depois); cada `.sig` assina o texto "tyba fixture" com o nome dado.
    const PUB: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEE5MkEwN0YxNTMwNTQ0RjIKUldUeVJBVlQ4UWNxcVUzTHZrUTFUUnRBSHExUjA3WGVQQzVtRHcxamtxNy81aUdEQVNacEdvVDYK";
    const SIG_APPIMAGE_220: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUeVJBVlQ4UWNxcWZZa3VDQzVlR21QVExROWFuN2pMVVhVeTlVVEpXd05zaEQvNEdKRE5jV2pSSjZVYmhFaitLVWZZNXQ4WHdiKzdkUE5xeEU0S0wzdm9Na2tIT2tBV2dFPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NDQzMjA2CWZpbGU6VHliYV8yLjIuMF9hbWQ2NC5BcHBJbWFnZQpreVVaSnNyTWE5ZFFCNG43SnNTNzVWaTlWWXVZKzRyaFZUZlFqSTFyNHpWbzdXU3dKbWV1YTkvODB4YVFCdjdjV0M3MFJZd2NvS2NLVGJ0YlUra3REQT09Cg==";
    const SIG_SETUP_220: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUeVJBVlQ4UWNxcWU0Y1JXYkI3Ky8xTGNxdVZ0QmZZM2dRQ1RTRHhGdnRVNVY5ck5IRjJKZ2lhdEtSY1l2NXVTUklXMmhTR0JybjdOaUZJSHgyWjlESFZycG14Q2pNYmc4PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NDQzMjA2CWZpbGU6VHliYV8yLjIuMF94NjQtc2V0dXAuZXhlCmZ1WlgrcFhTaXVvSHEwL2RwNHhUQU10OUo0M0diYzlpcTArSGxPbkFyTzU5NkVsa1ZWK1Y1TWY2NDh4N01zZzk5YWppMUZOb3l5bmNDbkNZMUNyZ0NBPT0K";
    const SIG_APPIMAGE_210: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUeVJBVlQ4UWNxcWV0WWhUSEx5Qitodi8wUllhZER4V2JIQXBPV21RTWpTL3JNclo2QkVUODlTRGRwV3RqVWRWT1VPYVhGSFg4d3FwY1orVXVEeVI5aG5vY0djU3AzdVFrPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NDQzMjA3CWZpbGU6VHliYV8yLjEuMF9hbWQ2NC5BcHBJbWFnZQpXQUh6UE5XQVN0dkxvS05XQXJISlB5THMvQkpBWUJXUDlySGpZalBQNjFPd3ZGVjMzbjBVUTFnUEZPMWtxQS9ranIzUGtFTG9NaytvTFVVNnQwdDJEUT09Cg==";
    const SIG_DEB_220: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUeVJBVlQ4UWNxcVhpNmVVK2RoUVJFRkswR0NqUVR2R3NCc1czYVE1OEMrRkF2cm51ckRRVFdVbDU0SmVZaVNtWERiM1NvWEtPRjFWR1o5VUtHNmhLM09YblQ5bDREVWc4PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NDQzMjA3CWZpbGU6VHliYV8yLjIuMF9hbWQ2NC5kZWIKd1JEaDkyZzI4UG05bnRJSE5XSS9qWXdIaXUyb1N3bFBOZUVFOThyK2htS2tPYldKSVROUWFvQk9qeXUyNy9zK3o5NVFDMzE2TXpsVlMwWjlpSXQvQWc9PQo=";
    const BYTES: &[u8] = b"tyba fixture";

    #[test]
    fn applies_only_to_appimage_and_nsis_with_key_outside_dev() {
        let key = "chave";
        assert!(applies(Os::Linux, InstallKind::AppImage, true, false, key));
        assert!(applies(Os::Windows, InstallKind::Nsis, false, false, key));
        // AppImage sem o runtime dela (extraída): o plugin não acha o arquivo.
        assert!(!applies(
            Os::Linux,
            InstallKind::AppImage,
            false,
            false,
            key
        ));
        // .deb/.rpm/tar.gz, MSI, macOS: aviso.
        assert!(!applies(Os::Linux, InstallKind::Other, true, false, key));
        assert!(!applies(Os::Windows, InstallKind::Other, false, false, key));
        assert!(!applies(Os::Other, InstallKind::Other, false, false, key));
        assert!(!applies(Os::Other, InstallKind::Nsis, false, false, key));
        // O setup NSIS no Linux (cruzado) não vale; nem AppImage no Windows.
        assert!(!applies(Os::Linux, InstallKind::Nsis, true, false, key));
        assert!(!applies(
            Os::Windows,
            InstallKind::AppImage,
            true,
            false,
            key
        ));
    }

    #[test]
    fn dev_profile_and_missing_key_fail_closed() {
        assert!(!applies(
            Os::Linux,
            InstallKind::AppImage,
            true,
            true,
            "chave"
        ));
        assert!(!applies(
            Os::Windows,
            InstallKind::Nsis,
            false,
            true,
            "chave"
        ));
        assert!(!applies(Os::Linux, InstallKind::AppImage, true, false, ""));
        assert!(!applies(
            Os::Windows,
            InstallKind::Nsis,
            false,
            false,
            "  \n"
        ));
    }

    #[test]
    fn conf_ships_without_a_key_until_the_owner_adds_one() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        let updater = &conf["plugins"]["updater"];
        assert_eq!(
            updater["endpoints"][0],
            "https://github.com/tybadev/tyba-terminal/releases/latest/download/latest.json"
        );
        // A igualdade com `update-key.pub` (quando existir) é do bun test e
        // do `keycheck` da assinatura; aqui, só que o campo existe (o plugin
        // recusa subir sem ele).
        assert!(updater["pubkey"].is_string());
        assert!(conf["bundle"].get("createUpdaterArtifacts").is_none());
    }

    #[test]
    fn terminals_close_on_windows_and_stay_behind_on_linux() {
        assert_eq!(terminals_on_restart(Os::Windows), Terminals::Closed);
        assert_eq!(terminals_on_restart(Os::Linux), Terminals::NotRestored);
    }

    #[test]
    fn downloads_once_per_version() {
        let v = "2.2.0";
        assert!(should_download(&InstallState::None, v));
        let downloading = InstallState::Downloading { version: v.into() };
        assert!(!should_download(&downloading, v));
        let ready = InstallState::Ready {
            version: v.into(),
            terminals: Terminals::NotRestored,
        };
        assert!(!should_download(&ready, v));
        // Versão mais nova que a pronta: baixa a nova.
        assert!(should_download(&ready, "2.2.1"));
        // Falhou: tenta de novo no próximo check.
        let failed = InstallState::Error {
            version: v.into(),
            message: "rede".into(),
        };
        assert!(should_download(&failed, v));
    }

    #[test]
    fn state_serializes_as_the_front_reads_it() {
        let snap = Snapshot {
            seq: 3,
            state: InstallState::Ready {
                version: "2.2.0".into(),
                terminals: Terminals::Closed,
            },
        };
        assert_eq!(
            serde_json::to_value(&snap).unwrap(),
            serde_json::json!({"seq": 3, "state": "ready", "version": "2.2.0", "terminals": "closed"})
        );
        assert_eq!(
            serde_json::to_value(Snapshot::default()).unwrap(),
            serde_json::json!({"seq": 0, "state": "none"})
        );
    }

    #[test]
    fn signed_name_binds_version_and_platform() {
        assert!(signed_name_fits(
            "Tyba_2.2.0_amd64.AppImage",
            "2.2.0",
            Os::Linux
        ));
        assert!(signed_name_fits(
            "Tyba_2.2.0_x64-setup.exe",
            "2.2.0",
            Os::Windows
        ));
        assert!(!signed_name_fits(
            "Tyba_2.1.0_amd64.AppImage",
            "2.2.0",
            Os::Linux
        ));
        assert!(!signed_name_fits(
            "Tyba_2.2.0_amd64.deb",
            "2.2.0",
            Os::Linux
        ));
        assert!(!signed_name_fits(
            "Tyba_2.2.0_x64_en-US.msi",
            "2.2.0",
            Os::Windows
        ));
        assert!(!signed_name_fits(
            "Tyba_2.2.0_x64-setup.exe",
            "2.2.0",
            Os::Linux
        ));
        assert!(!signed_name_fits(
            "Tyba_2.2.0_amd64.AppImage",
            "2.2.0",
            Os::Other
        ));
        assert!(!signed_name_fits("", "2.2.0", Os::Linux));
    }

    #[test]
    fn verifies_the_signed_package_of_this_version() {
        assert_eq!(
            verify(BYTES, SIG_APPIMAGE_220, PUB, "2.2.0", Os::Linux),
            Ok(())
        );
        assert_eq!(
            verify(BYTES, SIG_SETUP_220, PUB, "2.2.0", Os::Windows),
            Ok(())
        );
    }

    #[test]
    fn refuses_tampered_bytes_and_foreign_keys() {
        assert!(verify(b"tyba fixturE", SIG_APPIMAGE_220, PUB, "2.2.0", Os::Linux).is_err());
        // A "chave" no lugar da assinatura e vice-versa: nunca passa.
        assert!(verify(BYTES, PUB, PUB, "2.2.0", Os::Linux).is_err());
        assert!(verify(
            BYTES,
            SIG_APPIMAGE_220,
            SIG_APPIMAGE_220,
            "2.2.0",
            Os::Linux
        )
        .is_err());
        assert!(verify(BYTES, "", PUB, "2.2.0", Os::Linux).is_err());
        assert!(verify(BYTES, SIG_APPIMAGE_220, "", "2.2.0", Os::Linux).is_err());
        assert!(verify(BYTES, "não é base64!", PUB, "2.2.0", Os::Linux).is_err());
    }

    #[test]
    fn refuses_a_valid_signature_of_another_version_or_package() {
        // Downgrade: assinatura legítima da 2.1.0 anunciada como 2.2.0.
        let err = verify(BYTES, SIG_APPIMAGE_210, PUB, "2.2.0", Os::Linux).unwrap_err();
        assert!(err.contains("Tyba_2.1.0_amd64.AppImage"), "{err}");
        // O .deb da mesma versão no lugar da AppImage.
        assert!(verify(BYTES, SIG_DEB_220, PUB, "2.2.0", Os::Linux).is_err());
        // O setup do Windows numa AppImage.
        assert!(verify(BYTES, SIG_SETUP_220, PUB, "2.2.0", Os::Linux).is_err());
    }

    #[test]
    fn cache_name_only_from_a_strict_version() {
        let dir = Path::new("/cache/update");
        assert_eq!(cache_file(dir, "2.2.0").unwrap(), dir.join("2.2.0.bin"));
        assert!(cache_file(dir, "../../x").is_err());
        assert!(cache_file(dir, "2.2.0-rc1").is_err());
    }

    #[test]
    fn store_cache_keeps_one_package() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("update");
        let old = cache_file(&dir, "2.1.9").unwrap();
        store_cache(&dir, &old, b"velho").unwrap();
        let new = cache_file(&dir, "2.2.0").unwrap();
        store_cache(&dir, &new, BYTES).unwrap();
        assert!(!old.exists());
        assert_eq!(std::fs::read(&new).unwrap(), BYTES);
        assert!(!new.with_extension("part").exists());
    }
}
