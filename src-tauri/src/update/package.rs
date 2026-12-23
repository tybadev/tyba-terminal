//! Atualização de quem instalou por `.deb` ou `.rpm` (item 23 da 2.2, fase
//! a), atrás de `[experimental] update_packages`.
//!
//! O que muda em relação à AppImage é só o último passo: instalar pacote
//! pede root. O `tauri-plugin-updater` grava o pacote conferido numa pasta do
//! usuário e depois roda `dpkg -i` como root sobre esse caminho — entre a
//! conferência e a instalação o arquivo é de quem quiser trocar. Aqui não: o
//! processo do usuário confere a assinatura sobre os bytes em memória, tira o
//! SHA-256 deles e os entrega pelo stdin a um passo com privilégio de texto
//! fixo ([`SCRIPT`]), que grava numa pasta que o root acabou de criar (0700),
//! confere o SHA-256 e só então instala.
//!
//! Só `pkexec`, pelo caminho fixo: nada de busca no `PATH`, de `sudo` nem de
//! janela própria pedindo senha. Sem ele fica o aviso de sempre; sem agente
//! gráfico do polkit na sessão o app só descobre no primeiro clique (o
//! `pkexec` sai com 127) e daí em diante fica o aviso ([`usable`]).

use std::ffi::OsStr;
use std::path::Path;

use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Deb,
    Rpm,
}

impl Kind {
    /// A extensão do pacote, o sufixo da chave do `latest.json` e o primeiro
    /// argumento do [`SCRIPT`].
    pub fn name(self) -> &'static str {
        match self {
            Kind::Deb => "deb",
            Kind::Rpm => "rpm",
        }
    }

    /// O que o [`SCRIPT`] e, no .deb, o [`DEB_CHECK`] rodam só para este
    /// tipo de pacote.
    fn tools(self) -> &'static [&'static str] {
        match self {
            Kind::Deb => &[DPKG, DPKG_DEB, DPKG_QUERY],
            Kind::Rpm => &[RPM],
        }
    }
}

pub const PKEXEC: &str = "/usr/bin/pkexec";
const SHELL: &str = "/bin/sh";
const DPKG: &str = "/usr/bin/dpkg";
const DPKG_DEB: &str = "/usr/bin/dpkg-deb";
const DPKG_QUERY: &str = "/usr/bin/dpkg-query";
const RPM: &str = "/usr/bin/rpm";
/// O que o [`SCRIPT`] roda para os dois tipos de pacote.
const HELPERS: &[&str] = &[
    "/usr/bin/mktemp",
    "/usr/bin/cat",
    "/usr/bin/sha256sum",
    "/usr/bin/rm",
];
/// O nome do produto nos pacotes (`productName` do `tauri.conf.json`).
const PRODUCT: &str = "Tyba";
/// O executável que o .deb e o .rpm instalam: `/usr/bin/<binário>`, o layout
/// do bundler (conferido nos pacotes da v2.1.2). O binário é o `[[bin]]` do
/// `Cargo.toml`; o `tauri.conf.json` não define `mainBinaryName`.
const INSTALLED_EXE: &str = "/usr/bin/tyba";

/// O passo com privilégio, inteiro: `pkexec /bin/sh -c SCRIPT tyba-update
/// <deb|rpm> <sha256>`, com o pacote no stdin. É uma constante — nada vindo
/// da rede entra no texto; o tipo e o hash chegam como `$1` e `$2` e são
/// conferidos de novo aqui. Só caminhos absolutos.
///
/// Saídas: 64 argumento recusado, 65 hash diferente, 66 o instalador falhou,
/// 67 não gravou o pacote, 70 interrompido. Ver [`outcome`].
pub const SCRIPT: &str = r#"set -eu
umask 077
LC_ALL=C
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export LC_ALL PATH
kind=$1
want=$2
case "$kind" in
deb|rpm) ;;
*) exit 64 ;;
esac
case "$want" in
*[!0-9a-f]*) exit 64 ;;
esac
[ "${#want}" -eq 64 ] || exit 64
dir=$(/usr/bin/mktemp -d /var/cache/tyba-update.XXXXXXXXXX) || exit 67
trap '/usr/bin/rm -rf "$dir"' EXIT
trap 'exit 70' HUP INT TERM
pkg=$dir/package.$kind
/usr/bin/cat >"$pkg" || exit 67
got=$(/usr/bin/sha256sum "$pkg") || exit 67
[ "${got%% *}" = "$want" ] || exit 65
case "$kind" in
deb) /usr/bin/dpkg -i "$pkg" || exit 66 ;;
rpm) /usr/bin/rpm -U "$pkg" || exit 66 ;;
esac
"#;

