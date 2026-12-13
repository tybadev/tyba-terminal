//! Tailscale embutido, bloco T3: a chave do aparelho.
//!
//! Cada instalação do TYBA tem uma chave X25519 estática própria, gerada uma
//! vez, usada como `s` do Noise ([`super::noise`]). O pareamento (T4) fixa a
//! chave pública do outro aparelho; a privada nunca sai desta máquina.
//!
//! Onde fica:
//! - **macOS:** Keychain de login (item genérico, serviço [`KEYCHAIN_SERVICE`]),
//!   como o valor secreto do Orbit (`orbit::secret`).
//! - **Linux:** arquivo `0600` em `<base>/tailnet/identity/device.key`, numa
//!   pasta `0700` conferida como a pasta do nó (`statedir`: `openat` com
//!   `O_NOFOLLOW` componente a componente, dono e modo). O Secret Service fica
//!   para depois (exige sessão D-Bus e um cofre destrancado, que servidor sem
//!   tela não tem).
//! - **Windows:** `unsupported` (o tailnet está fora do primeiro corte; DPAPI
//!   quando entrar).
//!
//! Cuidados: a privada vive num `Box<Zeroizing<_>>` (zerada ao soltar e no
//! heap, para mover o [`DeviceKey`] não deixar cópia na pilha), é gerada e
//! lida direto ali, e a pública sai dela pelo `curve25519-dalek` com o escalar
//! em [`Zeroizing`]. [`DeviceKey`] não é `Clone` nem `Display` e o `Debug`
//! redige. Cópias que sobram sem zerar (limite registrado):
//! - **`snow` 0.10:** o estado do handshake guarda a privada e as chaves de
//!   sessão sem zerar; duram o tempo de cada handshake/conexão e voltam ao
//!   alocador ao fim dela.
//! - **Derivação da pública:** os `[u8; 32]` passados por valor dentro do
//!   `curve25519-dalek` (`clamp_integer`) ficam na pilha até serem
//!   sobrescritos, uma vez por carga da chave.
//! - **Keychain (macOS):** o `CFData` que o `security-framework` cria para
//!   gravar (uma vez, na criação) e o que o Keychain devolve a cada leitura
//!   são soltos pelo CoreFoundation sem zerar; e o `securityd` tem as dele.

use std::fmt;

use zeroize::Zeroizing;

/// Tamanho da chave X25519, pública e privada.
pub const KEY_LEN: usize = 32;

/// Uma chave pública X25519 (a do aparelho, ou a fixada de um par). Pública:
/// pode ir a log e a tela, em hex.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey(pub [u8; KEY_LEN]);

impl PublicKey {
    pub fn from_slice(b: &[u8]) -> Option<PublicKey> {
        b.try_into().ok().map(PublicKey)
    }

    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }

    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({})", self.to_hex())
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// A chave do aparelho. Sem `Clone` (nenhuma cópia a mais da privada) e sem
/// `Display`; o `Debug` mostra só a pública.
pub struct DeviceKey {
    secret: Box<Zeroizing<[u8; KEY_LEN]>>,
    public: PublicKey,
}

impl fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceKey")
            .field("public", &self.public)
            .field("secret", &"<redacted>")
            .finish()
    }
}

impl DeviceKey {
    /// Uma chave nova, do RNG do sistema (o do `snow`: `getrandom`), sorteada
    /// direto no lugar onde vai viver.
    pub fn generate() -> Result<DeviceKey, String> {
        use snow::resolvers::{CryptoResolver, DefaultResolver};
        let mut rng = DefaultResolver.resolve_rng().ok_or("rng")?;
        let mut secret = Box::new(Zeroizing::new([0u8; KEY_LEN]));
        rng.try_fill_bytes(secret.as_mut_slice())
            .map_err(|_| "rng".to_string())?;
        Ok(DeviceKey::with_secret(secret))
    }

    /// A pública sai da privada (`X25519(k, 9)`), nunca do disco: um arquivo
    /// adulterado não consegue casar uma privada com outra pública. Copia a
    /// privada; quem chama zera a sua (ex.: num [`Zeroizing`]).
    pub fn from_secret(secret: &[u8; KEY_LEN]) -> DeviceKey {
        let mut boxed = Box::new(Zeroizing::new([0u8; KEY_LEN]));
        boxed.copy_from_slice(secret);
        DeviceKey::with_secret(boxed)
    }

