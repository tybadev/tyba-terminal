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
//! janela própria pedindo senha. Sem ele (ou sem agente gráfico do polkit na
//! sessão) fica o aviso de sempre.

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

    fn installer(self) -> &'static str {
        match self {
            Kind::Deb => DPKG,
            Kind::Rpm => RPM,
        }
    }
}

pub const PKEXEC: &str = "/usr/bin/pkexec";
const SHELL: &str = "/bin/sh";
const DPKG: &str = "/usr/bin/dpkg";
const RPM: &str = "/usr/bin/rpm";
/// O que o [`SCRIPT`] roda além do instalador.
const HELPERS: &[&str] = &[
    "/usr/bin/mktemp",
    "/usr/bin/cat",
    "/usr/bin/sha256sum",
    "/usr/bin/rm",
];
/// O nome do produto nos pacotes (`productName` do `tauri.conf.json`).
const PRODUCT: &str = "Tyba";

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

/// O `pkexec` e tudo que o [`SCRIPT`] roda para este tipo de pacote existem.
/// `is_file`: o caminho é um arquivo comum ([`on_disk`]).
pub fn available(kind: Kind, is_file: impl Fn(&str) -> bool) -> bool {
    [PKEXEC, SHELL, kind.installer()]
        .iter()
        .chain(HELPERS)
        .all(|path| is_file(path))
}

/// Arquivo comum no caminho fixo. O `pkexec` nem link pode ser; os outros
/// podem (`/bin/sh` é link para o shell da distro).
pub fn on_disk(path: &str) -> bool {
    let regular = std::fs::metadata(path).is_ok_and(|m| m.is_file());
    let link = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    regular && !(path == PKEXEC && link)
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

/// O código de saída do passo com privilégio (`None`: morto por sinal). Só 0
/// é sucesso. 126 e 127 são do `pkexec`: recusado e sem como autorizar.
pub fn outcome(code: Option<i32>) -> Result<(), String> {
    let message = match code {
        Some(0) => return Ok(()),
        Some(126) => "a autorização de administrador foi cancelada ou negada".to_string(),
        Some(127) => {
            "o sistema não conseguiu pedir a autorização de administrador (sem agente do polkit nesta sessão?)"
                .to_string()
        }
        Some(64) => "o passo de instalação recusou os argumentos".to_string(),
        Some(65) => "o pacote que chegou ao passo de instalação não é o conferido".to_string(),
        Some(66) => "o instalador de pacotes do sistema recusou a atualização".to_string(),
        Some(67) => "o passo de instalação não conseguiu gravar o pacote".to_string(),
        Some(code) => format!("o passo de instalação saiu com o código {code}"),
        None => "o passo de instalação foi interrompido".to_string(),
    };
    Err(message)
}

/// Instala os bytes já conferidos. `run` executa o comando com os bytes no
/// stdin e devolve o código de saída ([`run`] no Linux; injetado nos testes).
pub fn install(
    kind: Kind,
    bytes: &[u8],
    run: impl FnOnce(&Command, &[u8]) -> Result<Option<i32>, String>,
) -> Result<(), String> {
    let command = command(kind, &sha256_hex(bytes))?;
    outcome(run(&command, bytes)?)
}

/// Roda o passo com privilégio e espera. A saída do instalador não é lida
/// nem gravada: o resultado é o código de saída.
#[cfg(target_os = "linux")]
pub fn run(command: &Command, bytes: &[u8]) -> Result<Option<i32>, String> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = std::process::Command::new(command.program)
        .args(&command.args)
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
        for missing in [PKEXEC, SHELL, DPKG, "/usr/bin/sha256sum", "/usr/bin/mktemp"] {
            assert!(!available(Kind::Deb, |path| path != missing), "{missing}");
        }
        // Cada tipo só exige o instalador dele.
        assert!(available(Kind::Deb, |path| path != RPM));
        assert!(available(Kind::Rpm, |path| path != DPKG));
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
    fn only_exit_zero_is_success() {
        assert_eq!(outcome(Some(0)), Ok(()));
        assert!(outcome(Some(126)).unwrap_err().contains("cancelada"));
        assert!(outcome(Some(127)).unwrap_err().contains("polkit"));
        assert!(outcome(Some(65)).unwrap_err().contains("não é o conferido"));
        assert!(outcome(Some(66)).unwrap_err().contains("instalador"));
        assert!(outcome(Some(1)).unwrap_err().contains("código 1"));
        assert!(outcome(None).is_err());
    }

    #[test]
    fn install_hands_the_bytes_and_their_hash_to_the_runner() {
        let bytes = b"test";
        let mut seen = None;
        let result = install(Kind::Deb, bytes, |command, stdin| {
            seen = Some((command.clone(), stdin.to_vec()));
            Ok(Some(0))
        });
        assert_eq!(result, Ok(()));
        let (command, stdin) = seen.unwrap();
        // SHA-256 de "test".
        assert_eq!(command.args[6], HASH);
        assert_eq!(command.args[5], "deb");
        assert_eq!(stdin, bytes);
    }

    #[test]
    fn a_failing_runner_is_an_error() {
        let cancelled = install(Kind::Rpm, b"test", |_, _| Ok(Some(126)));
        assert!(cancelled.unwrap_err().contains("cancelada"));
        let missing = install(Kind::Deb, b"test", |_, _| Err("pkexec: sumiu".into()));
        assert_eq!(missing, Err("pkexec: sumiu".to_string()));
    }
}
