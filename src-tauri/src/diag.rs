//! Modo diagnóstico: um log detalhado, em arquivo, para a pessoa mandar quando
//! algo quebra só na máquina dela. Desligado por padrão; desligado, nada é
//! escrito (nem o arquivo é criado).
//!
//! O que entra: os caminhos que mais quebram em campo — spawn de sessão, a
//! conexão SSH (argv sem segredo, código de saída, motivo da integração), as
//! mudanças de status do agente e os erros de IPC. O que nunca entra: conteúdo
//! de terminal/scrollback, env, senha, passphrase. Quem chama é responsável
//! por não passar esse conteúdo; mesmo assim toda linha passa pela redação do
//! app ([`crate::session::redact::redact`], princípio 10) antes do disco, tem
//! os caracteres de controle escapados e é cortada em [`MAX_LINE_CHARS`].
//!
//! O arquivo fica em `app_log_dir` do Tauri, com rotação simples: o atual
//! ([`FILE_NAME`]) e um anterior ([`OLD_FILE_NAME`]), cada um até
//! [`MAX_FILE_BYTES`].
//!
//! Para registrar, use a macro [`diag!`](crate::diag!) — o `format!` só roda
//! com o modo ligado.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;

/// A chave em `settings` (SQLite): `"true"` liga; ausente ou outra coisa, desligado.
pub const KEY_ENABLED: &str = "diagnostic.enabled";
pub const FILE_NAME: &str = "tyba-diagnostico.log";
pub const OLD_FILE_NAME: &str = "tyba-diagnostico.1.log";
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Teto de uma linha (em caracteres), depois da redação: um stderr gigante
/// não come o arquivo.
pub const MAX_LINE_CHARS: usize = 4096;

/// O log em si. Um só no app ([`global`]); instâncias próprias nos testes.
pub struct DiagLog {
    enabled: AtomicBool,
    dir: Mutex<Option<PathBuf>>,
    max_bytes: u64,
}

impl DiagLog {
    pub const fn new(max_bytes: u64) -> Self {
        Self {
            enabled: AtomicBool::new(false),
            dir: Mutex::new(None),
            max_bytes,
        }
    }

    pub fn set_dir(&self, dir: PathBuf) {
        *self.dir.lock() = Some(dir);
    }