    fn with_secret(secret: Box<Zeroizing<[u8; KEY_LEN]>>) -> DeviceKey {
        use curve25519_dalek::montgomery::MontgomeryPoint;
        use curve25519_dalek::scalar::{clamp_integer, Scalar};
        // [k]B = [k mod l]B, porque a base tem ordem l: o escalar reduzido dá a
        // mesma pública que o X25519 com o inteiro "clamped".
        let scalar = Zeroizing::new(Scalar::from_bytes_mod_order(clamp_integer(**secret)));
        let public = PublicKey(MontgomeryPoint::mul_base(&scalar).to_bytes());
        DeviceKey { secret, public }
    }

    pub fn public(&self) -> PublicKey {
        self.public
    }

    pub(super) fn secret(&self) -> &[u8; KEY_LEN] {
        &self.secret
    }
}

/// Onde a chave do aparelho vive.
pub trait KeyStore: Send + Sync {
    /// `None` se ainda não existe; erro se existe mas não serve (corrompida,
    /// permissão errada, link).
    fn load(&self) -> Result<Option<DeviceKey>, String>;
    /// Grava sem sobrescrever: se outra instância gravou antes, `Err("exists")`.
    fn create(&self, key: &DeviceKey) -> Result<(), String>;
}

/// A chave do aparelho: a guardada, ou uma nova gravada agora. Se duas
/// instâncias criam ao mesmo tempo, vale a que gravou primeiro.
pub fn load_or_create(store: &dyn KeyStore) -> Result<DeviceKey, String> {
    if let Some(k) = store.load()? {
        return Ok(k);
    }
    let key = DeviceKey::generate()?;
    match store.create(&key) {
        Ok(()) => Ok(key),
        Err(e) if e == "exists" => store.load()?.ok_or_else(|| "key_store".to_string()),
        Err(e) => Err(e),
    }
}

/// O cofre padrão deste sistema (ver o topo do módulo).
pub fn default_store(base: &std::path::Path) -> Box<dyn KeyStore> {
    #[cfg(target_os = "macos")]
    {
        let _ = base;
        Box::new(Keychain)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Box::new(FileStore::new(base))
    }
    #[cfg(not(unix))]
    {
        let _ = base;
        Box::new(Unsupported)
    }
}

/// Keychain de login do macOS.
#[cfg(target_os = "macos")]
pub struct Keychain;

#[cfg(target_os = "macos")]
pub const KEYCHAIN_SERVICE: &str = "dev.tyba.app.tailnet-device";
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "device-key-v1";

#[cfg(target_os = "macos")]
impl KeyStore for Keychain {
    fn load(&self) -> Result<Option<DeviceKey>, String> {
        use security_framework::passwords::get_generic_password;
        const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
        match get_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT) {
            Ok(bytes) => {
                let bytes = Zeroizing::new(bytes);
                let secret: &[u8; KEY_LEN] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| "key_corrupt".to_string())?;
                Ok(Some(DeviceKey::from_secret(secret)))
            }
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(format!("keychain:{}", e.code())),
        }
    }

    // `set_generic_password` atualiza se já existe: confere antes. A corrida
    // entre duas instâncias criando ao mesmo tempo (a segunda sobrescreve)
    // fica registrada; a trava do nó (`statedir`) já impede dois nós.
    fn create(&self, key: &DeviceKey) -> Result<(), String> {
        if self.load()?.is_some() {
            return Err("exists".into());
        }
        security_framework::passwords::set_generic_password(
            KEYCHAIN_SERVICE,
            KEYCHAIN_ACCOUNT,
            key.secret(),
        )
        .map_err(|e| format!("keychain:{}", e.code()))
    }
}

#[cfg(not(unix))]
pub struct Unsupported;

#[cfg(not(unix))]
impl KeyStore for Unsupported {
    fn load(&self) -> Result<Option<DeviceKey>, String> {
        Err("unsupported".into())
    }
    fn create(&self, _key: &DeviceKey) -> Result<(), String> {
        Err("unsupported".into())
    }
}

#[cfg(unix)]
pub use file::FileStore;

#[cfg(unix)]
mod file {
    use std::io::{Read, Write};
    use std::path::{Path, PathBuf};

    use rustix::fs::{self as rfs, AtFlags, Mode, OFlags};
    use zeroize::Zeroizing;

    use super::{DeviceKey, KeyStore, KEY_LEN};

    /// Abaixo da base privada do app.
    const DIR: [&str; 2] = ["tailnet", "identity"];
    pub const FILE: &str = "device.key";
    /// Cabeçalho do formato (versão 1): 8 bytes, depois a privada crua.
    const MAGIC: &[u8; 8] = b"TYBADK1\n";
    const SIZE: usize = MAGIC.len() + KEY_LEN;

    /// Arquivo `0600` numa pasta `0700` (Linux; no macOS só nos testes).
    pub struct FileStore {
        base: PathBuf,
    }

