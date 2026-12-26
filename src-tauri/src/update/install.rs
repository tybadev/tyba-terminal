//! F2 do auto-update: baixa no fundo e instala só no clique (ADR
//! `2026-07-13-update-pede-confirmacao-nunca-silencioso`).
//!
//! Onde vale (decidido aqui, nunca no webview): setup NSIS no Windows e
//! AppImage no Linux, fora do perfil de dev e só com a chave pública no
//! `tauri.conf.json` (`plugins.updater.pubkey`). Fora disso — MSI, .deb,
//! .rpm, tar.gz, macOS, TYBA Dev ou chave vazia — fica o aviso de sempre.
//! Com `[experimental] update_packages` ligado, .deb e .rpm também valem
//! onde o passo com privilégio funciona ([`package::usable`]).
//!
//! O fluxo: o `update_check` de sempre acha versão nova e não dispensada → o
//! `latest.json` é consultado (no Windows pelo plugin; no Linux por aqui, sem
//! o `check()` do plugin, que faz `setenv` de `SSL_CERT_*`), o arquivo é
//! baixado uma vez por versão, com prazo e teto, para a pasta de cache e
//! conferido (assinatura + o nome assinado tem de ser o desta versão e desta
//! plataforma) → "pronta". Só o clique em "Reiniciar" lê o arquivo, confere
//! de novo e instala.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine;
use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

use super::package;
use super::parse_version;

pub const EVENT: &str = "update://install";
const CACHE_DIR: &str = "update";

/// Prazo da consulta ao `latest.json`.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Download parado (nenhum byte nesse tempo) vira erro e volta o aviso.
const DOWNLOAD_STALL: Duration = Duration::from_secs(60);
const DOWNLOAD_TOTAL: Duration = Duration::from_secs(30 * 60);
/// Teto do pacote, que vem todo para a memória (a AppImage e o setup têm
/// bem menos que isso).
const MAX_PACKAGE_BYTES: u64 = 400 * 1024 * 1024;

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
    /// .deb ou .rpm: instalado pelo gerenciador de pacotes, como root.
    Package(package::Kind),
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
        /// O clique em "Reiniciar" abre o pedido de senha do sistema
        /// ([`asks_admin_password`]).
        admin_password: bool,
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

/// `appimage_ok`: a AppImage conferida por [`checked_appimage`].
pub fn applies(os: Os, kind: InstallKind, appimage_ok: bool, is_dev: bool, pubkey: &str) -> bool {
    if is_dev || pubkey.trim().is_empty() {
        return false;
    }
    match (os, kind) {
        (Os::Linux, InstallKind::AppImage) => appimage_ok,
        (Os::Windows, InstallKind::Nsis) => true,
        _ => false,
    }
}

/// .deb e .rpm ([`package`]): só com a flag `[experimental] update_packages`
/// ligada e com o passo com privilégio valendo neste sistema e nesta execução
/// (`usable`, de [`package::usable`]). Sem um dos dois, o aviso de sempre.
pub fn applies_package(
    os: Os,
    kind: InstallKind,
    flag: bool,
    usable: bool,
    is_dev: bool,
    pubkey: &str,
) -> bool {
    if is_dev || pubkey.trim().is_empty() {
        return false;
    }
    matches!((os, kind), (Os::Linux, InstallKind::Package(_))) && flag && usable
}

/// A flag, pelo valor de
/// [`crate::config::schema::KEY_EXPERIMENTAL_UPDATE_PACKAGES`]. Só `"true"`
/// liga.
pub fn packages_flag(value: Option<&str>) -> bool {
    value == Some("true")
}

/// O arquivo que a instalação sobrescreve, só se o app roda mesmo de dentro
/// de uma AppImage: o executável sob a montagem dela (`APPDIR`, a pasta
/// `.mount_*` do runtime) e `APPIMAGE` um arquivo comum — não link —
/// terminado em `.AppImage`. Sem isso, um TYBA fora do runtime, aberto de um
/// shell que herdou o `APPIMAGE` de outro app, sobrescreveria esse arquivo.
/// A pasta dele também tem de aceitar escrita (ex.: não `/opt` do root nem
/// pendrive só de leitura); senão fica só o aviso, igual a .deb/.rpm.
pub fn checked_appimage(
    appimage: Option<&OsStr>,
    appdir: Option<&OsStr>,
    exe: &Path,
) -> Option<PathBuf> {
    let path = running_appimage(appimage, appdir, exe)?;
    dir_accepts_writes(path.parent()?).then_some(path)
}

/// A AppImage de onde este app roda, conferida como em [`checked_appimage`]
/// mas sem exigir pasta gravável: o executável sob a montagem dela (`APPDIR`,
/// a pasta `.mount_*` do runtime) e `APPIMAGE` um arquivo comum — não link —
/// terminado em `.AppImage`. Um `APPIMAGE` herdado de outro app não passa.
pub fn running_appimage(
    appimage: Option<&OsStr>,
    appdir: Option<&OsStr>,
    exe: &Path,
) -> Option<PathBuf> {
    let appdir = Path::new(appdir?);
    let mount = appdir.file_name()?.to_str()?;
    if !mount.starts_with(".mount_") || !exe.starts_with(appdir) {
        return None;
    }
    let path = PathBuf::from(appimage?);
    let named = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".AppImage"));
    if !path.is_absolute() || !named {
        return None;
    }
    let meta = std::fs::symlink_metadata(&path).ok()?;
    meta.file_type().is_file().then_some(path)
}

/// Confere de verdade: cria e apaga um arquivo de prova na pasta.
fn dir_accepts_writes(dir: &Path) -> bool {
    let probe = dir.join(".tyba-update-probe");
    let _ = std::fs::remove_file(&probe);
    let created = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    if created {
        let _ = std::fs::remove_file(&probe);
    }
    created
}