    pub fn dir(&self) -> Option<PathBuf> {
        self.dir.lock().clone()
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Liga ou desliga. A linha de ligar/desligar vai ao arquivo enquanto o
    /// modo está ligado, para o log dizer onde começa e onde acaba. A flag
    /// muda dentro do lock do arquivo: uma escrita em curso termina antes, e
    /// nenhuma entra depois da linha de "desligado".
    pub fn set_enabled(&self, on: bool) {
        let dir = self.dir.lock();
        if on {
            self.enabled.store(true, Ordering::Relaxed);
            Self::write_locked(
                dir.as_deref(),
                self.max_bytes,
                "diag",
                &format!(
                    "modo diagnóstico ligado — TYBA {} ({} {})",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ),
            );
        } else {
            if self.enabled() {
                Self::write_locked(
                    dir.as_deref(),
                    self.max_bytes,
                    "diag",
                    "modo diagnóstico desligado",
                );
            }
            self.enabled.store(false, Ordering::Relaxed);
        }
    }

    /// Uma linha no arquivo, já redigida. Desligado ou sem pasta: nada.
    /// Erro de disco é engolido — log de diagnóstico nunca derruba o app.
    pub fn write(&self, target: &str, message: &str) {
        if !self.enabled() {
            return;
        }
        let dir = self.dir.lock();
        // Reconfere com o lock: um `set_enabled(false)` pode ter passado
        // entre a primeira olhada e o lock.
        if !self.enabled() {
            return;
        }
        Self::write_locked(dir.as_deref(), self.max_bytes, target, message);
    }

    fn write_locked(dir: Option<&Path>, max_bytes: u64, target: &str, message: &str) {
        let Some(dir) = dir else {
            return;
        };
        let line = format_line(&chrono::Utc::now(), target, message);
        let _ = append_rotating(dir, &line, max_bytes);
    }
}

/// `2026-12-16T12:00:00.000Z [alvo] mensagem\n`, com a mensagem redigida,
/// sem controle e cortada.
fn format_line(now: &chrono::DateTime<chrono::Utc>, target: &str, message: &str) -> String {
    let clean = sanitize(&crate::session::redact::redact(message));
    format!(
        "{} [{}] {}\n",
        now.format("%Y-%m-%dT%H:%M:%S%.3fZ"),
        sanitize(target),
        clean
    )
}

/// Escapa o que quebraria a linha ou mexeria num terminal que abrir o arquivo
/// (quebra de linha, ESC…) e o que não se vê mas mexe no texto (U+2028/2029,
/// controles bidi como U+202E, zero-width: Zl, Zp e Cf pelo critério do
/// `tyba-redact`), e corta em [`MAX_LINE_CHARS`].
fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_LINE_CHARS));
    for (count, c) in s.chars().enumerate() {
        if count >= MAX_LINE_CHARS {
            out.push('…');
            break;
        }
        if c.is_control() || tyba_redact::invisible(c) {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// Acrescenta `line` ao arquivo atual; se passaria de `max_bytes`, o atual
/// vira o anterior (que é descartado) e a linha abre um arquivo novo.
fn append_rotating(dir: &Path, line: &str, max_bytes: u64) -> std::io::Result<()> {
    create_log_dir(dir)?;
    let current = dir.join(FILE_NAME);
    let len = fs::metadata(&current).map(|m| m.len()).unwrap_or(0);
    if len > 0 && len + line.len() as u64 > max_bytes {
        fs::rename(&current, dir.join(OLD_FILE_NAME))?;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    // Só o dono lê o log (como o `redact.key`); o arquivo novo da rotação
    // também nasce assim.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&current)?.write_all(line.as_bytes())
}

/// Cria a pasta dos logs; no Unix, `0700` (só o dono entra).
pub fn create_log_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Opções do `ssh` que levam valor (`ssh(1)`): o argumento seguinte, ou o
/// resto do mesmo (`-p22`), não é o destino.
const SSH_OPTS_WITH_VALUE: &str = "BbcDEeFIiJLlmOoPpQRSWw";

/// O argv do `ssh` para o log: o programa, as opções e o destino. O comando
/// remoto (tudo depois do destino) leva o nonce do Cano e o token da pasta
/// remota, então vira só o tamanho dele.
pub fn ssh_argv_for_log(argv: &[OsString]) -> String {
    let mut shown: Vec<String> = Vec::new();
    let mut args = argv.iter().map(|a| a.to_string_lossy());
    if let Some(program) = args.next() {
        shown.push(program.into_owned());
    }
    let mut value_next = false;
    let mut destination_found = false;
    for arg in args.by_ref() {
        if value_next {
            value_next = false;
            shown.push(arg.into_owned());
            continue;
        }
        if arg == "--" {
            shown.push(arg.into_owned());
            if let Some(dest) = args.next() {
                shown.push(dest.into_owned());
                destination_found = true;
            }
            break;
        }
        if let Some(flags) = arg.strip_prefix('-').filter(|f| !f.is_empty()) {
            if let Some(i) = flags.find(|c| SSH_OPTS_WITH_VALUE.contains(c)) {
                value_next = i + 1 == flags.len();
            }
            shown.push(arg.into_owned());
            continue;
        }
        shown.push(arg.into_owned());
        destination_found = true;
        break;
    }
    if destination_found {
        let remote: Vec<String> = args.map(|a| a.into_owned()).collect();
        if !remote.is_empty() {
            shown.push(format!(
                "<comando remoto: {} bytes>",
                remote.join(" ").len()
            ));
        }
    }
    format!("{shown:?}")
}

/// Teto de um trecho de saída (stderr do `ssh`) dentro de uma linha.
pub const MAX_SNIPPET_CHARS: usize = 500;

/// Um trecho de saída para o log: redigido ANTES do corte (cortar primeiro
/// poderia deixar metade de um segredo que a redação não reconhece mais),
/// sem espaço nas pontas e cortado em [`MAX_SNIPPET_CHARS`].
pub fn snippet(text: &str) -> String {
    let redacted = crate::session::redact::redact(text.trim());
    let mut out: String = redacted.chars().take(MAX_SNIPPET_CHARS).collect();
    if redacted.chars().count() > MAX_SNIPPET_CHARS {
        out.push('…');
    }
    out
}

/// `arg` com a pasta pessoal trocada por `~`: o caminho (do `-F` no `%TEMP%`
/// do Windows, de um `ssh` instalado no home) não leva o nome do usuário.
pub fn tilde(arg: &std::ffi::OsStr, home: Option<&Path>) -> OsString {
    let text = arg.to_string_lossy();
    match home.map(|h| h.to_string_lossy()).filter(|h| !h.is_empty()) {
        Some(h) => text.replace(h.as_ref(), "~").into(),
        None => text.into_owned().into(),
    }
}

/// `arg` com a pasta temporária do teste de conexão (`tmp_root`, onde mora o
/// `-F`) trocada por `<tmp>`. No Windows o `%TEMP%` pode vir em nome curto
/// 8.3 (`C:\Users\ALICE~1\…`), que o [`tilde`] não pega.
pub fn tmp(arg: &std::ffi::OsStr, tmp_root: &Path) -> OsString {
    let text = arg.to_string_lossy();
    let root = tmp_root.to_string_lossy();
    let root = root.trim_end_matches(['/', '\\']);
    if root.is_empty() {
        return text.into_owned().into();
    }
    text.replace(root, "<tmp>").into()
}

/// Um stderr do `ssh` para o log: home trocado por `~`, o hash do ControlPath
/// (`tyba-cm-<%C>`) de volta a `%C` e a digital do servidor (`SHA256:…`)
/// apagada, e então o [`snippet`].
pub fn ssh_stderr(text: &str, home: Option<&Path>) -> String {
    static CONTROL_PATH: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"tyba-cm-[0-9a-f]+").unwrap());
    static FINGERPRINT: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"SHA256:\S+").unwrap());
    let text = tilde(std::ffi::OsStr::new(text), home);
    let text = text.to_string_lossy();
    let text = CONTROL_PATH.replace_all(&text, "tyba-cm-%C");
    let text = FINGERPRINT.replace_all(&text, "SHA256:…");
    snippet(&text)
}