/// A checagem de dependências do .deb, inteira: `/bin/sh -c DEB_CHECK
/// tyba-update-check <pacote>`, como o usuário, **antes** do pedido de senha.
/// É cortesia, não conferência de segurança: o `dpkg -i` só acusa dependência
/// ausente depois de desempacotar por cima da versão instalada (o pacote fica
/// meio instalado e o apt, travado), e o `dpkg --dry-run -i` não a confere.
/// Não precisa de privilégio — só lê o pacote e o banco do dpkg —, então não
/// roda como root. Constante como o [`SCRIPT`]: o caminho do pacote chega
/// como `$1`, só caminhos absolutos, nada gravado.
///
/// Confere `Pre-Depends` e `Depends`: vale pacote instalado (`ii`), da
/// arquitetura do pacote novo, `all` ou `Multi-Arch: foreign`, com o nome ou
/// que o forneça (`Provides`), na versão pedida. Na dúvida recusa:
/// dependência com arquitetura no nome (`nome:any`) nunca passa. Não confere
/// `Conflicts` nem `Breaks`.
///
/// Saídas: 0 as dependências estão no sistema, 68 falta alguma, qualquer
/// outra a checagem não conseguiu rodar. Ver [`check_outcome`].
pub const DEB_CHECK: &str = r#"set -euf
LC_ALL=C
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export LC_ALL PATH
pkg=$1
nl='
'
met() {
while IFS='|' read -r state arch multi name version provides; do
case "$state" in
ii*) ;;
*) continue ;;
esac
case "$arch" in
"$own"|all) ;;
*) [ "$multi" = foreign ] || continue ;;
esac
if [ "$name" = "$dep" ]; then
if [ -z "$op" ]; then return 0; fi
if /usr/bin/dpkg --compare-versions "$version" "$op" "$ver"; then return 0; fi
fi
if [ -z "$op" ]; then
case ", $provides," in
*", $dep,"*|*", $dep (= "*) return 0 ;;
esac
continue
fi
case ", $provides" in
*", $dep (= "*)
provided=", $provides"
provided=${provided#*", $dep (= "}
if /usr/bin/dpkg --compare-versions "${provided%%")"*}" "$op" "$ver"; then return 0; fi
;;
esac
done <<EOF
$installed
EOF
return 1
}
installed=$(/usr/bin/dpkg-query -W -f '${db:Status-Abbrev}|${Architecture}|${Multi-Arch}|${Package}|${Version}|${Provides}\n') || exit 69
own=$(/usr/bin/dpkg-deb -f "$pkg" Architecture) || exit 69
if [ "$own" = all ]; then
own=$(/usr/bin/dpkg --print-architecture) || exit 69
fi
for field in Pre-Depends Depends; do
needs=$(/usr/bin/dpkg-deb -f "$pkg" "$field") || exit 69
IFS=,
for group in $needs; do
found=0
IFS='|'
for option in $group; do
IFS=" ()$nl"
dep=
op=
ver=
for word in $option; do
if [ -z "$dep" ]; then
dep=$word
elif [ -z "$op" ]; then
op=$word
elif [ -z "$ver" ]; then
ver=$word
fi
done
if [ -n "$dep" ] && met; then
found=1
break
fi
done
[ "$found" -eq 1 ] || exit 68
done
done
"#;

/// A chave do `latest.json`, na convenção do plugin (`{os}-{arch}-{installer}`,
/// `updater.rs` do 2.12.0): `linux-x86_64-deb`, `linux-x86_64-rpm`. Sem cair
/// para `linux-{arch}`, que no manifesto do TYBA é a AppImage.
pub fn platform_key(kind: Kind, arch: &str) -> String {
    format!("linux-{arch}-{}", kind.name())
}

/// Como o bundler chama a arquitetura em cada pacote (`arch` no formato do
/// `std::env::consts::ARCH`).
fn package_arch(kind: Kind, arch: &str) -> Option<&'static str> {
    match (kind, arch) {
        (Kind::Deb, "x86_64") => Some("amd64"),
        (Kind::Deb, "aarch64") => Some("arm64"),
        (Kind::Rpm, "x86_64") => Some("x86_64"),
        (Kind::Rpm, "aarch64") => Some("aarch64"),
        _ => None,
    }
}

/// O nome assinado tem de ser exatamente o pacote desta versão, deste tipo e
/// desta arquitetura, como o release publica: `Tyba_2.2.0_amd64.deb` e
/// `Tyba-2.2.0-1.x86_64.rpm`. O mesmo papel do
/// [`super::install::signed_name_fits`], só que por igualdade: o que entra
/// aqui roda como root.
pub fn signed_name_fits(name: &str, version: &str, kind: Kind, arch: &str) -> bool {
    if super::parse_version(version).is_none() {
        return false;
    }
    let Some(arch) = package_arch(kind, arch) else {
        return false;
    };
    let expected = match kind {
        Kind::Deb => format!("{PRODUCT}_{version}_{arch}.deb"),
        Kind::Rpm => format!("{PRODUCT}-{version}-1.{arch}.rpm"),
    };
    name == expected
}