/// Instalar pede a senha de administrador: só o .deb e o .rpm, que passam
/// pelo `pkexec`. AppImage e setup do Windows trocam o app sem privilégio.
pub fn asks_admin_password(kind: InstallKind) -> bool {
    matches!(kind, InstallKind::Package(_))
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

/// A versão do `latest.json` tem de ser a mesma que a API do GitHub anunciou
/// (a do aviso): o pacote baixado é o da versão que o dono vê.
pub fn same_version(manifest: &str, notice: &str) -> Result<(), String> {
    match (parse_version(manifest), parse_version(notice)) {
        (Some(a), Some(b)) if a == b => Ok(()),
        _ => Err(format!(
            "o latest.json anuncia a versão {manifest}, e o GitHub, a {notice}"
        )),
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
    verify_named(bytes, signature_b64, pubkey_b64, version, |name| {
        signed_name_fits(name, version, os)
    })
}

/// O [`verify`] de .deb e .rpm: o nome assinado tem de ser exatamente o do
/// pacote deste tipo, versão e arquitetura ([`package::signed_name_fits`]).
pub fn verify_package(
    bytes: &[u8],
    signature_b64: &str,
    pubkey_b64: &str,
    version: &str,
    kind: package::Kind,
    arch: &str,
) -> Result<(), String> {
    verify_named(bytes, signature_b64, pubkey_b64, version, |name| {
        package::signed_name_fits(name, version, kind, arch)
    })
}

fn verify_named(
    bytes: &[u8],
    signature_b64: &str,
    pubkey_b64: &str,
    version: &str,
    fits: impl Fn(&str) -> bool,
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
    if !fits(name) {
        return Err(format!(
            "a assinatura é de \"{name}\", não do pacote da versão {version}"
        ));
    }
    Ok(())
}

/// O que o `latest.json` anuncia para esta plataforma.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub signature: String,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    #[serde(default)]
    platforms: HashMap<String, ManifestPlatform>,
}

#[derive(Deserialize)]
struct ManifestPlatform {
    url: String,
    signature: String,
}

/// A primeira das chaves de plataforma (na ordem do plugin) que o
/// `latest.json` traz.
pub fn pick_release(json: &str, keys: &[String]) -> Result<Release, String> {
    let manifest: Manifest =
        serde_json::from_str(json).map_err(|e| format!("latest.json inválido: {e}"))?;
    let platform = keys
        .iter()
        .find_map(|key| manifest.platforms.get(key))
        .ok_or_else(|| format!("o latest.json não traz {}", keys.join(" nem ")))?;
    Ok(Release {
        version: manifest.version,
        url: platform.url.clone(),
        signature: platform.signature.clone(),
    })
}

/// As chaves do `latest.json` para este tipo de instalação, em ordem. O
/// pacote só vale pela chave própria: `linux-{arch}` é a AppImage.
fn linux_platform_keys(kind: InstallKind, arch: &str) -> Vec<String> {
    match kind {
        InstallKind::Package(package) => vec![package::platform_key(package, arch)],
        _ => vec![format!("linux-{arch}-appimage"), format!("linux-{arch}")],
    }
}

/// Acrescenta o pedaço só se o total segue dentro do teto.
fn push_capped(body: &mut Vec<u8>, chunk: &[u8], max: u64) -> Result<(), String> {
    if (body.len() + chunk.len()) as u64 > max {
        return Err(format!("o download passou do teto de {max} bytes"));
    }
    body.extend_from_slice(chunk);
    Ok(())
}

/// O cliente do download: conexão, parada e total com prazo.
fn http_client(stall: Duration, total: Duration) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(format!("tyba/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(stall)
        .timeout(total)
}

/// Baixa tudo para a memória, recusando o que passar de `max` bytes (pelo
/// `Content-Length` antes de começar e pela contagem durante).
async fn download(client: &reqwest::Client, url: &str, max: u64) -> Result<Vec<u8>, String> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("download: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("download: HTTP {}", response.status()));
    }
    if response.content_length().is_some_and(|len| len > max) {
        return Err(format!("o download passou do teto de {max} bytes"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("download: {e}"))?
    {
        push_capped(&mut body, &chunk, max)?;
    }
    Ok(body)
}

/// Só a janela principal instala (não a de permissões nem outra qualquer).
pub fn is_main_window(label: &str) -> bool {
    label == "main"
}

/// O aviso quando o setup do Windows não abriu depois que o fim do app já
/// fechou os terminais: o TYBA reinicia na versão atual.
pub fn failed_setup_message(version: &str, error: &str) -> String {
    format!(
        "Não deu para abrir o instalador da versão {version} ({error}). Os terminais já tinham sido fechados; o TYBA vai reiniciar na versão atual."
    )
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
        Some(BundleType::Deb) => InstallKind::Package(package::Kind::Deb),
        Some(BundleType::Rpm) => InstallKind::Package(package::Kind::Rpm),
        _ => InstallKind::Other,
    }
}

fn updater_config<'a>(app: &'a AppHandle, key: &str) -> Option<&'a serde_json::Value> {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|u| u.get(key))
}

/// Onde a instalação no app vale: a chave e, no Linux, a AppImage conferida
/// ou o tipo de pacote.
struct Enabled {
    pubkey: String,
    appimage: Option<PathBuf>,
    package: Option<package::Kind>,
}

fn enabled(app: &AppHandle) -> Option<Enabled> {
    let pubkey = updater_config(app, "pubkey")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    let exe = std::env::current_exe().ok();
    let appimage_env = std::env::var_os("APPIMAGE");
    let appimage = exe.as_deref().and_then(|exe| {
        checked_appimage(
            appimage_env.as_deref(),
            std::env::var_os("APPDIR").as_deref(),
            exe,
        )
    });
    let os = current_os();
    let kind = current_kind();
    if applies(
        os,
        kind,
        appimage.is_some(),
        crate::profile::IS_DEV,
        &pubkey,
    ) {
        return Some(Enabled {
            pubkey,
            appimage,
            package: None,
        });
    }
    let InstallKind::Package(package) = kind else {
        return None;
    };
    let flag = app
        .state::<crate::AppState>()
        .config
        .get(crate::config::schema::KEY_EXPERIMENTAL_UPDATE_PACKAGES);
    applies_package(
        os,
        kind,
        packages_flag(flag.as_deref()),
        package::usable(
            package,
            package::on_disk,
            exe.and_then(|exe| exe.canonicalize().ok()).as_deref(),
            appimage_env.as_deref(),
            PACKAGE_UNAUTHORIZED.load(Ordering::SeqCst),
        ),
        crate::profile::IS_DEV,
        &pubkey,
    )
    .then_some(Enabled {
        pubkey,
        appimage: None,
        package: Some(package),
    })
}