/// Milissegundos desde `started`, para as linhas de duração.
pub fn ms(started: std::time::Instant) -> u128 {
    started.elapsed().as_millis()
}

static GLOBAL: DiagLog = DiagLog::new(MAX_FILE_BYTES);

pub fn global() -> &'static DiagLog {
    &GLOBAL
}

/// No boot: a pasta de logs do app e o estado salvo.
pub fn init(dir: PathBuf, enabled: bool) {
    GLOBAL.set_dir(dir);
    if enabled {
        GLOBAL.set_enabled(true);
    }
}

pub fn enabled() -> bool {
    GLOBAL.enabled()
}

/// Prefira a macro [`diag!`](crate::diag!), que só formata com o modo ligado.
pub fn log(target: &str, message: &str) {
    GLOBAL.write(target, message);
}

/// O arquivo atual, se já existe; senão a pasta (para "Abrir pasta dos logs").
pub fn reveal_target() -> Option<PathBuf> {
    let dir = GLOBAL.dir()?;
    let file = dir.join(FILE_NAME);
    Some(if file.exists() { file } else { dir })
}

/// `diag!("ssh", "exit={code} alias={alias}")`: registra no log de
/// diagnóstico, se ligado. Nunca passe conteúdo de terminal, env, senha ou
/// passphrase — a redação é a rede, não o filtro.
#[macro_export]
macro_rules! diag {
    ($target:expr, $($arg:tt)*) => {
        if $crate::diag::enabled() {
            $crate::diag::log($target, &format!($($arg)*));
        }
    };
}