/// O `pkexec` e tudo que o [`SCRIPT`] e o [`DEB_CHECK`] rodam para este tipo
/// de pacote existem.
/// `is_file`: o caminho é um arquivo comum ([`on_disk`]).
pub fn available(kind: Kind, is_file: impl Fn(&str) -> bool) -> bool {
    [PKEXEC, SHELL]
        .iter()
        .chain(kind.tools())
        .chain(HELPERS)
        .all(|path| is_file(path))
}

/// Arquivo comum no caminho fixo. O `pkexec` nem link pode ser; os outros
/// podem (`/bin/sh` é link para o shell da distro).
pub fn on_disk(path: &str) -> bool {
    regular_file(path, path != PKEXEC)
}

fn regular_file(path: &str, link_allowed: bool) -> bool {
    let regular = std::fs::metadata(path).is_ok_and(|m| m.is_file());
    let link = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    regular && (link_allowed || !link)
}

/// O app em execução é o que o pacote instala: `exe` é o caminho
/// canonicalizado do executável atual. Um binário extraído do pacote para
/// outra pasta, ou reempacotado, não oferece instalar como root uma segunda
/// cópia.
fn is_installed_exe(exe: &Path) -> bool {
    exe == Path::new(INSTALLED_EXE)
}

/// A atualização por pacote funciona neste sistema e nesta execução do app:
/// as ferramentas existem ([`available`]), o executável é o do pacote
/// ([`is_installed_exe`]), o reinício volta para ele e o passo com privilégio
/// ainda não saiu sem autorização ([`Reason::Unauthorized`]).
///
/// `appimage`: a variável `APPIMAGE` do ambiente. O reinício do Tauri
/// (`tauri::process::current_binary`, 2.11.5) executa o caminho dela sempre
/// que ela existe, mesmo o app não sendo AppImage: um TYBA de pacote aberto
/// de dentro de um app AppImage reiniciaria aquele app.
pub fn usable(
    kind: Kind,
    is_file: impl Fn(&str) -> bool,
    exe: Option<&Path>,
    appimage: Option<&OsStr>,
    unauthorized: bool,
) -> bool {
    !unauthorized
        && appimage.is_none()
        && exe.is_some_and(is_installed_exe)
        && available(kind, is_file)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// O que roda: programa por caminho absoluto e argumentos, sem shell no meio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub program: &'static str,
    pub args: Vec<String>,
}