/// A conferência do pacote de onde este app foi instalado: .deb e .rpm pelo
/// nome exato, o resto pelo [`verify`] de sempre.
fn verify_current(
    bytes: &[u8],
    signature: &str,
    pubkey: &str,
    version: &str,
) -> Result<(), String> {
    match current_kind() {
        InstallKind::Package(kind) => verify_package(
            bytes,
            signature,
            pubkey,
            version,
            kind,
            std::env::consts::ARCH,
        ),
        _ => verify(bytes, signature, pubkey, version, current_os()),
    }
}

/// O que o clique precisa para instalar: a assinatura anunciada e, no
/// Windows, o `Update` do plugin (que abre o setup).
struct Pending {
    signature: String,
    update: Option<Update>,
}

#[derive(Default)]
struct Slot {
    snapshot: Snapshot,
    /// Uma por download: o resultado de uma geração velha é descartado.
    generation: u64,
    pending: Option<Pending>,
}

static SLOT: parking_lot::Mutex<Option<Slot>> = parking_lot::Mutex::new(None);

/// O fim do app já rodou (Windows, antes de abrir o setup).
static SHUTDOWN_RAN: AtomicBool = AtomicBool::new(false);

/// Um clique em "Reiniciar" está instalando.
static INSTALLING: AtomicBool = AtomicBool::new(false);

/// O passo com privilégio do pacote saiu sem autorização (127 do `pkexec`:
/// não autorizado, sem agente do polkit ou erro dele). Até o app fechar, a
/// atualização por pacote não vale: fica o aviso de sempre, sem baixar de
/// novo nem voltar a "pronta" para um clique que não tem como dar certo.
static PACKAGE_UNAUTHORIZED: AtomicBool = AtomicBool::new(false);

/// Devolve o [`INSTALLING`] a `false` no fim do clique, mesmo em pânico.
struct InstallingGuard;

impl Drop for InstallingGuard {
    fn drop(&mut self) {
        INSTALLING.store(false, Ordering::SeqCst);
    }
}

/// Um clique em "Reiniciar" está em andamento (com pacote, pode ser o pedido
/// de senha aberto).
pub fn installing() -> bool {
    INSTALLING.load(Ordering::SeqCst)
}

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

/// Um download pronto e conferido. `bytes`: os que ainda não estão no cache.
struct Prepared {
    version: String,
    pending: Pending,
    bytes: Option<Vec<u8>>,
}

/// Começa uma geração nova se a versão não está baixando nem pronta.
fn claim(slot: &mut Slot, version: &str) -> Option<u64> {
    if !should_download(&slot.snapshot.state, version) {
        return None;
    }
    slot.generation += 1;
    slot.pending = None;
    set_state(
        slot,
        InstallState::Downloading {
            version: version.to_string(),
        },
    );
    Some(slot.generation)
}

/// Fecha o download da geração `generation`. De uma geração velha, nada muda
/// (nem o cache) e volta `false`. `store` grava os bytes novos no cache.
fn finish(
    slot: &mut Slot,
    generation: u64,
    notice_version: &str,
    outcome: Result<Prepared, String>,
    store: impl FnOnce(&str, &[u8]) -> Result<(), String>,
) -> bool {
    if slot.generation != generation {
        return false;
    }
    let outcome = outcome.and_then(|prepared| {
        if let Some(bytes) = &prepared.bytes {
            store(&prepared.version, bytes)?;
        }
        Ok(prepared)
    });
    match outcome {
        Ok(prepared) => {
            slot.pending = Some(prepared.pending);
            set_state(
                slot,
                InstallState::Ready {
                    version: prepared.version,
                    terminals: terminals_on_restart(current_os()),
                    admin_password: asks_admin_password(current_kind()),
                },
            );
        }
        Err(message) => {
            eprintln!("[update] baixar a versão {notice_version}: {message}");
            set_state(
                slot,
                InstallState::Error {
                    version: notice_version.to_string(),
                    message,
                },
            );
        }
    }
    true
}

/// Chamado pelo `update_check` com a versão nova não dispensada do aviso.
/// Fora de onde vale, não faz nada (fica o aviso). Uma vez por versão.
pub fn start(app: &AppHandle, notice_version: &str) {
    let Some(enabled) = enabled(app) else {
        return;
    };
    let Some(generation) = with_slot(|slot| claim(slot, notice_version)) else {
        return;
    };
    let app = app.clone();
    let notice_version = notice_version.to_string();
    tauri::async_runtime::spawn(async move {
        let outcome = prepare(&app, &enabled.pubkey, &notice_version).await;
        let current = with_slot(|slot| {
            finish(
                slot,
                generation,
                &notice_version,
                outcome,
                |version, bytes| {
                    let dir = cache_dir(&app)?;
                    store_cache(&dir, &cache_file(&dir, version)?, bytes)
                },
            )
        });
        if current {
            emit(&app);
        }
    });
}

/// Windows: o `check()` do plugin, com prazo. Só roda no Windows — no Linux
/// ele faz `setenv` de `SSL_CERT_FILE`/`SSL_CERT_DIR` com threads vivas, e
/// os filhos herdariam um caminho que nem existe em toda distro.
async fn plugin_check(app: &AppHandle) -> Result<Update, String> {
    let handle = app.clone();
    app.updater_builder()
        .timeout(CHECK_TIMEOUT)
        // O plugin sai com `process::exit` logo depois de abrir o setup, sem
        // `RunEvent::Exit` — o fim de sempre do app roda aqui.
        .on_before_exit(move || {
            SHUTDOWN_RAN.store(true, Ordering::SeqCst);
            crate::shutdown_for_exit(&handle);
            handle.cleanup_before_exit();
        })
        .build()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "o latest.json não traz versão mais nova".to_string())
}