/// O log global ligado num tempdir, enquanto o valor viver. Um por vez (os
/// testes rodam em paralelo e o log é um só); ao sair, desliga.
#[cfg(test)]
pub(crate) struct TestCapture {
    dir: tempfile::TempDir,
    _turn: parking_lot::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl TestCapture {
    pub(crate) fn start() -> Self {
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock();
        let dir = tempfile::tempdir().unwrap();
        GLOBAL.set_dir(dir.path().to_path_buf());
        GLOBAL.set_enabled(true);
        Self { dir, _turn: turn }
    }

    pub(crate) fn text(&self) -> String {
        fs::read_to_string(self.dir.path().join(FILE_NAME)).unwrap_or_default()
    }
}

#[cfg(test)]
impl Drop for TestCapture {
    fn drop(&mut self) {
        GLOBAL.set_enabled(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(dir: &Path, name: &str) -> String {
        fs::read_to_string(dir.join(name)).unwrap_or_default()
    }

    // Fixtures sintéticas, montadas em tempo de execução (mesmo padrão do
    // `tyba-redact`): nenhuma chave real, nem literal que um scanner pegue.
    fn fake_sk() -> String {
        format!("sk-{}", "FAKE0".repeat(5))
    }
    fn fake_akia() -> String {
        format!("AKIA{}", "FAKE".repeat(4))
    }
    fn fake_jwt() -> String {
        format!(
            "eyJ{}.eyJ{}.{}",
            "hbGciOiJIUzI1NiJ9", "zdWIiOiJmYWtlIn0", "c2lnbmF0dXJlZmFrZQ"
        )
    }

    #[test]
    fn off_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let log = DiagLog::new(MAX_FILE_BYTES);
        log.set_dir(tmp.path().to_path_buf());
        log.write("session", "spawn id=1");
        assert!(!tmp.path().join(FILE_NAME).exists());
        // Ligar e desligar: o que vem depois de desligado também não entra.
        log.set_enabled(true);
        log.set_enabled(false);
        log.write("session", "depois de desligado");
        let text = read(tmp.path(), FILE_NAME);
        assert!(text.contains("ligado"));
        assert!(!text.contains("depois de desligado"));
    }

    #[test]
    fn secrets_are_redacted_before_the_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let log = DiagLog::new(MAX_FILE_BYTES);
        log.set_dir(tmp.path().to_path_buf());
        log.set_enabled(true);
        let (sk, akia, jwt) = (fake_sk(), fake_akia(), fake_jwt());
        log.write(
            "ipc",
            &format!("erro: key={sk} aws={akia} auth=Bearer {jwt}"),
        );
        let text = read(tmp.path(), FILE_NAME);
        assert!(text.contains("[ipc] erro: key=[REDACTED]"), "{text}");
        for secret in [&sk, &akia, &jwt] {
            assert!(!text.contains(secret.as_str()), "{text}");
        }
    }

    #[test]
    fn a_line_stays_one_line_without_control_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let log = DiagLog::new(MAX_FILE_BYTES);
        log.set_dir(tmp.path().to_path_buf());
        log.set_enabled(true);
        log.write("ssh", "stderr: a\nb\x1b[31m");
        let text = read(tmp.path(), FILE_NAME);
        let last = text.lines().last().unwrap();
        assert!(last.ends_with("stderr: a\\nb\\u{1b}[31m"), "{last}");
        assert!(!text.contains('\x1b'));
    }

    #[test]
    fn line_separators_bidi_and_zero_width_are_escaped() {
        let line = format_line(
            &chrono::Utc::now(),
            "ssh",
            "banner a\u{2028}b\u{2029}c\u{202E}d\u{2066}e\u{200B}f",
        );
        for c in ['\u{2028}', '\u{2029}', '\u{202E}', '\u{2066}', '\u{200B}'] {
            assert!(!line.contains(c), "{:X} em {line}", c as u32);
        }
        assert!(
            line.ends_with("banner a\\u{2028}b\\u{2029}c\\u{202e}d\\u{2066}e\\u{200b}f\n"),
            "{line}"
        );
        assert_eq!(line.lines().count(), 1);
    }