    impl FileStore {
        pub fn new(base: &Path) -> FileStore {
            FileStore {
                base: base.to_path_buf(),
            }
        }
    }

    fn me() -> u32 {
        // SAFETY: geteuid não tem pré-condição nem falha.
        unsafe { libc::geteuid() }
    }

    impl KeyStore for FileStore {
        fn load(&self) -> Result<Option<DeviceKey>, String> {
            let dir = super::super::statedir::private_dir(&self.base, &DIR)?;
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let fd = match rfs::openat(&dir, FILE, flags, Mode::empty()) {
                Ok(fd) => fd,
                Err(rustix::io::Errno::NOENT) => return Ok(None),
                // ELOOP: o arquivo é um link.
                Err(_) => return Err("key_file".into()),
            };
            let st = rfs::fstat(&fd).map_err(|_| "key_file".to_string())?;
            #[allow(clippy::unnecessary_cast)]
            let regular = (st.st_mode as u32) & (libc::S_IFMT as u32) == libc::S_IFREG as u32;
            if !regular || st.st_uid != me() || (st.st_mode as u32) & 0o7777 != 0o600 {
                return Err("key_file".into());
            }
            if st.st_size as u64 != SIZE as u64 {
                return Err("key_corrupt".into());
            }
            let mut buf = Zeroizing::new([0u8; SIZE]);
            std::fs::File::from(fd)
                .read_exact(buf.as_mut_slice())
                .map_err(|_| "key_file".to_string())?;
            if &buf[..MAGIC.len()] != MAGIC {
                return Err("key_corrupt".into());
            }
            let secret: &[u8; KEY_LEN] = buf[MAGIC.len()..].try_into().expect("tamanho fixo");
            Ok(Some(DeviceKey::from_secret(secret)))
        }

        /// Grava num temporário único (`O_EXCL`, `0600`, `fsync`) e publica
        /// com `linkat`, que não sobrescreve: nunca sobra arquivo pela metade
        /// com o nome final, e duas instâncias não trocam a chave uma da outra.
        fn create(&self, key: &DeviceKey) -> Result<(), String> {
            let dir = super::super::statedir::private_dir(&self.base, &DIR)?;
            let tmp = format!(
                ".{FILE}.{}.{}.tmp",
                std::process::id(),
                uuid::Uuid::new_v4().simple()
            );
            let flags =
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let fd = rfs::openat(&dir, tmp.as_str(), flags, Mode::from_raw_mode(0o600))
                .map_err(|_| "key_file".to_string())?;
            let result = (|| {
                // O umask pode tirar bits; o modo final é exatamente 0600.
                rfs::fchmod(&fd, Mode::from_raw_mode(0o600)).map_err(|_| "key_file")?;
                let mut buf = Zeroizing::new([0u8; SIZE]);
                buf[..MAGIC.len()].copy_from_slice(MAGIC);
                buf[MAGIC.len()..].copy_from_slice(key.secret());
                let mut f = std::fs::File::from(fd);
                f.write_all(buf.as_slice()).map_err(|_| "key_file")?;
                f.sync_all().map_err(|_| "key_file")?;
                match rfs::linkat(&dir, tmp.as_str(), &dir, FILE, AtFlags::empty()) {
                    Ok(()) => Ok(()),
                    Err(rustix::io::Errno::EXIST) => Err("exists"),
                    Err(_) => Err("key_file"),
                }
            })();
            let _ = rfs::unlinkat(&dir, tmp.as_str(), AtFlags::empty());
            let _ = rfs::fsync(&dir);
            result.map_err(str::to_string)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixture sintética: bytes fixos, não é chave de ninguém.
    fn fixed() -> DeviceKey {
        DeviceKey::from_secret(&[7u8; KEY_LEN])
    }

    fn unhex(s: &str) -> [u8; KEY_LEN] {
        let mut out = [0u8; KEY_LEN];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
        }
        out
    }

    #[test]
    fn public_matches_rfc7748_and_snow() {
        // RFC 7748 §6.1, a chave da Alice (vetor público do RFC).
        let k = DeviceKey::from_secret(&unhex(
            "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a",
        ));
        assert_eq!(
            k.public().to_hex(),
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
        );
        // E a mesma que o `snow` deriva, para chaves sorteadas.
        use snow::params::DHChoice;
        use snow::resolvers::{CryptoResolver, DefaultResolver};
        for _ in 0..8 {
            let k = DeviceKey::generate().unwrap();
            let mut dh = DefaultResolver.resolve_dh(&DHChoice::Curve25519).unwrap();
            dh.set(k.secret());
            assert_eq!(dh.pubkey(), k.public().as_bytes());
        }
    }

