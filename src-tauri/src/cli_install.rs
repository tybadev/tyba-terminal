//! Configurações › CLI: o `tyba` fora dos panes, em `~/.local/bin/tyba`.
//!
//! O que se instala é um script `sh` pequeno, não um link direto para o
//! binário do app: o binário só vira CLI com um subcomando conhecido, e
//! `tyba` sem argumento (ou com um erro de digitação) abriria uma segunda
//! instância do app presa ao terminal. O script chama `<app> _cli "$@"`,
//! como o wrapper do pane (`session/tyba-cli-wrapper.sh`), mas com o
//! caminho do app escrito nele em vez de `TYBA_BIN` (que só existe no pane).
//! O `_cli` acha o app pelo socket de controle de caminho fixo por usuário
//! ([`crate::cli::resolve_control_socket_path`]).
//!
//! Segurança: pôr o `tyba` no PATH não abre acesso novo. O socket de
//! controle já aceita qualquer processo do mesmo uid (conferido por peer
//! cred), e qualquer processo desse uid já podia rodar `<app> _cli`.
//! Nunca `sudo`: tudo fica na home do usuário.
//!
//! O TYBA não edita o rc do shell: só diz qual linha acrescentar.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// A linha que marca o script como nosso: só esse o TYBA troca ou apaga.
const MARKER: &str = "# tyba-cli: installed by TYBA (Settings > CLI).";
/// A linha com o caminho do app, entre aspas simples de shell.
const APP_VAR: &str = "TYBA_APP=";
/// Quanto ler de um `tyba` que já está lá para decidir de quem é: o nosso
/// tem bem menos; um binário grande de outro não precisa ser lido inteiro.
const SNIFF_BYTES: usize = 4096;

/// O `~/.local/bin/tyba`, do ponto de vista deste app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CommandState {
    /// Windows: o wrapper do CLI só existe no unix.
    Unsupported,
    NotInstalled,
    /// Nosso e chama este app.
    Installed,
    /// Nosso, mas chama outro TYBA que existe (ex.: o TYBA Dev).
    OtherApp {
        target: String,
    },
    /// Nosso, mas o app que ele chama não existe mais (app movido, apagado).
    Broken {
        target: String,
    },
    /// Um `tyba` que não fomos nós que pusemos (arquivo, link, pasta).
    Foreign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillState {
    /// Nem Claude Code nem Codex têm a pasta de config.
    NoAgent,
    NotInstalled,
    /// Todo agente presente tem o `SKILL.md` que o `tyba skill` escreveu.
    Installed,
}

/// A linha que põe `~/.local/bin` no PATH, no shell de login detectado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PathHint {
    /// `zsh`, `bash`, `fish` ou `None` (outro shell: a linha `export` serve
    /// para qualquer sh).
    pub shell: Option<String>,
    pub line: String,
    /// O arquivo onde a linha vai, com `~`: `None` num shell desconhecido.
    pub rc_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CliInstallReport {
    pub command: CommandState,
    /// `~/.local/bin` está no PATH do shell de login.
    pub on_path: bool,
    pub path_hint: PathHint,
    pub skill: SkillState,
}

/// `~/.local/bin`.
pub fn bin_dir(home: &Path) -> PathBuf {
    home.join(".local").join("bin")
}

/// O binário que o script deve chamar: o do app rodando. No AppImage o
/// `current_exe` mora num mount temporário que some ao fechar; o arquivo
/// de verdade vem em `APPIMAGE`.
pub fn app_binary() -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        if let Some(image) = std::env::var_os("APPIMAGE").map(PathBuf::from) {
            if image.is_absolute() {
                return Some(image);
            }
        }
    }
    std::env::current_exe().ok()
}

/// O conteúdo do script para `app`. `None` se o caminho tem quebra de linha
/// (não cabe na linha que [`parse_target`] lê).
pub fn script_for(app: &Path) -> Option<String> {
    let app = app.to_str()?;
    if app.contains('\n') || app.contains('\r') {
        return None;
    }
    let quoted = format!("'{}'", app.replace('\'', r"'\''"));
    Some(format!(
        "#!/bin/sh\n\
         {MARKER}\n\
         # Remove it there, or delete this file. It runs the TYBA app's own CLI,\n\
         # which talks to the running app over its per-user control socket.\n\
         {APP_VAR}{quoted}\n\
         if [ -x \"$TYBA_APP\" ]; then\n\
         \x20 exec \"$TYBA_APP\" _cli \"$@\"\n\
         fi\n\
         echo \"tyba: TYBA is no longer at $TYBA_APP; reinstall the command in Settings > CLI\" >&2\n\
         exit 4\n"
    ))
}