/// Monta o passo com privilégio. O hash só entra como argumento posicional,
/// e só se for SHA-256 em hexa minúsculo. `--disable-internal-agent`: sem
/// agente gráfico o `pkexec` falha em vez de pedir a senha num terminal.
pub fn command(kind: Kind, sha256: &str) -> Result<Command, String> {
    if !is_sha256_hex(sha256) {
        return Err("hash do pacote fora do formato".to_string());
    }
    let args = [
        "--disable-internal-agent",
        SHELL,
        "-c",
        SCRIPT,
        "tyba-update",
        kind.name(),
        sha256,
    ];
    Ok(Command {
        program: PKEXEC,
        args: args.iter().map(|a| a.to_string()).collect(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// 126 do `pkexec`: o pedido de senha foi dispensado. É "agora não".
    Cancelled,
    /// 127 do `pkexec`: não autorizado, sem agente do polkit na sessão ou
    /// erro dele — o código é o mesmo para os três.
    Unauthorized,
    Other,
}

/// Por que a instalação não aconteceu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub reason: Reason,
    pub message: String,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure {
            reason: Reason::Other,
            message,
        }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

/// O código de saída do passo com privilégio (`None`: morto por sinal). Só 0
/// é sucesso. 126 e 127 são do `pkexec`.
pub fn outcome(code: Option<i32>) -> Result<(), Failure> {
    let (reason, message) = match code {
        Some(0) => return Ok(()),
        Some(126) => (
            Reason::Cancelled,
            "a autorização de administrador foi cancelada".to_string(),
        ),
        Some(127) => (
            Reason::Unauthorized,
            "o sistema não autorizou ou não conseguiu pedir a autorização de administrador"
                .to_string(),
        ),
        Some(code) => (
            Reason::Other,
            match code {
                64 => "o passo de instalação recusou os argumentos".to_string(),
                65 => "o pacote que chegou ao passo de instalação não é o conferido".to_string(),
                66 => "o instalador de pacotes do sistema recusou a atualização".to_string(),
                67 => "o passo de instalação não conseguiu gravar o pacote".to_string(),
                code => format!("o passo de instalação saiu com o código {code}"),
            },
        ),
        None => (
            Reason::Other,
            "o passo de instalação foi interrompido".to_string(),
        ),
    };
    Err(Failure { reason, message })
}

/// Instala os bytes já conferidos. `run` executa o comando com os bytes no
/// stdin e devolve o código de saída ([`run`] no Linux; injetado nos testes).
pub fn install(
    kind: Kind,
    bytes: &[u8],
    package: &Path,
    check: impl FnOnce(&Command) -> Result<Option<i32>, String>,
    run: impl FnOnce(&Command, &[u8]) -> Result<Option<i32>, String>,
) -> Result<(), Failure> {
    // Antes de montar o passo com privilégio: se a checagem nega ou não
    // roda, a pessoa nem vê o pedido de senha.
    if kind == Kind::Deb {
        check_outcome(check(&check_command(package)?)?)?;
    }
    let command = command(kind, &sha256_hex(bytes))?;
    outcome(run(&command, bytes)?)
}

/// Monta a checagem de dependências do .deb ([`DEB_CHECK`]) sobre o arquivo
/// do cache — o `dpkg-deb -f` lê arquivo, não stdin. O caminho só entra como
/// argumento posicional.
pub fn check_command(package: &Path) -> Result<Command, String> {
    let path = package
        .to_str()
        .filter(|_| package.is_absolute())
        .ok_or("caminho do pacote fora do formato")?;
    let args = ["-c", DEB_CHECK, "tyba-update-check", path];
    Ok(Command {
        program: SHELL,
        args: args.iter().map(|a| a.to_string()).collect(),
    })
}

/// O código de saída do [`DEB_CHECK`] (`None`: morto por sinal). Só 0 deixa
/// instalar: 68 é dependência ausente, e qualquer outro é a checagem que não
/// rodou — falha fechado.
pub fn check_outcome(code: Option<i32>) -> Result<(), Failure> {
    let message = match code {
        Some(0) => return Ok(()),
        Some(68) => "o sistema não tem o que a versão nova exige; atualize pelo gerenciador de pacotes".to_string(),
        Some(code) => format!("não deu para conferir as dependências da versão nova (código {code}); atualize pelo gerenciador de pacotes"),
        None => "a conferência das dependências da versão nova foi interrompida; atualize pelo gerenciador de pacotes".to_string(),
    };
    Err(message.into())
}

/// Roda o [`DEB_CHECK`] como o usuário e espera: ambiente vazio, sem stdin,
/// saída descartada.
#[cfg(target_os = "linux")]
pub fn run_check(command: &Command) -> Result<Option<i32>, String> {
    use std::process::Stdio;
    let status = std::process::Command::new(command.program)
        .args(&command.args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("checagem de dependências: {e}"))?;
    Ok(status.code())
}

/// Roda o passo com privilégio e espera. A saída do instalador não é lida
/// nem gravada: o resultado é o código de saída.
///
/// Ambiente vazio: o `pkexec` (`pkexec.c` do polkit) só lê do ambiente
/// `SHELL`, `LANG`, `LINGUAS`, `LANGUAGE`, `LC_*`, `TERM`, `COLORTERM`,
/// `DISPLAY`, `XAUTHORITY` e `HOME`, para repassar ao filho — e recusa com
/// 127 se uma delas não passar na validação dele (`SHELL` fora de
/// `/etc/shells`: fish do linuxbrew, nix). O script não usa nenhuma, e o
/// agente gráfico não depende delas: o `pkexec` identifica quem pede pelo
/// PID do processo pai, e o polkit acha a sessão a partir dele.
///
/// Grupo de processos próprio: o Ctrl-C no terminal que abriu o TYBA não
/// chega ao `dpkg`/`rpm` no meio da instalação.
#[cfg(target_os = "linux")]
pub fn run(command: &Command, bytes: &[u8]) -> Result<Option<i32>, String> {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut child = std::process::Command::new(command.program)
        .args(&command.args)
        .env_clear()
        .process_group(0)
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("pkexec: {e}"))?;
    // Autorização cancelada fecha o stdin do outro lado: o erro de escrita
    // (EPIPE) vem junto de um código de saída ≠ 0, que é o que conta. O
    // `drop` fecha o stdin, e é o fim do pacote para o script.
    let written = child.stdin.take().map(|mut stdin| stdin.write_all(bytes));
    let status = child.wait().map_err(|e| format!("pkexec: {e}"))?;
    if status.success() && !matches!(written, Some(Ok(()))) {
        return Err("o pacote não chegou inteiro ao passo de instalação".to_string());
    }
    Ok(status.code())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

    #[test]
    fn manifest_key_follows_the_plugin_convention() {
        assert_eq!(platform_key(Kind::Deb, "x86_64"), "linux-x86_64-deb");
        assert_eq!(platform_key(Kind::Rpm, "x86_64"), "linux-x86_64-rpm");
        assert_eq!(platform_key(Kind::Deb, "aarch64"), "linux-aarch64-deb");
    }

    #[test]
    fn signed_name_is_the_exact_package_of_this_version_and_arch() {
        // Os nomes do release (v2.1.2: Tyba_2.1.2_amd64.deb e
        // Tyba-2.1.2-1.x86_64.rpm).
        let deb = |name| signed_name_fits(name, "2.2.0", Kind::Deb, "x86_64");
        let rpm = |name| signed_name_fits(name, "2.2.0", Kind::Rpm, "x86_64");
        assert!(deb("Tyba_2.2.0_amd64.deb"));
        assert!(rpm("Tyba-2.2.0-1.x86_64.rpm"));
        assert!(signed_name_fits(
            "Tyba_2.2.0_arm64.deb",
            "2.2.0",
            Kind::Deb,
            "aarch64"
        ));
        assert!(signed_name_fits(
            "Tyba-2.2.0-1.aarch64.rpm",
            "2.2.0",
            Kind::Rpm,
            "aarch64"
        ));
        // Outra versão (downgrade).
        assert!(!deb("Tyba_2.1.0_amd64.deb"));
        assert!(!rpm("Tyba-2.1.0-1.x86_64.rpm"));
        // Outra arquitetura.
        assert!(!deb("Tyba_2.2.0_arm64.deb"));
        assert!(!rpm("Tyba-2.2.0-1.aarch64.rpm"));
        // Outro formato no lugar.
        assert!(!deb("Tyba_2.2.0_amd64.AppImage"));
        assert!(!deb("Tyba-2.2.0-1.x86_64.rpm"));
        assert!(!rpm("Tyba_2.2.0_amd64.deb"));
        assert!(!rpm("Tyba_2.2.0_amd64.AppImage"));
        assert!(!deb("Tyba_2.2.0_x64-setup.exe"));
        // Outro produto, sobra no nome, vazio.
        assert!(!deb("Outro_2.2.0_amd64.deb"));
        assert!(!deb("x/Tyba_2.2.0_amd64.deb"));
        assert!(!deb("Tyba_2.2.0_amd64.deb.AppImage"));
        assert!(!rpm("Tyba-2.2.0-2.x86_64.rpm"));
        assert!(!deb(""));
        // Arquitetura que o release não publica; versão fora do formato.
        assert!(!signed_name_fits(
            "Tyba_2.2.0_riscv64.deb",
            "2.2.0",
            Kind::Deb,
            "riscv64"
        ));
        assert!(!signed_name_fits(
            "Tyba_2.2.0-rc1_amd64.deb",
            "2.2.0-rc1",
            Kind::Deb,
            "x86_64"
        ));
    }

    #[test]
    fn product_name_is_the_one_the_bundler_uses() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        assert_eq!(conf["productName"], PRODUCT);
    }

    #[test]
    fn needs_pkexec_and_every_tool_of_the_script() {
        assert!(available(Kind::Deb, |_| true));
        assert!(available(Kind::Rpm, |_| true));
        assert!(!available(Kind::Deb, |_| false));
        for missing in [
            PKEXEC,
            SHELL,
            DPKG,
            DPKG_DEB,
            DPKG_QUERY,
            "/usr/bin/sha256sum",
            "/usr/bin/mktemp",
        ] {
            assert!(!available(Kind::Deb, |path| path != missing), "{missing}");
        }
        // Cada tipo só exige as ferramentas dele.
        assert!(available(Kind::Deb, |path| path != RPM));
        assert!(available(Kind::Rpm, |path| ![DPKG, DPKG_DEB, DPKG_QUERY]
            .contains(&path)));
        assert!(!available(Kind::Rpm, |path| path != RPM));
    }

    #[cfg(unix)]
    #[test]
    fn on_disk_wants_a_regular_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("ferramenta");
        std::fs::write(&file, b"x").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(on_disk(file.to_str().unwrap()));
        // Link para arquivo vale para as ferramentas (não para o pkexec, que
        // é comparado pelo caminho fixo).
        assert!(on_disk(link.to_str().unwrap()));
        assert!(!on_disk(tmp.path().to_str().unwrap()));
        assert!(!on_disk(tmp.path().join("nada").to_str().unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn pkexec_as_a_symlink_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("pkexec");
        std::fs::write(&file, b"x").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        // O que o `on_disk` aplica ao caminho do `pkexec`: link não vale,
        // nem apontando para arquivo comum.
        assert!(regular_file(file.to_str().unwrap(), false));
        assert!(!regular_file(link.to_str().unwrap(), false));
        assert!(regular_file(link.to_str().unwrap(), true));
        assert!(!regular_file(tmp.path().to_str().unwrap(), false));
    }

    #[test]
    fn installed_exe_is_the_binary_the_bundler_ships() {
        // O bundler instala `/usr/bin/<binário>`; o binário é o `[[bin]]` do
        // `Cargo.toml`, porque o `tauri.conf.json` não define outro nome.
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        assert!(conf.get("mainBinaryName").is_none());
        let cargo = include_str!("../../Cargo.toml");
        let bin = cargo.split("[[bin]]").nth(1).unwrap();
        let name = bin
            .lines()
            .find_map(|line| line.strip_prefix("name = "))
            .unwrap()
            .trim_matches('"');
        assert_eq!(INSTALLED_EXE, format!("/usr/bin/{name}"));
    }

    #[test]
    fn only_the_installed_binary_updates_by_package() {
        let exe = Path::new("/usr/bin/tyba");
        let ok =
            |exe, appimage, unauthorized| usable(Kind::Deb, |_| true, exe, appimage, unauthorized);
        assert!(ok(Some(exe), None, false));
        assert!(usable(Kind::Rpm, |_| true, Some(exe), None, false));
        // Extraído do pacote para a home, reempacotado em outro prefixo, ou
        // sem caminho conhecido.
        for other in [
            "/home/fixture/tyba/usr/bin/tyba",
            "/usr/local/bin/tyba",
            "/opt/tyba/tyba",
            "/usr/bin/tyba (deleted)",
            "/usr/bin/outro",
            "usr/bin/tyba",
        ] {
            assert!(!ok(Some(Path::new(other)), None, false), "{other}");
        }
        assert!(!ok(None, None, false));
        // `APPIMAGE` herdado: o reinício do Tauri abriria esse arquivo.
        let inherited = OsStr::new("/home/fixture/Outro.AppImage");
        assert!(!ok(Some(exe), Some(inherited), false));
        assert!(!ok(Some(exe), Some(OsStr::new("")), false));
        // O passo com privilégio já saiu sem autorização nesta execução.
        assert!(!ok(Some(exe), None, true));
        // Sem uma ferramenta, como antes.
        assert!(!usable(
            Kind::Deb,
            |path| path != PKEXEC,
            Some(exe),
            None,
            false
        ));
    }

    #[test]
    fn command_is_pkexec_by_absolute_path_with_the_fixed_script() {
        let deb = command(Kind::Deb, HASH).unwrap();
        assert_eq!(deb.program, "/usr/bin/pkexec");
        assert_eq!(
            deb.args,
            vec![
                "--disable-internal-agent",
                "/bin/sh",
                "-c",
                SCRIPT,
                "tyba-update",
                "deb",
                HASH
            ]
        );
        let rpm = command(Kind::Rpm, HASH).unwrap();
        assert_eq!(rpm.args[5], "rpm");
        assert_eq!(rpm.args[..5], deb.args[..5]);
    }

    #[test]
    fn a_hash_that_is_not_64_hex_never_becomes_a_command() {
        let upper = HASH.to_uppercase();
        let long = format!("{HASH}0");
        let injected = format!("{}; id", &HASH[..60]);
        for bad in ["", "abc", &HASH[..63], &long, &upper, &injected, "$(id)"] {
            assert!(command(Kind::Deb, bad).is_err(), "{bad}");
        }
        let spaced = format!(" {}", &HASH[..63]);
        assert!(command(Kind::Rpm, &spaced).is_err());
    }

    #[test]
    fn script_is_constant_and_takes_nothing_by_interpolation() {
        // O texto é o mesmo para qualquer tipo e hash, e não os contém.
        let other = "0".repeat(64);
        let a = command(Kind::Deb, HASH).unwrap();
        let b = command(Kind::Rpm, &other).unwrap();
        assert_eq!(a.args[3], SCRIPT);
        assert_eq!(b.args[3], SCRIPT);
        assert!(!SCRIPT.contains(HASH) && !SCRIPT.contains(&other));
        // Nenhuma marca de `format!` nem versão no texto; os dados entram só
        // por `$1` e `$2`.
        assert!(!SCRIPT.contains("{}") && !SCRIPT.contains("{0}"));
        assert!(!SCRIPT.contains(env!("CARGO_PKG_VERSION")));
        assert!(SCRIPT.contains("kind=$1") && SCRIPT.contains("want=$2"));
        assert!(!SCRIPT.contains("$3") && !SCRIPT.contains("$@") && !SCRIPT.contains("$*"));
        assert!(!SCRIPT.contains("eval"));
    }

    #[test]
    fn script_runs_only_the_checked_tools_by_absolute_path() {
        // Todo caminho absoluto de programa no texto é um dos conferidos por
        // `available`.
        let checked: Vec<&str> = HELPERS.iter().copied().chain([DPKG, RPM]).collect();
        let programs: Vec<&str> = SCRIPT
            .split(|c: char| c.is_whitespace() || "'\"()$>".contains(c))
            .filter(|word| word.starts_with("/usr/bin/"))
            .collect();
        for program in &programs {
            assert!(checked.contains(program), "{program}");
        }
        for tool in &checked {
            assert!(programs.contains(tool), "{tool}");
        }
        // E nenhum deles (nem outro jeito de virar root ou instalar) aparece
        // solto, para o `PATH` resolver.
        let bare: Vec<&str> = SCRIPT
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '/' || c == '-' || c == '_'))
            .collect();
        for word in [
            "mktemp",
            "cat",
            "sha256sum",
            "rm",
            "dpkg",
            "sudo",
            "pkexec",
            "apt",
            "apt-get",
            "dnf",
            "sh",
        ] {
            assert!(!bare.contains(&word), "{word}");
        }
        // `rpm` solto só como nome do tipo, nunca seguido de opção.
        assert_eq!(SCRIPT.matches("rpm -").count(), 1);
        assert!(SCRIPT.contains("/usr/bin/rpm -U \"$pkg\""));
        assert!(SCRIPT.contains("/usr/bin/dpkg -i \"$pkg\""));
        // O temporário nasce em pasta do root, não em /tmp nem na home.
        assert!(SCRIPT.contains("/usr/bin/mktemp -d /var/cache/tyba-update."));
        assert!(!SCRIPT.contains("/tmp") && !SCRIPT.contains("HOME"));
        // O hash é conferido antes do instalador, e o temporário sai no fim.
        let check = SCRIPT.find("= \"$want\" ] || exit 65").unwrap();
        assert!(check < SCRIPT.find("/usr/bin/dpkg").unwrap());
        assert!(check < SCRIPT.find("/usr/bin/rpm").unwrap());
        assert!(SCRIPT.contains("trap '/usr/bin/rm -rf \"$dir\"' EXIT"));
    }

    #[test]
    fn deb_check_is_constant_and_takes_only_the_package_path() {
        let a = check_command(Path::new("/cache/update/2.2.0.bin")).unwrap();
        let b = check_command(Path::new("/outra/2.2.1.bin")).unwrap();
        // Sem pkexec: o shell direto, como o usuário.
        assert_eq!(a.program, "/bin/sh");
        assert_eq!(
            a.args,
            vec![
                "-c",
                DEB_CHECK,
                "tyba-update-check",
                "/cache/update/2.2.0.bin"
            ]
        );
        assert_eq!(b.args[1], DEB_CHECK);
        assert!(!DEB_CHECK.contains("/cache") && !DEB_CHECK.contains("2.2.0"));
        assert!(!DEB_CHECK.contains("{}") && !DEB_CHECK.contains("{0}"));
        assert!(!DEB_CHECK.contains(env!("CARGO_PKG_VERSION")));
        // O caminho entra só por `$1`.
        assert!(DEB_CHECK.contains("pkg=$1"));
        for other in ["$2", "$3", "$@", "$*", "eval"] {
            assert!(!DEB_CHECK.contains(other), "{other}");
        }
        // Caminho relativo ou que não é texto nunca vira comando.
        assert!(check_command(Path::new("update/2.2.0.bin")).is_err());
        assert!(check_command(Path::new("")).is_err());
    }

    #[test]
    fn deb_check_runs_only_the_checked_tools_and_writes_nothing() {
        // Todo caminho absoluto de programa no texto é um dos conferidos por
        // `available` para o .deb.
        let checked = Kind::Deb.tools();
        let programs: Vec<&str> = DEB_CHECK
            .split(|c: char| c.is_whitespace() || "'\"()$>".contains(c))
            .filter(|word| word.starts_with('/'))
            .collect();
        for program in &programs {
            assert!(checked.contains(program), "{program}");
        }
        for tool in checked {
            assert!(programs.contains(tool), "{tool}");
        }
        // Nada solto para o `PATH` resolver, nem jeito de virar root.
        let bare: Vec<&str> = DEB_CHECK
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '/' || c == '-' || c == '_'))
            .collect();
        for word in [
            "mktemp",
            "cat",
            "rm",
            "dpkg",
            "dpkg-deb",
            "dpkg-query",
            "rpm",
            "sudo",
            "pkexec",
            "apt",
            "apt-get",
            "dnf",
            "sh",
        ] {
            assert!(!bare.contains(&word), "{word}");
        }
        // Só lê: nenhum redirecionamento de saída, nenhuma instalação.
        assert!(!DEB_CHECK.contains('>'));
        assert!(!DEB_CHECK.contains("dpkg -i") && !DEB_CHECK.contains("--unpack"));
        // As dependências saem do pacote e do banco do dpkg; a falta é 68.
        assert!(DEB_CHECK.contains("/usr/bin/dpkg-deb -f \"$pkg\" \"$field\""));
        assert!(DEB_CHECK.contains("/usr/bin/dpkg-query -W -f "));
        assert!(DEB_CHECK.contains("for field in Pre-Depends Depends; do"));
        assert!(DEB_CHECK.contains("[ \"$found\" -eq 1 ] || exit 68"));
        // Nada de expansão de nomes de arquivo sobre o que vem do pacote.
        assert!(DEB_CHECK.starts_with("set -euf\n"));
    }

    #[test]
    fn the_root_script_carries_no_dependency_check() {
        for gone in ["dpkg-deb", "dpkg-query", "Depends", "--test", "exit 68"] {
            assert!(!SCRIPT.contains(gone), "{gone}");
        }
    }

    #[test]
    fn only_exit_zero_of_the_check_lets_the_install_go_on() {
        assert_eq!(check_outcome(Some(0)), Ok(()));
        let missing = check_outcome(Some(68)).unwrap_err();
        assert!(missing
            .message
            .contains("não tem o que a versão nova exige"));
        assert!(missing.message.contains("gerenciador de pacotes"));
        // A checagem que não rodou falha fechado, com mensagem própria.
        for code in [Some(1), Some(2), Some(69), Some(127), None] {
            let failed = check_outcome(code).unwrap_err();
            assert_ne!(failed.message, missing.message, "{code:?}");
            assert_eq!(failed.reason, Reason::Other, "{code:?}");
        }
        assert!(check_outcome(Some(69))
            .unwrap_err()
            .message
            .contains("código 69"));
        // 126 e 127 aqui são do shell, não do `pkexec`.
        assert_eq!(check_outcome(Some(126)).unwrap_err().reason, Reason::Other);
    }

    #[test]
    fn a_deb_is_checked_as_the_user_before_pkexec() {
        let cache = Path::new("/cache/update/2.2.0.bin");
        let mut order = Vec::new();
        let result = install(
            Kind::Deb,
            b"test",
            cache,
            |command| {
                order.push(command.program);
                assert_eq!(command.args[3], "/cache/update/2.2.0.bin");
                Ok(Some(0))
            },
            |command, _| {
                assert_eq!(command.program, PKEXEC);
                Ok(Some(0))
            },
        );
        assert_eq!(result, Ok(()));
        assert_eq!(order, vec![SHELL]);
    }

    #[test]
    fn pkexec_is_never_called_when_the_check_refuses_or_fails() {
        let cache = Path::new("/cache/update/2.2.0.bin");
        for check in [
            Ok(Some(68)),
            Ok(Some(69)),
            Ok(Some(2)),
            Ok(None),
            Err("checagem de dependências: sumiu".to_string()),
        ] {
            let mut asked = false;
            let result = install(
                Kind::Deb,
                b"test",
                cache,
                |_| check.clone(),
                |_, _| {
                    asked = true;
                    Ok(Some(0))
                },
            );
            assert!(result.is_err(), "{check:?}");
            assert!(!asked, "{check:?}");
        }
        // Caminho do cache que não serve: também sem pedido de senha.
        let mut asked = false;
        let relative = install(
            Kind::Deb,
            b"test",
            Path::new("2.2.0.bin"),
            |_| Ok(Some(0)),
            |_, _| {
                asked = true;
                Ok(Some(0))
            },
        );
        assert!(relative.is_err() && !asked);
    }

    #[test]
    fn an_rpm_goes_straight_to_the_installer() {
        // O `rpm -U` já recusa dependência ausente sem tocar no sistema.
        let mut checked = false;
        let result = install(
            Kind::Rpm,
            b"test",
            Path::new("/cache/update/2.2.0.bin"),
            |_| {
                checked = true;
                Ok(Some(68))
            },
            |_, _| Ok(Some(0)),
        );
        assert_eq!(result, Ok(()));
        assert!(!checked);
    }

    #[test]
    fn only_exit_zero_is_success() {
        assert_eq!(outcome(Some(0)), Ok(()));
        let message = |code| outcome(code).unwrap_err().message;
        assert!(message(Some(126)).contains("cancelada"));
        assert!(message(Some(65)).contains("não é o conferido"));
        assert!(message(Some(66)).contains("instalador"));
        assert!(message(Some(1)).contains("código 1"));
        assert!(outcome(None).is_err());
    }

    #[test]
    fn pkexec_exit_codes_have_their_own_reasons() {
        let reason = |code| outcome(code).unwrap_err().reason;
        assert_eq!(reason(Some(126)), Reason::Cancelled);
        assert_eq!(reason(Some(127)), Reason::Unauthorized);
        for other in [
            Some(1),
            Some(64),
            Some(65),
            Some(66),
            Some(67),
            Some(68),
            Some(70),
            None,
        ] {
            assert_eq!(reason(other), Reason::Other, "{other:?}");
        }
        // O 127 é "não autorizado", "sem agente" e erro do `pkexec`: a
        // mensagem não afirma a causa.
        let message = outcome(Some(127)).unwrap_err().message;
        assert!(message.contains("não autorizou ou não conseguiu pedir"));
        assert!(!message.contains("agente"));
    }

    #[test]
    fn install_hands_the_bytes_and_their_hash_to_the_runner() {
        let bytes = b"test";
        let mut seen = None;
        let cache = Path::new("/cache/update/2.2.0.bin");
        let result = install(
            Kind::Deb,
            bytes,
            cache,
            |_| Ok(Some(0)),
            |command, stdin| {
                seen = Some((command.clone(), stdin.to_vec()));
                Ok(Some(0))
            },
        );
        assert_eq!(result, Ok(()));
        let (command, stdin) = seen.unwrap();
        // SHA-256 de "test".
        assert_eq!(command.args[6], HASH);
        assert_eq!(command.args[5], "deb");
        assert_eq!(stdin, bytes);
    }

    #[test]
    fn a_failing_runner_is_an_error() {
        let cache = Path::new("/cache/update/2.2.0.bin");
        let cancelled = install(
            Kind::Rpm,
            b"test",
            cache,
            |_| Ok(Some(0)),
            |_, _| Ok(Some(126)),
        );
        assert_eq!(cancelled.unwrap_err().reason, Reason::Cancelled);
        let missing = install(
            Kind::Deb,
            b"test",
            cache,
            |_| Ok(Some(0)),
            |_, _| Err("pkexec: sumiu".into()),
        );
        assert_eq!(missing, Err(Failure::from("pkexec: sumiu")));
    }
}