/// Linux: o `latest.json` lido por aqui, com prazo e teto.
async fn fetch_release(app: &AppHandle) -> Result<Release, String> {
    let endpoint = updater_config(app, "endpoints")
        .and_then(|v| v.get(0))
        .and_then(|v| v.as_str())
        .ok_or("sem endpoint do updater")?;
    let client = http_client(CHECK_TIMEOUT, CHECK_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let body = download(&client, endpoint, super::MAX_BODY_BYTES as u64).await?;
    let text = String::from_utf8(body).map_err(|_| "latest.json não é texto".to_string())?;
    pick_release(
        &text,
        &linux_platform_keys(current_kind(), std::env::consts::ARCH),
    )
}

async fn prepare(app: &AppHandle, pubkey: &str, notice_version: &str) -> Result<Prepared, String> {
    let os = current_os();
    let (release, update) = if os == Os::Windows {
        let update = plugin_check(app).await?;
        let release = Release {
            version: update.version.clone(),
            url: update.download_url.to_string(),
            signature: update.signature.clone(),
        };
        (release, Some(update))
    } else {
        (fetch_release(app).await?, None)
    };
    same_version(&release.version, notice_version)?;
    let version = notice_version.to_string();
    let pending = Pending {
        signature: release.signature,
        update,
    };
    let file = cache_file(&cache_dir(app)?, &version)?;
    if let Ok(bytes) = std::fs::read(&file) {
        if verify_current(&bytes, &pending.signature, pubkey, &version).is_ok() {
            return Ok(Prepared {
                version,
                pending,
                bytes: None,
            });
        }
    }
    let client = http_client(DOWNLOAD_STALL, DOWNLOAD_TOTAL)
        .build()
        .map_err(|e| e.to_string())?;
    let bytes = download(&client, &release.url, MAX_PACKAGE_BYTES).await?;
    verify_current(&bytes, &pending.signature, pubkey, &version)?;
    Ok(Prepared {
        version,
        pending,
        bytes: Some(bytes),
    })
}

/// Troca a AppImage pelo pacote novo: escreve ao lado e renomeia por cima
/// (o runtime em execução segue com o arquivo antigo aberto), com as mesmas
/// permissões.
fn replace_appimage(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let permissions = std::fs::metadata(target)
        .map_err(|e| e.to_string())?
        .permissions();
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("AppImage sem nome")?;
    let part = target.with_file_name(format!(".{name}.tyba-update"));
    let _ = std::fs::remove_file(&part);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .and_then(|mut f| {
            std::io::Write::write_all(&mut f, bytes)?;
            f.sync_all()
        })
        .and_then(|_| std::fs::set_permissions(&part, permissions))
        .and_then(|_| std::fs::rename(&part, target));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&part);
        return Err(e.to_string());
    }
    // O rename já aconteceu: o fsync da pasta só o torna durável, e a falha
    // dele não desfaz a troca nem vira erro de instalação.
    if let Some(dir) = target.parent() {
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

/// O que o clique instala: a versão pronta, a assinatura anunciada e, no
/// Windows, o `Update` do plugin.
fn ready(slot: &Slot) -> Option<(String, String, Option<Update>)> {
    match (&slot.snapshot.state, &slot.pending) {
        (InstallState::Ready { version, .. }, Some(pending)) => Some((
            version.clone(),
            pending.signature.clone(),
            pending.update.clone(),
        )),
        _ => None,
    }
}

/// Fecha o clique na versão `version`: só o sucesso pede o reinício — a volta
/// diz se pede. A falha vira `Error` (o aviso de sempre volta, o app segue na
/// versão atual), com duas exceções: o pedido de senha cancelado é "agora
/// não" e deixa a versão pronta como estava; e se o estado mudou durante a
/// espera (outra versão, outro download), ele não é sobrescrito.
fn settle(slot: &mut Slot, version: &str, result: &Result<(), package::Failure>) -> bool {
    let failure = match result {
        Ok(()) => return true,
        Err(failure) => failure,
    };
    if failure.reason == package::Reason::Cancelled {
        return false;
    }
    let same =
        matches!(&slot.snapshot.state, InstallState::Ready { version: v, .. } if v == version);
    if same {
        slot.pending = None;
        set_state(
            slot,
            InstallState::Error {
                version: version.to_string(),
                message: failure.message.clone(),
            },
        );
    }
    false
}

/// O clique em "Reiniciar". Windows: o plugin abre o setup NSIS e sai (o
/// setup reabre o app). Linux: troca a AppImage — ou instala o .deb/.rpm
/// pelo `pkexec` ([`package`]) — e reinicia pelo caminho de saída de sempre
/// (`RunEvent::Exit`).
pub fn install_and_restart(app: &AppHandle) -> Result<(), String> {
    // Um clique por vez: com o `pkexec` esperando a senha, o segundo clique
    // abriria outro pedido (e outro `dpkg`) por cima do primeiro.
    if INSTALLING.swap(true, Ordering::SeqCst) {
        return Err("a instalação já está em andamento".to_string());
    }
    let guard = InstallingGuard;
    let (version, signature, update) =
        with_slot(|slot| ready(slot)).ok_or("nenhuma atualização pronta")?;
    let result = install(app, &version, &signature, update);
    if result
        .as_ref()
        .is_err_and(|failure| failure.reason == package::Reason::Unauthorized)
    {
        PACKAGE_UNAUTHORIZED.store(true, Ordering::SeqCst);
    }
    let restart = with_slot(|slot| settle(slot, &version, &result));
    drop(guard);
    if restart {
        app.request_restart();
    } else {
        emit(app);
    }
    result.map_err(|failure| failure.message)
}

#[cfg(target_os = "linux")]
fn install_package(kind: package::Kind, bytes: &[u8], file: &Path) -> Result<(), package::Failure> {
    package::install(kind, bytes, file, package::run_check, package::run)
}

#[cfg(not(target_os = "linux"))]
fn install_package(
    _kind: package::Kind,
    _bytes: &[u8],
    _file: &Path,
) -> Result<(), package::Failure> {
    Err("pacote .deb/.rpm só se instala no Linux".into())
}

fn install(
    app: &AppHandle,
    version: &str,
    signature: &str,
    update: Option<Update>,
) -> Result<(), package::Failure> {
    let enabled = enabled(app).ok_or("atualização pelo app desligada aqui")?;
    let file = cache_file(&cache_dir(app)?, version)?;
    let bytes = std::fs::read(&file).map_err(|e| e.to_string())?;
    verify_current(&bytes, signature, &enabled.pubkey, version)?;
    match update {
        // Windows: só volta daqui se falhou.
        Some(update) => {
            SHUTDOWN_RAN.store(false, Ordering::SeqCst);
            if let Err(e) = update.install(&bytes) {
                if SHUTDOWN_RAN.load(Ordering::SeqCst) {
                    restart_after_failed_setup(app, version, &e.to_string());
                }
                return Err(e.to_string().into());
            }
        }
        None => match enabled.package {
            Some(kind) => install_package(kind, &bytes, &file)?,
            None => {
                let target = enabled.appimage.ok_or("AppImage não conferida")?;
                replace_appimage(&target, &bytes)?;
            }
        },
    }
    Ok(())
}

/// Windows: o fim do app já fechou os terminais e o setup não abriu. Ficar
/// aberto sem terminais não serve: avisa e reinicia na versão atual.
fn restart_after_failed_setup(app: &AppHandle, version: &str, error: &str) -> ! {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    eprintln!("[update] o setup da versão {version} não abriu: {error}");
    app.dialog()
        .message(failed_setup_message(version, error))
        .title("Atualização")
        .kind(MessageDialogKind::Error)
        .blocking_show();
    app.restart()
}

/// Tira a versão pronta do estado — menos com um clique em andamento
/// (`installing`): o pacote pode estar a uma senha de ser instalado.
fn drop_ready(slot: &mut Slot, version: &str, installing: bool) -> bool {
    match &slot.snapshot.state {
        InstallState::Ready { version: v, .. } if v == version && !installing => {
            slot.pending = None;
            set_state(slot, InstallState::None);
            true
        }
        _ => false,
    }
}

/// O dono dispensou a versão: o pacote baixado sai do disco.
pub fn dismiss(app: &AppHandle, version: &str) {
    let dropped = with_slot(|slot| drop_ready(slot, version, installing()));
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
    fn packages_apply_only_with_the_flag_and_pkexec() {
        let key = "chave";
        let deb = InstallKind::Package(package::Kind::Deb);
        let rpm = InstallKind::Package(package::Kind::Rpm);
        assert!(applies_package(Os::Linux, deb, true, true, false, key));
        assert!(applies_package(Os::Linux, rpm, true, true, false, key));
        // Flag desligada (o padrão): como hoje, só o aviso.
        assert!(!applies_package(Os::Linux, deb, false, true, false, key));
        assert!(!applies_package(Os::Linux, rpm, false, true, false, key));
        // O passo com privilégio não vale aqui (`package::usable`).
        assert!(!applies_package(Os::Linux, deb, true, false, false, key));
        assert!(!applies_package(Os::Linux, rpm, true, false, false, key));
        // Dev e chave vazia falham fechado.
        assert!(!applies_package(Os::Linux, deb, true, true, true, key));
        assert!(!applies_package(Os::Linux, deb, true, true, false, " "));
        // Só pacote, e só no Linux.
        let appimage = InstallKind::AppImage;
        assert!(!applies_package(
            Os::Linux,
            appimage,
            true,
            true,
            false,
            key
        ));
        let other = InstallKind::Other;
        assert!(!applies_package(Os::Linux, other, true, true, false, key));
        assert!(!applies_package(Os::Windows, deb, true, true, false, key));
        assert!(!applies_package(Os::Other, rpm, true, true, false, key));
        // E o `applies` de sempre nunca vale para pacote.
        assert!(!applies(Os::Linux, deb, true, false, key));
        assert!(!applies(Os::Linux, rpm, true, false, key));
    }

    #[test]
    fn packages_flag_is_off_unless_true() {
        assert!(packages_flag(Some("true")));
        assert!(!packages_flag(None));
        assert!(!packages_flag(Some("false")));
        assert!(!packages_flag(Some("1")));
        assert!(!packages_flag(Some("")));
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
    fn only_a_package_install_asks_for_the_admin_password() {
        assert!(asks_admin_password(InstallKind::Package(
            package::Kind::Deb
        )));
        assert!(asks_admin_password(InstallKind::Package(
            package::Kind::Rpm
        )));
        assert!(!asks_admin_password(InstallKind::AppImage));
        assert!(!asks_admin_password(InstallKind::Nsis));
        assert!(!asks_admin_password(InstallKind::Other));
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
            admin_password: false,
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
                admin_password: false,
            },
        };
        assert_eq!(
            serde_json::to_value(&snap).unwrap(),
            serde_json::json!({"seq": 3, "state": "ready", "version": "2.2.0", "terminals": "closed", "admin_password": false})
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
    fn verifies_the_signed_deb_of_this_version_and_arch() {
        let deb = package::Kind::Deb;
        assert_eq!(
            verify_package(BYTES, SIG_DEB_220, PUB, "2.2.0", deb, "x86_64"),
            Ok(())
        );
        // Bytes trocados, outra versão anunciada, outra arquitetura.
        assert!(verify_package(b"tyba fixturE", SIG_DEB_220, PUB, "2.2.0", deb, "x86_64").is_err());
        assert!(verify_package(BYTES, SIG_DEB_220, PUB, "2.2.1", deb, "x86_64").is_err());
        assert!(verify_package(BYTES, SIG_DEB_220, PUB, "2.2.0", deb, "aarch64").is_err());
        // O .deb assinado não passa por .rpm, nem a AppImage por .deb.
        let rpm = package::Kind::Rpm;
        assert!(verify_package(BYTES, SIG_DEB_220, PUB, "2.2.0", rpm, "x86_64").is_err());
        let err = verify_package(BYTES, SIG_APPIMAGE_220, PUB, "2.2.0", deb, "x86_64").unwrap_err();
        assert!(err.contains("Tyba_2.2.0_amd64.AppImage"), "{err}");
        assert!(verify_package(BYTES, SIG_APPIMAGE_210, PUB, "2.2.0", deb, "x86_64").is_err());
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

    #[test]
    fn appimage_only_from_inside_its_mount() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("Tyba_2.1.0_amd64.AppImage");
        std::fs::write(&file, b"x").unwrap();
        let mount = Path::new("/tmp/.mount_TybaAb12");
        let exe = mount.join("usr/bin/tyba");
        let ok = checked_appimage(Some(file.as_os_str()), Some(mount.as_os_str()), &exe);
        assert_eq!(ok, Some(file.clone()));
        // Executável fora da montagem: um TYBA aberto de um shell que herdou
        // o `APPIMAGE`/`APPDIR` de outro app.
        assert_eq!(
            checked_appimage(
                Some(file.as_os_str()),
                Some(mount.as_os_str()),
                Path::new("/usr/bin/tyba")
            ),
            None
        );
        // Sem `APPDIR`, ou `APPDIR` que não é a montagem do runtime.
        assert_eq!(checked_appimage(Some(file.as_os_str()), None, &exe), None);
        let other = Path::new("/opt/tyba");
        assert_eq!(
            checked_appimage(
                Some(file.as_os_str()),
                Some(other.as_os_str()),
                &other.join("tyba")
            ),
            None
        );
        // Sem `APPIMAGE`, relativo, com outro nome, ou inexistente.
        assert_eq!(checked_appimage(None, Some(mount.as_os_str()), &exe), None);
        let relative = OsStr::new("Tyba_2.1.0_amd64.AppImage");
        assert_eq!(
            checked_appimage(Some(relative), Some(mount.as_os_str()), &exe),
            None
        );
        let bashrc = tmp.path().join(".bashrc");
        std::fs::write(&bashrc, b"x").unwrap();
        assert_eq!(
            checked_appimage(Some(bashrc.as_os_str()), Some(mount.as_os_str()), &exe),
            None
        );
        let missing = tmp.path().join("Outro.AppImage");
        assert_eq!(
            checked_appimage(Some(missing.as_os_str()), Some(mount.as_os_str()), &exe),
            None
        );
        // Uma pasta com o nome certo não é arquivo comum.
        let dir = tmp.path().join("Pasta.AppImage");
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(
            checked_appimage(Some(dir.as_os_str()), Some(mount.as_os_str()), &exe),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn appimage_symlink_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("alvo");
        std::fs::write(&target, b"x").unwrap();
        let link = tmp.path().join("Tyba.AppImage");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mount = Path::new("/tmp/.mount_TybaAb12");
        assert_eq!(
            checked_appimage(
                Some(link.as_os_str()),
                Some(mount.as_os_str()),
                &mount.join("tyba")
            ),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn appimage_in_read_only_dir_is_refused() {
        // SAFETY: geteuid não tem pré-condição nem falha.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("pulado: root escreve em pasta sem permissão");
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("opt");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("Tyba_2.1.0_amd64.AppImage");
        std::fs::write(&file, b"x").unwrap();
        let mount = Path::new("/tmp/.mount_TybaAb12");
        let exe = mount.join("usr/bin/tyba");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let got = checked_appimage(Some(file.as_os_str()), Some(mount.as_os_str()), &exe);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(got, None);
        // A mesma pasta, com escrita de volta, vale; e a prova não fica.
        assert_eq!(
            checked_appimage(Some(file.as_os_str()), Some(mount.as_os_str()), &exe),
            Some(file.clone())
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn replace_appimage_swaps_bytes_and_keeps_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("Tyba_2.1.0_amd64.AppImage");
        std::fs::write(&file, b"velho").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        replace_appimage(&file, BYTES).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), BYTES);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        // Nada fica para trás na pasta.
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn manifest_and_api_must_announce_the_same_version() {
        assert_eq!(same_version("2.2.0", "2.2.0"), Ok(()));
        assert_eq!(same_version("v2.2.0", "2.2.0"), Ok(()));
        let err = same_version("2.2.1", "2.2.0").unwrap_err();
        assert!(err.contains("2.2.1") && err.contains("2.2.0"), "{err}");
        assert!(same_version("2.1.0", "2.2.0").is_err());
        assert!(same_version("lixo", "2.2.0").is_err());
        assert!(same_version("2.2.0-rc1", "2.2.0").is_err());
    }

    #[test]
    fn picks_the_platform_in_the_plugin_order() {
        let keys = vec![
            "linux-x86_64-appimage".to_string(),
            "linux-x86_64".to_string(),
        ];
        let json = r#"{"version":"2.2.0","platforms":{
            "linux-x86_64":{"url":"https://example.test/a.AppImage","signature":"sig-a"},
            "windows-x86_64":{"url":"https://example.test/b.exe","signature":"sig-b"}}}"#;
        assert_eq!(
            pick_release(json, &keys).unwrap(),
            Release {
                version: "2.2.0".into(),
                url: "https://example.test/a.AppImage".into(),
                signature: "sig-a".into(),
            }
        );
        let specific = r#"{"version":"2.2.0","platforms":{
            "linux-x86_64":{"url":"https://example.test/a","signature":"a"},
            "linux-x86_64-appimage":{"url":"https://example.test/b","signature":"b"}}}"#;
        assert_eq!(pick_release(specific, &keys).unwrap().signature, "b");
        assert!(pick_release(r#"{"version":"2.2.0","platforms":{}}"#, &keys).is_err());
        assert!(pick_release("<html>", &keys).is_err());
    }

    fn prepared(version: &str) -> Prepared {
        Prepared {
            version: version.into(),
            pending: Pending {
                signature: format!("sig-{version}"),
                update: None,
            },
            bytes: Some(version.as_bytes().to_vec()),
        }
    }

    #[test]
    fn an_old_generation_never_overwrites_a_newer_download() {
        let mut slot = Slot::default();
        let old = claim(&mut slot, "2.2.0").unwrap();
        // Mesma versão baixando: não começa outra.
        assert_eq!(claim(&mut slot, "2.2.0"), None);
        let new = claim(&mut slot, "2.2.1").unwrap();
        assert!(new > old);
        let mut stored = Vec::new();
        assert!(finish(
            &mut slot,
            new,
            "2.2.1",
            Ok(prepared("2.2.1")),
            |v, _| {
                stored.push(v.to_string());
                Ok(())
            }
        ));
        let ready = slot.snapshot.clone();
        // O download velho e lento termina depois: descartado, cache intacto.
        assert!(!finish(
            &mut slot,
            old,
            "2.2.0",
            Ok(prepared("2.2.0")),
            |v, _| {
                stored.push(v.to_string());
                Ok(())
            }
        ));
        assert!(!finish(
            &mut slot,
            old,
            "2.2.0",
            Err("rede".into()),
            |_, _| Ok(())
        ));
        assert_eq!(stored, vec!["2.2.1".to_string()]);
        assert_eq!(slot.snapshot, ready);
        assert!(matches!(
            &slot.snapshot.state,
            InstallState::Ready { version, .. } if version == "2.2.1"
        ));
        assert_eq!(slot.pending.as_ref().unwrap().signature, "sig-2.2.1");
    }

    #[test]
    fn a_failed_store_turns_into_an_error() {
        let mut slot = Slot::default();
        let generation = claim(&mut slot, "2.2.0").unwrap();
        assert!(finish(
            &mut slot,
            generation,
            "2.2.0",
            Ok(prepared("2.2.0")),
            |_, _| { Err("disco cheio".into()) }
        ));
        assert!(matches!(
            &slot.snapshot.state,
            InstallState::Error { version, message } if version == "2.2.0" && message == "disco cheio"
        ));
        assert!(slot.pending.is_none());
    }

    #[test]
    fn packages_use_only_their_own_manifest_key() {
        let deb = InstallKind::Package(package::Kind::Deb);
        let rpm = InstallKind::Package(package::Kind::Rpm);
        assert_eq!(linux_platform_keys(deb, "x86_64"), ["linux-x86_64-deb"]);
        assert_eq!(linux_platform_keys(rpm, "x86_64"), ["linux-x86_64-rpm"]);
        assert_eq!(
            linux_platform_keys(InstallKind::AppImage, "x86_64"),
            ["linux-x86_64-appimage", "linux-x86_64"]
        );
        // Manifesto só com a AppImage (o de hoje): o pacote não cai nela.
        let today = r#"{"version":"2.2.0","platforms":{
            "linux-x86_64":{"url":"https://example.test/a.AppImage","signature":"sig-a"}}}"#;
        assert!(pick_release(today, &linux_platform_keys(deb, "x86_64")).is_err());
        let both = r#"{"version":"2.2.0","platforms":{
            "linux-x86_64":{"url":"https://example.test/a.AppImage","signature":"sig-a"},
            "linux-x86_64-deb":{"url":"https://example.test/a.deb","signature":"sig-d"},
            "linux-x86_64-rpm":{"url":"https://example.test/a.rpm","signature":"sig-r"}}}"#;
        let picked = pick_release(both, &linux_platform_keys(deb, "x86_64")).unwrap();
        assert_eq!(picked.signature, "sig-d");
        let picked = pick_release(both, &linux_platform_keys(rpm, "x86_64")).unwrap();
        assert_eq!(picked.signature, "sig-r");
    }

    /// O `package::install` com a checagem do .deb passando.
    fn package_install(
        kind: package::Kind,
        run: impl FnOnce(&package::Command, &[u8]) -> Result<Option<i32>, String>,
    ) -> Result<(), package::Failure> {
        let cache = Path::new("/cache/update/2.2.0.bin");
        package::install(kind, BYTES, cache, |_| Ok(Some(0)), run)
    }

    fn ready_slot(version: &str) -> Slot {
        let mut slot = Slot::default();
        let generation = claim(&mut slot, version).unwrap();
        assert!(finish(
            &mut slot,
            generation,
            version,
            Ok(prepared(version)),
            |_, _| Ok(())
        ));
        slot
    }

    #[test]
    fn a_failed_package_install_is_an_error_and_never_restarts() {
        // O instalador falhou; morto por sinal; o executor nem subiu; o
        // `pkexec` saiu sem autorização.
        for failing in [
            Ok(Some(66)),
            Ok(Some(68)),
            Ok(Some(127)),
            Ok(None),
            Err("pkexec: sumiu".to_string()),
        ] {
            let mut slot = ready_slot("2.2.0");
            let result = package_install(package::Kind::Rpm, |_, _| failing);
            assert!(!settle(&mut slot, "2.2.0", &result));
            assert!(matches!(
                &slot.snapshot.state,
                InstallState::Error { version, .. } if version == "2.2.0"
            ));
            assert!(slot.pending.is_none());
        }
        // A checagem do .deb negou antes do pedido de senha: erro também.
        let mut slot = ready_slot("2.2.0");
        let cache = Path::new("/cache/update/2.2.0.bin");
        let refused = package::install(
            package::Kind::Deb,
            BYTES,
            cache,
            |_| Ok(Some(68)),
            |_, _| Ok(Some(0)),
        );
        assert!(!settle(&mut slot, "2.2.0", &refused));
        assert!(matches!(
            &slot.snapshot.state,
            InstallState::Error { message, .. } if message.contains("gerenciador de pacotes")
        ));
        // O erro deixa o próximo check tentar de novo (o aviso volta antes).
        assert!(should_download(&slot_error_state(), "2.2.0"));
    }

    fn slot_error_state() -> InstallState {
        let mut slot = ready_slot("2.2.0");
        settle(&mut slot, "2.2.0", &Err("falhou".into()));
        slot.snapshot.state
    }

    #[test]
    fn a_cancelled_password_prompt_keeps_the_version_ready() {
        let mut slot = ready_slot("2.2.0");
        let before = slot.snapshot.clone();
        // O pkexec cancelado: o executor devolve 126.
        let result = package_install(package::Kind::Deb, |_, _| Ok(Some(126)));
        assert!(result.is_err());
        // Não reinicia, e o estado nem muda: "Reiniciar" segue valendo.
        assert!(!settle(&mut slot, "2.2.0", &result));
        assert_eq!(slot.snapshot, before);
        assert_eq!(slot.pending.as_ref().unwrap().signature, "sig-2.2.0");
        assert!(ready(&slot).is_some());
    }

    #[test]
    fn a_failure_never_overwrites_a_state_that_changed_meanwhile() {
        let failed: Result<(), package::Failure> = Err("falhou".into());
        // Outra versão ficou pronta durante a espera pela senha.
        let mut slot = ready_slot("2.2.0");
        let generation = claim(&mut slot, "2.2.1").unwrap();
        let downloading = slot.snapshot.clone();
        assert!(!settle(&mut slot, "2.2.0", &failed));
        assert_eq!(slot.snapshot, downloading);
        assert!(finish(
            &mut slot,
            generation,
            "2.2.1",
            Ok(prepared("2.2.1")),
            |_, _| Ok(())
        ));
        let newer = slot.snapshot.clone();
        assert!(!settle(&mut slot, "2.2.0", &failed));
        assert_eq!(slot.snapshot, newer);
        assert_eq!(slot.pending.as_ref().unwrap().signature, "sig-2.2.1");
        // Estado vazio: nada de `Error` sem versão.
        let mut slot = Slot::default();
        assert!(!settle(&mut slot, "2.2.0", &failed));
        assert_eq!(slot.snapshot, Snapshot::default());
    }

    #[test]
    fn dismiss_waits_for_a_click_in_progress() {
        let mut slot = ready_slot("2.2.0");
        let before = slot.snapshot.clone();
        // Com o pedido de senha aberto, dispensar não tira a versão.
        assert!(!drop_ready(&mut slot, "2.2.0", true));
        assert_eq!(slot.snapshot, before);
        assert!(slot.pending.is_some());
        // Outra versão: nada.
        assert!(!drop_ready(&mut slot, "2.2.1", false));
        assert_eq!(slot.snapshot, before);
        // Sem clique em andamento, sai.
        assert!(drop_ready(&mut slot, "2.2.0", false));
        assert_eq!(slot.snapshot.state, InstallState::None);
        assert!(slot.pending.is_none());
    }

    #[test]
    fn the_installing_mark_is_released_on_drop() {
        // Nenhum outro teste lê o `INSTALLING`: quem o liga é só o
        // `install_and_restart`, que precisa do app.
        let _ = std::panic::catch_unwind(|| {
            INSTALLING.store(true, Ordering::SeqCst);
            let _guard = InstallingGuard;
            panic!("instalação em pânico");
        });
        assert!(!installing());
    }

    #[test]
    fn only_a_successful_install_asks_for_the_restart() {
        let mut slot = ready_slot("2.2.0");
        let before = slot.snapshot.clone();
        let result = package_install(package::Kind::Deb, |_, _| Ok(Some(0)));
        assert!(settle(&mut slot, "2.2.0", &result));
        assert_eq!(slot.snapshot, before);
    }

    #[test]
    fn download_is_capped() {
        let mut body = Vec::new();
        push_capped(&mut body, b"12345", 8).unwrap();
        push_capped(&mut body, b"678", 8).unwrap();
        assert!(push_capped(&mut body, b"9", 8).is_err());
        assert_eq!(body, b"12345678");
    }

    /// Um servidor HTTP de um pedido só, em 127.0.0.1, que responde `head` +
    /// `body` e depois fica parado (`hold`) sem fechar.
    fn serve_once(head: &'static str, body: &'static [u8], hold: Duration) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
                std::thread::sleep(hold);
            }
        });
        format!("http://{addr}/pacote")
    }

    fn test_client(stall: Duration) -> reqwest::Client {
        http_client(stall, Duration::from_secs(10))
            .no_proxy()
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn download_reads_a_small_package() {
        let url = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\n",
            b"tyba fixture",
            Duration::ZERO,
        );
        let bytes = download(&test_client(Duration::from_secs(5)), &url, 100)
            .await
            .unwrap();
        assert_eq!(bytes, BYTES);
    }

    #[tokio::test]
    async fn download_refuses_an_announced_size_over_the_cap() {
        let url = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\n",
            b"tyba fixture",
            Duration::ZERO,
        );
        let err = download(&test_client(Duration::from_secs(5)), &url, 8)
            .await
            .unwrap_err();
        assert!(err.contains("teto"), "{err}");
    }

    #[tokio::test]
    async fn download_refuses_an_unannounced_body_over_the_cap() {
        let url = serve_once(
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n",
            b"tyba fixture",
            Duration::ZERO,
        );
        let err = download(&test_client(Duration::from_secs(5)), &url, 8)
            .await
            .unwrap_err();
        assert!(err.contains("teto"), "{err}");
    }

    #[tokio::test]
    async fn a_stalled_download_turns_into_an_error() {
        // Promete 100 bytes, manda 12 e para.
        let url = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n",
            b"tyba fixture",
            Duration::from_secs(5),
        );
        let started = std::time::Instant::now();
        let result = download(&test_client(Duration::from_millis(300)), &url, 1000).await;
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn only_the_main_window_installs() {
        assert!(is_main_window("main"));
        assert!(!is_main_window("permission-helper"));
        assert!(!is_main_window("settings"));
        assert!(!is_main_window(""));
    }

    #[test]
    fn failed_setup_says_the_terminals_were_closed() {
        let message = failed_setup_message("2.2.0", "acesso negado");
        assert!(message.contains("2.2.0"));
        assert!(message.contains("acesso negado"));
        assert!(message.contains("terminais já tinham sido fechados"));
        assert!(message.contains("reiniciar"));
    }
}