/// O caminho do app gravado num script nosso.
fn parse_target(script: &str) -> Option<PathBuf> {
    let quoted = script.lines().find_map(|l| l.strip_prefix(APP_VAR))?;
    let inner = quoted.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(PathBuf::from(inner.replace(r"'\''", "'")))
}

/// O conteúdo de `path` se for um script nosso; `None` se não for (ou não
/// der para ler). Link nunca é nosso: o TYBA só grava arquivo.
fn read_ours(path: &Path) -> Option<String> {
    use std::io::Read;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let mut head = Vec::with_capacity(SNIFF_BYTES);
    std::fs::File::open(path)
        .ok()?
        .take(SNIFF_BYTES as u64)
        .read_to_end(&mut head)
        .ok()?;
    let text = String::from_utf8(head).ok()?;
    (text.starts_with("#!/bin/sh\n") && text.lines().any(|l| l == MARKER)).then_some(text)
}

/// O estado de `<bin_dir>/tyba` para o app em `app`.
pub fn command_state(bin_dir: &Path, app: &Path) -> CommandState {
    let file = bin_dir.join("tyba");
    if std::fs::symlink_metadata(&file).is_err() {
        return CommandState::NotInstalled;
    }
    let Some(target) = read_ours(&file).and_then(|s| parse_target(&s)) else {
        return CommandState::Foreign;
    };
    if target == app {
        return CommandState::Installed;
    }
    let shown = target.display().to_string();
    if target.is_file() {
        CommandState::OtherApp { target: shown }
    } else {
        CommandState::Broken { target: shown }
    }
}

/// `dir` aparece no PATH (`:`-separado), com ou sem `/` no fim.
pub fn path_contains(path: &str, dir: &Path) -> bool {
    let want = dir.to_string_lossy();
    let want = want.trim_end_matches('/');
    std::env::split_paths(path).any(|p| p.to_string_lossy().trim_end_matches('/') == want)
}

/// A linha certa para o shell (`$SHELL`) e o rc onde ela vai.
pub fn path_hint(shell: Option<&str>) -> PathHint {
    let name = shell
        .and_then(|s| Path::new(s).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let export = r#"export PATH="$HOME/.local/bin:$PATH""#.to_string();
    let (shell, line, rc_file) = match name {
        "zsh" => (Some("zsh"), export, Some("~/.zshrc")),
        // O bash de login do macOS lê o `.bash_profile`, não o `.bashrc`.
        "bash" if cfg!(target_os = "macos") => (Some("bash"), export, Some("~/.bash_profile")),
        "bash" => (Some("bash"), export, Some("~/.bashrc")),
        "fish" => (
            Some("fish"),
            "fish_add_path ~/.local/bin".to_string(),
            Some("~/.config/fish/config.fish"),
        ),
        _ => (None, export, None),
    };
    PathHint {
        shell: shell.map(str::to_string),
        line,
        rc_file: rc_file.map(str::to_string),
    }
}

/// Grava o script em `<bin_dir>/tyba` (cria a pasta). Recusa por cima de um
/// `tyba` que não é nosso.
pub fn install(bin_dir: &Path, app: &Path) -> Result<(), String> {
    if command_state(bin_dir, app) == CommandState::Foreign {
        return Err(format!(
            "{} já existe e não foi o TYBA que pôs; nada foi mudado",
            bin_dir.join("tyba").display()
        ));
    }
    let script = script_for(app).ok_or("o caminho do app não cabe no script")?;
    std::fs::create_dir_all(bin_dir).map_err(|e| format!("{}: {e}", bin_dir.display()))?;
    // Arquivo novo ao lado e `rename`: quem roda `tyba` no meio nunca vê um
    // script pela metade.
    let tmp = bin_dir.join(format!(".tyba.{}.tmp", std::process::id()));
    let written = std::fs::write(&tmp, script)
        .and_then(|()| set_executable(&tmp))
        .and_then(|()| std::fs::rename(&tmp, bin_dir.join("tyba")));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", bin_dir.join("tyba").display()));
    }
    Ok(())
}

/// Apaga `<bin_dir>/tyba` só se for nosso (de qualquer TYBA).
pub fn uninstall(bin_dir: &Path) -> Result<(), String> {
    let file = bin_dir.join("tyba");
    if std::fs::symlink_metadata(&file).is_err() {
        return Ok(());
    }
    if read_ours(&file).is_none() {
        return Err(format!(
            "{} não foi o TYBA que pôs; nada foi apagado",
            file.display()
        ));
    }
    std::fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))
}