    #[test]
    fn nothing_lands_after_the_off_line() {
        use std::sync::atomic::AtomicBool as Flag;
        use std::sync::Arc;
        let tmp = tempfile::tempdir().unwrap();
        let log = Arc::new(DiagLog::new(MAX_FILE_BYTES));
        log.set_dir(tmp.path().to_path_buf());
        log.set_enabled(true);
        let stop = Arc::new(Flag::new(false));
        let writers: Vec<_> = (0..4)
            .map(|_| {
                let (log, stop) = (Arc::clone(&log), Arc::clone(&stop));
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        log.write("pty", "escrita concorrente");
                    }
                })
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(20));
        log.set_enabled(false);
        std::thread::sleep(std::time::Duration::from_millis(20));
        stop.store(true, Ordering::Relaxed);
        for w in writers {
            w.join().unwrap();
        }
        let text = read(tmp.path(), FILE_NAME);
        let last = text.lines().last().unwrap();
        assert!(last.ends_with("modo diagnóstico desligado"), "{last}");
    }

    #[cfg(unix)]
    #[test]
    fn folder_is_0700_and_files_0600_even_after_rotation() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("logs");
        let log = DiagLog::new(1024);
        log.set_dir(dir.clone());
        log.set_enabled(true);
        for i in 0..100 {
            log.write("pty", &format!("linha {i:03} {}", "x".repeat(40)));
        }
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert!(dir.join(OLD_FILE_NAME).exists());
        assert_eq!(mode(&dir.join(FILE_NAME)), 0o600);
        assert_eq!(mode(&dir.join(OLD_FILE_NAME)), 0o600);
    }

    #[test]
    fn ssh_argv_keeps_options_and_destination_not_the_remote_command() {
        let argv: Vec<OsString> = [
            "/usr/bin/ssh",
            "-t",
            "-L",
            "8080:localhost:80",
            "-p2222",
            "-oServerAliveInterval=5",
            "--",
            "meu-host",
            "exec tmux new -s tyba-NONCEFAKE0000 /tmp/tyba-TOKENFAKE",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let remote_len = argv[8].len();
        let shown = ssh_argv_for_log(&argv);
        assert_eq!(
            shown,
            format!(
                "[\"/usr/bin/ssh\", \"-t\", \"-L\", \"8080:localhost:80\", \"-p2222\", \
                 \"-oServerAliveInterval=5\", \"--\", \"meu-host\", \
                 \"<comando remoto: {remote_len} bytes>\"]"
            )
        );
        assert!(!shown.contains("NONCEFAKE") && !shown.contains("TOKENFAKE"));
        // Sem `--`: o primeiro argumento que não é opção nem valor é o destino.
        let argv: Vec<OsString> = ["ssh", "-p", "22", "host", "ls", "-la"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert_eq!(
            ssh_argv_for_log(&argv),
            r#"["ssh", "-p", "22", "host", "<comando remoto: 6 bytes>"]"#
        );
    }

    #[test]
    fn tilde_hides_the_home_folder() {
        let home = Path::new("/home/fulano");
        assert_eq!(
            tilde(
                std::ffi::OsStr::new("/home/fulano/.local/bin/ssh"),
                Some(home)
            ),
            OsString::from("~/.local/bin/ssh")
        );
        assert_eq!(
            tilde(std::ffi::OsStr::new("/usr/bin/ssh"), None),
            OsString::from("/usr/bin/ssh")
        );
    }

    #[test]
    fn ssh_stderr_hides_the_expanded_control_path() {
        let home = Path::new("/home/alice");
        let out = ssh_stderr(
            "Control socket connect(/home/alice/.ssh/tyba-cm-0a1b2c3d4e5f60718293a4b5c6d7e8f901234567): No such file or directory\n",
            Some(home),
        );
        assert_eq!(
            out,
            "Control socket connect(~/.ssh/tyba-cm-%C): No such file or directory"
        );
        assert!(!out.contains("alice"), "{out}");
    }

    #[test]
    fn ssh_stderr_hides_the_server_fingerprint_and_known_hosts_path() {
        let home = Path::new("/home/alice");
        let stderr = "@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@\n\
             The fingerprint for the ED25519 key sent by the remote host is\n\
             SHA256:AbCdEfGhIjKlMnOpQrStUvWxYz0123456789FakeFp+/x.\n\
             Offending ED25519 key in /home/alice/.ssh/known_hosts:7\n\
             Host key for 192.0.2.10 has changed and you have requested strict checking.";
        let out = ssh_stderr(stderr, Some(home));
        assert!(!out.contains("AbCdEf"), "{out}");
        assert!(out.contains("SHA256:…"), "{out}");
        assert!(out.contains("in ~/.ssh/known_hosts:7"), "{out}");
        assert!(!out.contains("alice"), "{out}");
    }

    #[test]
    fn tmp_hides_a_short_8_3_temp_folder() {
        let root = Path::new(r"C:\Users\ALICE~1\AppData\Local\Temp\");
        let arg =
            std::ffi::OsStr::new(r"C:\Users\ALICE~1\AppData\Local\Temp\tyba-test-0123\config");
        assert_eq!(
            tmp(arg, root),
            OsString::from(r"<tmp>\tyba-test-0123\config")
        );
        let root = Path::new("/tmp/alice-tmp");
        assert_eq!(
            tmp(
                std::ffi::OsStr::new("/tmp/alice-tmp/tyba-test-0123/config"),
                root
            ),
            OsString::from("<tmp>/tyba-test-0123/config")
        );
        assert_eq!(
            tmp(std::ffi::OsStr::new("/usr/bin/ssh"), Path::new("/")),
            OsString::from("/usr/bin/ssh")
        );
    }

    #[test]
    fn snippet_redacts_before_cutting() {
        // O segredo atravessa o corte: cortado antes, sobraria um pedaço
        // curto demais para a redação reconhecer.
        let sk = fake_sk();
        let text = format!("{} {sk}", "x".repeat(MAX_SNIPPET_CHARS - 10));
        let out = snippet(&text);
        assert!(!out.contains("sk-FAKE"), "{out}");
        assert!(out.ends_with('…'), "{out}");
        assert!(out.chars().count() <= MAX_SNIPPET_CHARS + 1);
    }

    #[test]
    fn a_huge_line_is_cut() {
        let line = format_line(&chrono::Utc::now(), "x", &"a".repeat(MAX_LINE_CHARS * 2));
        assert!(line.chars().count() < MAX_LINE_CHARS + 64);
        assert!(line.ends_with("…\n"));
    }

    #[test]
    fn rotates_by_size_keeping_one_old_file() {
        let tmp = tempfile::tempdir().unwrap();
        let log = DiagLog::new(1024);
        log.set_dir(tmp.path().to_path_buf());
        log.set_enabled(true);
        for i in 0..200 {
            log.write("pty", &format!("linha {i:03} {}", "x".repeat(40)));
        }
        let current = fs::metadata(tmp.path().join(FILE_NAME)).unwrap().len();
        let old = fs::metadata(tmp.path().join(OLD_FILE_NAME)).unwrap().len();
        assert!(current <= 1024, "{current}");
        assert!(old <= 1024, "{old}");
        // Só os dois arquivos, e a última linha no atual.
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
        assert!(read(tmp.path(), FILE_NAME).contains("linha 199"));
        assert!(!read(tmp.path(), FILE_NAME).contains("linha 000"));
        assert!(!read(tmp.path(), OLD_FILE_NAME).contains("linha 000"));
    }
}