    #[test]
    fn public_comes_from_secret_and_is_stable() {
        let a = fixed();
        let b = fixed();
        assert_eq!(a.public(), b.public());
        assert_ne!(a.public().0, [7u8; KEY_LEN]);
        let g1 = DeviceKey::generate().unwrap();
        let g2 = DeviceKey::generate().unwrap();
        assert_ne!(g1.public(), g2.public());
    }

    #[test]
    fn secret_never_shows_in_debug() {
        let k = DeviceKey::generate().unwrap();
        let dbg = format!("{k:?} {k:#?}");
        let hex: String = k.secret().iter().map(|b| format!("{b:02x}")).collect();
        let upper = hex.to_uppercase();
        let raw = format!("{:?}", k.secret());
        assert!(!dbg.contains(&hex) && !dbg.contains(&upper) && !dbg.contains(&raw));
        assert!(dbg.contains("<redacted>"));
        assert!(dbg.contains(&k.public().to_hex()));
        // A fixa também (o teste acima podia passar por sorte de formatação).
        let f = fixed();
        let dbg = format!("{f:?}");
        assert!(!dbg.contains("07070707") && !dbg.contains("7, 7, 7"));
    }

    #[cfg(unix)]
    mod file_store {
        use super::super::*;
        use std::os::unix::fs::{symlink, PermissionsExt};
        use std::path::Path;

        fn base() -> tempfile::TempDir {
            let dir = tempfile::tempdir().unwrap();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            dir
        }

        fn mode(p: &Path) -> u32 {
            std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
        }

        fn key_path(b: &Path) -> std::path::PathBuf {
            b.join("tailnet/identity/device.key")
        }

        #[test]
        fn creates_rereads_the_same_and_is_private() {
            let b = base();
            let store = FileStore::new(b.path());
            assert!(store.load().unwrap().is_none());
            let k1 = load_or_create(&store).unwrap();
            let k2 = load_or_create(&FileStore::new(b.path())).unwrap();
            assert_eq!(k1.public(), k2.public());
            assert_eq!(k1.secret(), k2.secret());
            assert_eq!(mode(&key_path(b.path())), 0o600);
            assert_eq!(mode(&b.path().join("tailnet/identity")), 0o700);
            assert_eq!(std::fs::metadata(key_path(b.path())).unwrap().len(), 40);
            // Sem temporário sobrando.
            let left: Vec<_> = std::fs::read_dir(b.path().join("tailnet/identity"))
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert_eq!(left, vec![std::ffi::OsString::from("device.key")]);
        }

        #[test]
        fn create_never_overwrites() {
            let b = base();
            let store = FileStore::new(b.path());
            let k1 = load_or_create(&store).unwrap();
            let other = DeviceKey::generate().unwrap();
            assert_eq!(store.create(&other).unwrap_err(), "exists");
            assert_eq!(store.load().unwrap().unwrap().public(), k1.public());
        }

        #[test]
        fn symlinked_key_is_refused() {
            let b = base();
            let store = FileStore::new(b.path());
            drop(load_or_create(&store).unwrap());
            let elsewhere = base();
            let target = elsewhere.path().join("k");
            std::fs::copy(key_path(b.path()), &target).unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::remove_file(key_path(b.path())).unwrap();
            symlink(&target, key_path(b.path())).unwrap();
            assert_eq!(store.load().unwrap_err(), "key_file");
            // E `load_or_create` não troca a chave por cima do link.
            assert!(load_or_create(&store).is_err());
        }

        #[test]
        fn symlinked_dir_is_refused() {
            let b = base();
            let elsewhere = base();
            std::fs::create_dir(b.path().join("tailnet")).unwrap();
            std::fs::set_permissions(
                b.path().join("tailnet"),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
            symlink(elsewhere.path(), b.path().join("tailnet/identity")).unwrap();
            assert_eq!(FileStore::new(b.path()).load().unwrap_err(), "state_dir");
        }

        #[test]
        fn loose_mode_or_corrupt_file_is_refused() {
            let b = base();
            let store = FileStore::new(b.path());
            drop(load_or_create(&store).unwrap());
            let p = key_path(b.path());
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(store.load().unwrap_err(), "key_file");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
            let mut bytes = std::fs::read(&p).unwrap();
            bytes[0] ^= 1;
            std::fs::write(&p, &bytes).unwrap();
            assert_eq!(store.load().unwrap_err(), "key_corrupt");
            std::fs::write(&p, &bytes[..39]).unwrap();
            assert_eq!(store.load().unwrap_err(), "key_corrupt");
        }
    }
}