#[cfg(unix)]
fn set_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// O estado da skill nas pastas `(agente, home)` de [`crate::cli::skill_homes`].
pub fn skill_state(homes: &[(&str, PathBuf)]) -> SkillState {
    let present: Vec<&PathBuf> = homes
        .iter()
        .map(|(_, h)| h)
        .filter(|h| h.is_dir())
        .collect();
    if present.is_empty() {
        return SkillState::NoAgent;
    }
    let ours = |home: &&PathBuf| {
        std::fs::read_to_string(home.join("skills").join("tyba").join("SKILL.md"))
            .is_ok_and(|s| crate::cli::is_our_skill(&s))
    };
    if present.iter().all(ours) {
        SkillState::Installed
    } else {
        SkillState::NotInstalled
    }
}

// ============================ o app de verdade ============================

/// As pastas da skill como o agente as vê: `CLAUDE_CONFIG_DIR`/`CODEX_HOME`
/// do shell de login (o app aberto pelo Finder não as tem), senão do processo.
pub fn live_skill_homes() -> Vec<(&'static str, PathBuf)> {
    let login = crate::shell_path::login_shell_vars().unwrap_or_default();
    crate::cli::skill_homes(
        |k| login.get(k).cloned().or_else(|| std::env::var(k).ok()),
        crate::ssh::home_dir(),
    )
}

/// O relatório inteiro. Lê o PATH do shell de login agora, sem cache (até
/// 3 s): quem acabou de pôr a linha no rc quer ver "Instalado" ao voltar.
pub fn status() -> CliInstallReport {
    let skill = skill_state(&live_skill_homes());
    let shell = std::env::var("SHELL").ok();
    let path_hint = path_hint(shell.as_deref());
    let (Some(home), Some(app), true) = (crate::ssh::home_dir(), app_binary(), cfg!(unix)) else {
        return CliInstallReport {
            command: CommandState::Unsupported,
            on_path: false,
            path_hint,
            skill,
        };
    };
    let dir = bin_dir(&home);
    let path = crate::shell_path::login_path_now()
        .or_else(|| crate::shell_path::login_env().path)
        .unwrap_or_default();
    CliInstallReport {
        command: command_state(&dir, &app),
        on_path: path_contains(&path, &dir),
        path_hint,
        skill,
    }
}

pub fn install_live() -> Result<(), String> {
    if !cfg!(unix) {
        return Err("o comando tyba no sistema ainda não existe no Windows".into());
    }
    let home = crate::ssh::home_dir().ok_or("sem HOME")?;
    let app = app_binary().ok_or("não achei o binário do TYBA")?;
    install(&bin_dir(&home), &app)
}

pub fn uninstall_live() -> Result<(), String> {
    let home = crate::ssh::home_dir().ok_or("sem HOME")?;
    uninstall(&bin_dir(&home))
}

/// `tyba skill install`, pelo botão. A saída de erro do CLI (em inglês) vai
/// para a mensagem.
pub fn install_skill_live() -> Result<(), String> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    match crate::cli::install_skill(&live_skill_homes(), &mut out, &mut err) {
        0 => Ok(()),
        _ => Err(String::from_utf8_lossy(&err).trim().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_in(dir: &Path, name: &str) -> PathBuf {
        let app = dir.join(name);
        std::fs::write(&app, "binário").unwrap();
        app
    }

    #[test]
    fn sem_arquivo_e_nao_instalado() {
        let tmp = tempfile::tempdir().unwrap();
        let app = app_in(tmp.path(), "tyba-app");
        assert_eq!(
            command_state(&tmp.path().join("bin"), &app),
            CommandState::NotInstalled
        );
    }

    #[test]
    fn instalar_cria_a_pasta_e_fica_nosso() {
        let tmp = tempfile::tempdir().unwrap();
        let app = app_in(tmp.path(), "tyba-app");
        let bin = tmp.path().join(".local/bin");
        install(&bin, &app).unwrap();
        assert_eq!(command_state(&bin, &app), CommandState::Installed);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(bin.join("tyba"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        // Só o script: nenhum temporário sobrou.
        assert_eq!(std::fs::read_dir(&bin).unwrap().count(), 1);
    }

    #[test]
    fn caminho_com_aspas_e_espaco_volta_igual() {
        let tmp = tempfile::tempdir().unwrap();
        let app = app_in(tmp.path(), "it's TYBA");
        let bin = tmp.path().join("bin");
        install(&bin, &app).unwrap();
        assert_eq!(command_state(&bin, &app), CommandState::Installed);
    }

    #[test]
    fn de_outro_nunca_e_tocado() {
        let tmp = tempfile::tempdir().unwrap();
        let app = app_in(tmp.path(), "tyba-app");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("tyba"), "#!/bin/sh\necho outro tyba\n").unwrap();
        assert_eq!(command_state(&bin, &app), CommandState::Foreign);
        assert!(install(&bin, &app).is_err());
        assert!(uninstall(&bin).is_err());
        assert_eq!(
            std::fs::read_to_string(bin.join("tyba")).unwrap(),
            "#!/bin/sh\necho outro tyba\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn link_e_de_outro_mesmo_apontando_para_o_app() {
        let tmp = tempfile::tempdir().unwrap();
        let app = app_in(tmp.path(), "tyba-app");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(&app, bin.join("tyba")).unwrap();
        assert_eq!(command_state(&bin, &app), CommandState::Foreign);
        assert!(uninstall(&bin).is_err());
        assert!(bin.join("tyba").exists());
    }

    #[test]
    fn app_que_sumiu_e_quebrado_e_reinstalar_conserta() {
        let tmp = tempfile::tempdir().unwrap();
        let old = app_in(tmp.path(), "old-app");
        let bin = tmp.path().join("bin");
        install(&bin, &old).unwrap();
        std::fs::remove_file(&old).unwrap();
        let app = app_in(tmp.path(), "new-app");
        assert_eq!(
            command_state(&bin, &app),
            CommandState::Broken {
                target: old.display().to_string()
            }
        );
        install(&bin, &app).unwrap();
        assert_eq!(command_state(&bin, &app), CommandState::Installed);
    }

    #[test]
    fn nosso_para_outro_tyba_que_existe() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = app_in(tmp.path(), "tyba-dev");
        let app = app_in(tmp.path(), "tyba");
        let bin = tmp.path().join("bin");
        install(&bin, &dev).unwrap();
        assert_eq!(
            command_state(&bin, &app),
            CommandState::OtherApp {
                target: dev.display().to_string()
            }
        );
    }

    #[test]
    fn remover_apaga_so_o_nosso() {
        let tmp = tempfile::tempdir().unwrap();
        let app = app_in(tmp.path(), "tyba-app");
        let bin = tmp.path().join("bin");
        uninstall(&bin).unwrap();
        install(&bin, &app).unwrap();
        uninstall(&bin).unwrap();
        assert_eq!(command_state(&bin, &app), CommandState::NotInstalled);
    }

    #[test]
    fn fora_do_path() {
        let bin = Path::new("/Users/x/.local/bin");
        assert!(!path_contains("/usr/bin:/bin:/opt/homebrew/bin", bin));
        assert!(path_contains("/usr/bin:/Users/x/.local/bin:/bin", bin));
        assert!(path_contains("/Users/x/.local/bin/", bin));
        assert!(!path_contains("/Users/x/.local/bin2", bin));
        assert!(!path_contains("", bin));
    }

    #[test]
    fn linha_do_shell() {
        let zsh = path_hint(Some("/bin/zsh"));
        assert_eq!(zsh.line, r#"export PATH="$HOME/.local/bin:$PATH""#);
        assert_eq!(zsh.rc_file.as_deref(), Some("~/.zshrc"));
        let fish = path_hint(Some("/opt/homebrew/bin/fish"));
        assert_eq!(fish.line, "fish_add_path ~/.local/bin");
        assert_eq!(fish.rc_file.as_deref(), Some("~/.config/fish/config.fish"));
        let bash = path_hint(Some("/bin/bash"));
        assert_eq!(bash.shell.as_deref(), Some("bash"));
        assert!(bash.line.starts_with("export PATH="));
        let other = path_hint(Some("/usr/bin/nu"));
        assert_eq!((other.shell, other.rc_file), (None, None));
        assert_eq!(path_hint(None).shell, None);
    }

    #[cfg(unix)]
    #[test]
    fn script_chama_o_cli_do_app() {
        // O script de verdade, rodando: chama `<app> _cli <args>`.
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("fake app");
        std::fs::write(&app, "#!/bin/sh\nprintf '%s|' \"$@\"\n").unwrap();
        set_executable(&app).unwrap();
        let bin = tmp.path().join("bin");
        install(&bin, &app).unwrap();
        let out = std::process::Command::new(bin.join("tyba"))
            .args(["ls", "--json"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "_cli|ls|--json|");
        std::fs::remove_file(&app).unwrap();
        let out = std::process::Command::new(bin.join("tyba"))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(4));
    }

    #[test]
    fn skill() {
        let tmp = tempfile::tempdir().unwrap();
        let claude = tmp.path().join(".claude");
        let codex = tmp.path().join(".codex");
        let homes = vec![("claude", claude.clone()), ("codex", codex.clone())];
        assert_eq!(skill_state(&homes), SkillState::NoAgent);
        std::fs::create_dir_all(&claude).unwrap();
        assert_eq!(skill_state(&homes), SkillState::NotInstalled);
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(crate::cli::install_skill(&homes, &mut out, &mut err), 0);
        assert_eq!(skill_state(&homes), SkillState::Installed);
        // Codex aparece depois: falta nele.
        std::fs::create_dir_all(&codex).unwrap();
        assert_eq!(skill_state(&homes), SkillState::NotInstalled);
    }
}
