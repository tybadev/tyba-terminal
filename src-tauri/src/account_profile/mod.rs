//! Perfis de conta (v2.1): duas contas do Claude, do Codex e do GitHub no
//! mesmo TYBA, cada uma na sua pasta de config.
//!
//! Um perfil é um conjunto de variáveis de ambiente aplicado no spawn da
//! sessão local (shell e agente aberto pelo TYBA) cuja pasta casa com um dos
//! padrões dele ([`resolve`]). O agente continua livre (princípio 4) e nasce
//! com o env do perfil (princípio 6). É separação de contas, não isolamento:
//! os perfis rodam com o mesmo usuário do SO.
//!
//! **Não confundir com [`crate::profile`]**, que separa o build de dev do
//! instalado.
//!
//! Pasta do perfil: `~/<HOME_DIR>/profiles/<id>/`, modo 0700, com `claude/`,
//! `codex/`, `gh/`, o `gitconfig` gerado e, com acesso por SSH, `ssh_config`
//! e `ssh/id_ed25519`. `claude/`, `codex/` e `gh/` nascem vazias: nada da
//! config do dono (instruções, skills, plugins, settings) entra nelas. A cada
//! spawn o [`shared`] só desfaz os links e as cópias que a 2.1 deixou.

pub mod accounts;
pub mod env;
pub mod follow;
pub mod gitconfig;
pub mod hook;
pub mod resolve;
pub mod shared;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::AppError;

/// Sem payload: a tela relê `list_account_profiles`.
pub const EVENT_CHANGED: &str = "account_profiles_changed";

/// Teto do nome, em caracteres.
pub const NAME_MAX: usize = 40;

/// As seis cores do quadro.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileColor {
    Blue,
    Green,
    Amber,
    Red,
    Violet,
    Cyan,
}

impl ProfileColor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blue => "blue",
            Self::Green => "green",
            Self::Amber => "amber",
            Self::Red => "red",
            Self::Violet => "violet",
            Self::Cyan => "cyan",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [
            Self::Blue,
            Self::Green,
            Self::Amber,
            Self::Red,
            Self::Violet,
            Self::Cyan,
        ]
        .into_iter()
        .find(|c| c.as_str() == raw)
    }
}

/// Como o git do perfil fala com o GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitAccess {
    /// https com o `gh` do perfil como credential helper (padrão).
    #[default]
    HttpsGh,
    /// Chave SSH do próprio perfil, por `core.sshCommand`.
    Ssh,
}

impl GitAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HttpsGh => "https_gh",
            Self::Ssh => "ssh",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "https_gh" => Some(Self::HttpsGh),
            "ssh" => Some(Self::Ssh),
            _ => None,
        }
    }
}

/// O perfil como o core o guarda. Os valores de `vars` podem ser segredo:
/// nunca vão para log, evento nem scrollback (princípio 10), e a tela só
/// recebe os nomes ([`AccountProfileView`]). O `Debug` é à mão por isso.
#[derive(Clone, PartialEq, Eq)]
pub struct AccountProfile {
    /// Slug estável gerado do nome na criação; nunca muda.
    pub id: String,
    pub name: String,
    pub color: ProfileColor,
    /// Padrões como o dono digitou: `~/acme/*`, `~/clients/acme-*`.
    pub folders: Vec<String>,
    pub git_access: GitAccess,
    pub git_name: Option<String>,
    pub git_email: Option<String>,
    pub vars: Vec<(String, String)>,
}

impl std::fmt::Debug for AccountProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let vars: Vec<(&str, &str)> = self
            .vars
            .iter()
            .map(|(name, value)| (name.as_str(), if value.is_empty() { "" } else { "***" }))
            .collect();
        f.debug_struct("AccountProfile")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("color", &self.color)
            .field("folders", &self.folders)
            .field("git_access", &self.git_access)
            .field("git_name", &self.git_name)
            .field("git_email", &self.git_email)
            .field("vars", &vars)
            .finish()
    }
}

/// Id que pode virar nome de pasta: o charset do [`slug`]. Id de banco
/// adulterado (`../..`) nunca chega a [`AccountProfile::dir`] nem ao delete.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Marca do perfil numa sessão (aba, lateral, ⌘T).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileRef {
    pub id: String,
    pub name: String,
    pub color: ProfileColor,
}

impl AccountProfile {
    pub fn to_ref(&self) -> ProfileRef {
        ProfileRef {
            id: self.id.clone(),
            name: self.name.clone(),
            color: self.color,
        }
    }

    /// A pasta do perfil (`<home>/<HOME_DIR>/profiles/<id>`).
    pub fn dir(&self, home: &Path) -> PathBuf {
        profiles_root(home).join(&self.id)
    }

    /// A pasta onde a aba de login abre: a base do primeiro padrão, se
    /// existir, ou a home.
    pub fn login_dir(&self, home: &Path) -> PathBuf {
        self.folders
            .first()
            .and_then(|raw| resolve::Pattern::parse(raw, home).ok())
            .map(|p| p.anchor().to_path_buf())
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(|| home.to_path_buf())
    }
}

/// O env completo em que as consultas e o logout rodam: o do shell de login
/// (sem resposta dele, o do processo), com o PATH de login e o perfil por
/// cima.
pub fn command_env(profile: &AccountProfile) -> std::collections::HashMap<String, String> {
    let mut base =
        crate::shell_path::login_shell_vars().unwrap_or_else(|| std::env::vars().collect());
    base.insert("PATH".into(), crate::shell_path::agent_path());
    let profile_env = env::profile_env(profile, &|k| base.get(k).cloned());
    env::apply_to_map(&mut base, &profile_env);
    base
}

/// A pasta do Claude de uma sessão: a do perfil dela (`CLAUDE_CONFIG_DIR`),
/// ou `~/.claude` sem perfil. É onde moram `projects/` (transcripts, para
/// retomar) e `sessions/` (o registro pid→conversa).
pub fn claude_dir(profile: Option<&ProfileRef>, home: &Path) -> PathBuf {
    match profile.filter(|p| valid_id(&p.id)) {
        Some(p) => profiles_root(home).join(&p.id).join("claude"),
        None => home.join(".claude"),
    }
}

/// Prazo de cada comando do `claude` na instalação do plugin num perfil.
pub const PLUGIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Instala o plugin do TYBA no Claude de um perfil recém-criado (dono,
/// 2026-12-29). O perfil nasce sem a config do dono, e sem o plugin um
/// `claude` cru num pane dele fica sem a recusa de merge e aprovação de
/// PR/MR. `install` recebe a pasta do Claude do perfil, já preparada. Quem
/// chama nunca falha a criação por um erro daqui: o chip do pane segue
/// oferecendo o clique.
///
/// Roda fora da thread que criou o perfil, então `still_exists` (o store)
/// é consultado aqui: perfil apagado nesse meio-tempo não é instalado e a
/// pasta dele não é recriada. Apagar o perfil com o `claude` já rodando
/// continua possível; não há trava entre os dois.
pub fn install_claude_plugin(
    profile: &AccountProfile,
    home: &Path,
    base: &dyn Fn(&str) -> Option<String>,
    still_exists: impl FnOnce() -> bool,
    install: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    // Sem id válido não há pasta de perfil, e instalar cairia na do dono.
    if !valid_id(&profile.id) {
        return Err("id de perfil inválido".into());
    }
    let is_dir = |dir: &Path| std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir());
    if !still_exists() || !is_dir(&profile.dir(home)) {
        return Err("o perfil não existe mais".into());
    }
    // A preparação do spawn, antes de o `claude` gravar: uma pasta que
    // sobrou de um perfil da 2.1 com o mesmo id pode ter `plugins` ou
    // `settings.json` ligados à config do dono, e a instalação escreveria
    // nela através do link.
    shared::prepare(profile, &|k| match k {
        "HOME" => home.to_str().map(str::to_string),
        _ => base(k),
    });
    let claude = profile.dir(home).join("claude");
    if !is_dir(&claude) {
        return Err("pasta do claude do perfil indisponível".into());
    }
    install(&claude)
}

/// Um comando do `claude` em nome de um perfil: só o `env` dado (o do
/// perfil, sem os tokens do dono), grupo próprio e prazo. Devolve a saída
/// padrão; código diferente de zero vira o stderr, redigido e cortado.
pub fn run_claude(
    argv: &[std::ffi::OsString],
    env: &std::collections::HashMap<String, String>,
    cwd: &Path,
    timeout: std::time::Duration,
) -> Result<String, String> {
    let (program, args) = argv.split_first().ok_or("comando vazio")?;
    let args: Vec<&str> = args
        .iter()
        .map(|a| a.to_str())
        .collect::<Option<_>>()
        .ok_or("argumento não é UTF-8")?;
    let out = accounts::run(Path::new(program), &args, env, cwd, timeout).ok_or_else(|| {
        format!(
            "claude não rodou ou não terminou em {}s",
            timeout.as_secs_f32()
        )
    })?;
    if out.exit != Some(0) {
        let msg: String = out.stderr.trim().chars().take(400).collect();
        return Err(crate::session::redact::redact(&msg).into_owned());
    }
    Ok(out.stdout)
}

pub fn profiles_root(home: &Path) -> PathBuf {
    home.join(crate::profile::HOME_DIR).join("profiles")
}

/// Uma variável como a tela a vê: o nome e se tem valor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VarView {
    pub name: String,
    pub has_value: bool,
}

/// O perfil para a tela: sem os valores das variáveis, com a pasta (`~`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountProfileView {
    pub id: String,
    pub name: String,
    pub color: ProfileColor,
    pub folders: Vec<String>,
    pub git_access: GitAccess,
    pub git_name: Option<String>,
    pub git_email: Option<String>,
    pub vars: Vec<VarView>,
    pub dir: String,
}

impl AccountProfileView {
    pub fn of(p: &AccountProfile) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            color: p.color,
            folders: p.folders.clone(),
            git_access: p.git_access,
            git_name: p.git_name.clone(),
            git_email: p.git_email.clone(),
            vars: p
                .vars
                .iter()
                .map(|(name, value)| VarView {
                    name: name.clone(),
                    has_value: !value.is_empty(),
                })
                .collect(),
            dir: format!("~/{}/profiles/{}", crate::profile::HOME_DIR, p.id),
        }
    }
}

/// Uma variável vinda da tela. `value: None` mantém o valor gravado (a tela
/// nunca recebe o valor, então não tem como devolvê-lo).
#[derive(Debug, Clone, Deserialize)]
pub struct VarInput {
    pub name: String,
    #[serde(default)]
    pub value: Option<String>,
}

/// O que a tela manda para gravar. Sem `id` cria; com `id` atualiza.
#[derive(Debug, Clone, Deserialize)]
pub struct AccountProfileInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub color: ProfileColor,
    #[serde(default)]
    pub folders: Vec<String>,
    #[serde(default)]
    pub git_access: GitAccess,
    #[serde(default)]
    pub git_name: Option<String>,
    #[serde(default)]
    pub git_email: Option<String>,
    #[serde(default)]
    pub vars: Vec<VarInput>,
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn optional_text(raw: Option<String>, what: &str) -> Result<Option<String>, AppError> {
    let Some(text) = raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if has_control(&text) {
        return Err(AppError::new("account_profile.git_identity_invalid").with("field", what));
    }
    Ok(Some(text))
}

/// Slug do nome: minúsculas ASCII, o resto vira `-`. Nome sem nenhuma letra
/// ASCII vira `perfil`. Único entre os `taken`, com `-2`, `-3`…
pub fn slug(name: &str, taken: &[&str]) -> String {
    let mut base = String::new();
    for c in name.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            base.push(c);
        } else if !base.ends_with('-') {
            base.push('-');
        }
    }
    let mut base: String = base.trim_matches('-').chars().take(32).collect();
    base = base.trim_end_matches('-').to_string();
    if base.is_empty() {
        base = "perfil".into();
    }
    if !taken.contains(&base.as_str()) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|candidate| !taken.contains(&candidate.as_str()))
        .expect("sequência infinita")
}

/// Valida a entrada contra os perfis gravados e devolve o perfil a gravar.
/// Toda recusa é um [`AppError`] com chave i18n (`account_profile.*`).
pub fn build(
    input: AccountProfileInput,
    existing: &[AccountProfile],
    home: &Path,
) -> Result<AccountProfile, AppError> {
    let name = input.name.trim().to_string();
    let chars = name.chars().count();
    if chars == 0 || chars > NAME_MAX || has_control(&name) {
        return Err(AppError::new("account_profile.name_invalid"));
    }

    let previous =
        match &input.id {
            Some(id) => Some(existing.iter().find(|p| &p.id == id).ok_or_else(|| {
                AppError::new("account_profile.not_found").with("id", id.clone())
            })?),
            None => None,
        };
    let id = match previous {
        Some(p) => p.id.clone(),
        None => slug(
            &name,
            &existing.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ),
    };

    let mut folders: Vec<String> = Vec::new();
    for raw in input.folders {
        let raw = raw.trim().to_string();
        if raw.is_empty() || folders.contains(&raw) {
            continue;
        }
        let pattern = resolve::Pattern::parse(&raw, home).map_err(|e| {
            AppError::new(match e {
                resolve::PatternError::WildcardInMiddle => "account_profile.folder_wildcard_middle",
                resolve::PatternError::NotAbsolute | resolve::PatternError::Empty => {
                    "account_profile.folder_invalid"
                }
            })
            .with("folder", raw.clone())
        })?;
        let other = existing.iter().filter(|p| p.id != id).find(|p| {
            p.folders
                .iter()
                .any(|f| resolve::Pattern::parse(f, home).is_ok_and(|q| q.same_as(&pattern)))
        });
        if let Some(other) = other {
            return Err(AppError::new("account_profile.folder_taken")
                .with("folder", raw)
                .with("profile", other.name.clone()));
        }
        folders.push(raw);
    }

    let git_name = optional_text(input.git_name, "git_name")?;
    let git_email = optional_text(input.git_email, "git_email")?;

    let mut vars: Vec<(String, String)> = Vec::new();
    for var in input.vars {
        let var_name = var.name.trim().to_string();
        match env::var_name_problem(&var_name) {
            Some(env::VarNameProblem::Invalid) => {
                return Err(AppError::new("account_profile.var_invalid").with("name", var_name))
            }
            Some(env::VarNameProblem::Reserved) => {
                return Err(AppError::new("account_profile.var_reserved").with("name", var_name))
            }
            None => {}
        }
        if vars.iter().any(|(n, _)| n == &var_name) {
            return Err(AppError::new("account_profile.var_duplicate").with("name", var_name));
        }
        let value = match var.value {
            Some(value) => value,
            None => previous
                .and_then(|p| p.vars.iter().find(|(n, _)| n == &var_name))
                .map(|(_, v)| v.clone())
                .unwrap_or_default(),
        };
        if value.contains('\0') {
            return Err(AppError::new("account_profile.var_invalid").with("name", var_name));
        }
        vars.push((var_name, value));
    }

    Ok(AccountProfile {
        id,
        name,
        color: input.color,
        folders,
        git_access: input.git_access,
        git_name,
        git_email,
        vars,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(name: &str) -> AccountProfileInput {
        AccountProfileInput {
            id: None,
            name: name.into(),
            color: ProfileColor::Blue,
            folders: Vec::new(),
            git_access: GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: Vec::new(),
        }
    }

    /// Um `claude` falso que faz o que o de verdade faz no `plugin install`:
    /// grava o registro em `$CLAUDE_CONFIG_DIR`. Nunca o desta máquina. Deixa
    /// o env que recebeu em `env.txt`, ao lado dele.
    #[cfg(unix)]
    fn fake_claude(dir: &Path, install_body: &str) -> PathBuf {
        let fake = dir.join("claude");
        crate::test_exec::write_exec(
            &fake,
            0o755,
            format!(
                "#!/bin/sh\n[ \"$2\" = install ] || exit 0\nenv > \"$(dirname \"$0\")/env.txt\"\n{install_body}\nmkdir -p \"$CLAUDE_CONFIG_DIR/plugins\"\nprintf '{{\"plugins\":{{\"tyba@tyba\":[]}}}}' > \"$CLAUDE_CONFIG_DIR/plugins/installed_plugins.json\"\n"
            ),
        );
        fake
    }

    #[cfg(unix)]
    fn installed_in(config: &Path) -> bool {
        use crate::agent::claude_plugin::{is_installed, read_json};
        is_installed(read_json(&config.join("plugins/installed_plugins.json")).as_ref())
    }

    /// Um perfil salvo (pasta e `gitconfig` no disco) e a instalação como o
    /// core a faz: os comandos do chip, pelo `run_claude`, no env dado.
    #[cfg(unix)]
    fn seed(
        tmp: &Path,
        fake: &Path,
        still_exists: bool,
        timeout: std::time::Duration,
    ) -> (AccountProfile, PathBuf, Result<(), String>) {
        use crate::agent::claude_plugin::install_with;
        let home = tmp.join("home");
        let profile = build(input("Acme"), &[], &home).unwrap();
        if still_exists {
            gitconfig::write_files(&profile, &home).unwrap();
        }
        let result = install_claude_plugin(
            &profile,
            &home,
            &|_| None,
            || still_exists,
            |claude| {
                let env = std::collections::HashMap::from([
                    ("PATH".to_string(), "/usr/bin:/bin".to_string()),
                    (
                        "CLAUDE_CONFIG_DIR".to_string(),
                        claude.to_str().unwrap().to_string(),
                    ),
                ]);
                install_with(fake, &tmp.join("mkt"), &|argv| {
                    run_claude(argv, &env, claude, timeout)
                })
            },
        );
        (profile, home, result)
    }

    #[cfg(unix)]
    const LONG: std::time::Duration = std::time::Duration::from_secs(30);

    /// Perfil novo sai com o plugin do TYBA, pelos comandos do chip, na pasta
    /// do Claude do perfil.
    #[cfg(unix)]
    #[test]
    fn a_new_profile_gets_the_tyba_plugin_in_its_own_claude_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let fake = fake_claude(tmp.path(), "");
        let (profile, home, result) = seed(tmp.path(), &fake, true, LONG);
        result.expect("instala");

        let claude = profile.dir(&home).join("claude");
        assert_eq!(claude, claude_dir(Some(&profile.to_ref()), &home));
        assert!(installed_in(&claude));
    }

    /// O `claude` da instalação recebe só o env do perfil: nada do processo
    /// do TYBA (que pode ter os tokens do dono) chega nele.
    #[cfg(unix)]
    #[test]
    fn the_plugin_install_runs_without_the_env_of_the_tyba_process() {
        let tmp = tempfile::tempdir().unwrap();
        let fake = fake_claude(tmp.path(), "");
        // O cargo põe esta no processo de teste: faz o papel do token do dono.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let (_, _, result) = seed(tmp.path(), &fake, true, LONG);
        result.expect("instala");

        let seen = std::fs::read_to_string(tmp.path().join("env.txt")).unwrap();
        assert!(seen.contains("CLAUDE_CONFIG_DIR="), "{seen}");
        assert!(!seen.contains("CARGO_MANIFEST_DIR="), "{seen}");
    }

    /// A1 do portão: a pasta que sobrou de um perfil da 2.1 com o mesmo id
    /// tem `plugins` ligado à config do dono. A preparação do spawn desfaz o
    /// link antes de o `claude` gravar, e a config do dono não ganha nada.
    #[cfg(unix)]
    #[test]
    fn a_leftover_link_to_the_owner_plugins_is_undone_before_the_install() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let owner_plugins = home.join(".claude/plugins");
        std::fs::create_dir_all(&owner_plugins).unwrap();
        let profile = build(input("Acme"), &[], &home).unwrap();
        let claude = gitconfig::write_files(&profile, &home)
            .unwrap()
            .join("claude");
        std::fs::create_dir_all(&claude).unwrap();
        std::os::unix::fs::symlink(&owner_plugins, claude.join("plugins")).unwrap();

        let fake = fake_claude(tmp.path(), "");
        let (_, _, result) = seed(tmp.path(), &fake, true, LONG);
        result.expect("instala");

        assert!(installed_in(&claude));
        assert!(!claude.join("plugins").is_symlink());
        assert_eq!(std::fs::read_dir(&owner_plugins).unwrap().count(), 0);
    }

    /// O instalador falhou (sem rede): o erro do `claude` volta para quem
    /// chamou e o plugin não fica registrado. A criação do perfil não
    /// depende deste resultado, e o chip segue oferecendo.
    #[cfg(unix)]
    #[test]
    fn a_failed_plugin_install_returns_the_claude_error_and_installs_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let fake = fake_claude(tmp.path(), "echo 'sem rede' >&2; exit 3");
        let (profile, home, result) = seed(tmp.path(), &fake, true, LONG);

        assert_eq!(result.unwrap_err(), "sem rede");
        assert!(!installed_in(&profile.dir(&home).join("claude")));
    }

    /// Um `claude` que não volta é morto no prazo, com o grupo dele, e vira
    /// erro: a thread da instalação nunca fica presa.
    #[cfg(unix)]
    #[test]
    fn a_plugin_install_that_hangs_is_killed_at_the_deadline() {
        let tmp = tempfile::tempdir().unwrap();
        let fake = fake_claude(tmp.path(), "sleep 30");
        let started = std::time::Instant::now();
        let (profile, home, result) = seed(
            tmp.path(),
            &fake,
            true,
            std::time::Duration::from_millis(200),
        );

        assert!(result.unwrap_err().contains("não terminou"));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert!(!installed_in(&profile.dir(&home).join("claude")));
    }

    /// Perfil apagado antes de a instalação começar: o instalador não roda
    /// e a pasta do perfil não é recriada.
    #[cfg(unix)]
    #[test]
    fn a_profile_deleted_meanwhile_is_neither_installed_nor_recreated() {
        let tmp = tempfile::tempdir().unwrap();
        let fake = fake_claude(tmp.path(), "");
        let (profile, home, result) = seed(tmp.path(), &fake, false, LONG);

        assert_eq!(result.unwrap_err(), "o perfil não existe mais");
        assert!(!tmp.path().join("env.txt").exists(), "o claude não rodou");
        assert!(!profile.dir(&home).exists());
    }

    /// Ainda está no store, mas a pasta sumiu: também não recria.
    #[test]
    fn a_profile_without_its_dir_is_not_recreated() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = build(input("Acme"), &[], tmp.path()).unwrap();
        let mut ran = false;
        let result = install_claude_plugin(
            &profile,
            tmp.path(),
            &|_| None,
            || true,
            |_| {
                ran = true;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(!ran);
        assert!(!profile.dir(tmp.path()).exists());
    }

    /// Id inválido não tem pasta de perfil: o instalador nem roda, para
    /// nunca cair no `~/.claude` do dono.
    #[test]
    fn an_invalid_profile_id_never_reaches_the_installer() {
        let tmp = tempfile::tempdir().unwrap();
        let mut profile = build(input("Acme"), &[], tmp.path()).unwrap();
        profile.id = "../fora".into();
        let mut ran = false;
        let result = install_claude_plugin(
            &profile,
            tmp.path(),
            &|_| None,
            || true,
            |_| {
                ran = true;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(!ran);
    }

    #[test]
    fn slug_is_stable_ascii_and_unique() {
        assert_eq!(slug("Acme Corp", &[]), "acme-corp");
        assert_eq!(slug("  Pessoal!! ", &[]), "pessoal");
        assert_eq!(slug("ÇÃ!", &[]), "perfil");
        assert_eq!(slug("Acme", &["acme"]), "acme-2");
        assert_eq!(slug("Acme", &["acme", "acme-2"]), "acme-3");
    }

    /// C2 do gate: sessão com perfil procura a conversa na pasta do Claude do
    /// perfil, não em `~/.claude`.
    #[test]
    fn claude_dir_follows_the_session_profile() {
        let home = Path::new("/h");
        assert_eq!(claude_dir(None, home), home.join(".claude"));
        let acme = ProfileRef {
            id: "acme".into(),
            name: "Acme".into(),
            color: ProfileColor::Red,
        };
        assert_eq!(
            claude_dir(Some(&acme), home),
            home.join(".tyba/profiles/acme/claude")
        );
        let forged = ProfileRef {
            id: "../..".into(),
            ..acme
        };
        assert_eq!(claude_dir(Some(&forged), home), home.join(".claude"));
    }

    #[test]
    fn debug_never_prints_var_values() {
        let mut i = input("Acme");
        i.vars = vec![VarInput {
            name: "GH_TOKEN".into(),
            value: Some("fixture-secret-Qz7".into()),
        }];
        let p = build(i, &[], Path::new("/h")).unwrap();
        let shown = format!("{p:?}");
        assert!(shown.contains("GH_TOKEN"), "{shown}");
        assert!(!shown.contains("fixture-secret-Qz7"), "{shown}");
    }

    #[test]
    fn only_slug_ids_are_valid() {
        for ok in ["acme", "acme-2", "perfil", "a1"] {
            assert!(valid_id(ok), "{ok}");
        }
        for bad in ["", "../..", "..", "a/b", "-x", "Acme", "a b", "a\\b"] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert!(valid_id(&slug("Qualquer Nome / ..", &[])));
    }

    #[test]
    fn name_is_checked() {
        let home = Path::new("/h");
        assert!(build(input(""), &[], home).is_err());
        assert!(build(input(&"x".repeat(41)), &[], home).is_err());
        assert!(build(input("a\nb"), &[], home).is_err());
        assert_eq!(build(input(" Acme "), &[], home).unwrap().name, "Acme");
    }

    #[test]
    fn reserved_and_invalid_var_names_are_refused_on_save() {
        let home = Path::new("/h");
        for (name, code) in [
            ("PATH", "account_profile.var_reserved"),
            ("GIT_CONFIG_COUNT", "account_profile.var_reserved"),
            ("TYBA_X", "account_profile.var_reserved"),
            ("CLAUDE_CONFIG_DIR", "account_profile.var_reserved"),
            ("a-b", "account_profile.var_invalid"),
        ] {
            let mut i = input("Acme");
            i.vars = vec![VarInput {
                name: name.into(),
                value: Some("x".into()),
            }];
            assert_eq!(build(i, &[], home).unwrap_err().code, code, "{name}");
        }
    }

    #[test]
    fn var_without_value_keeps_the_stored_one() {
        let home = Path::new("/h");
        let mut first = input("Acme");
        first.vars = vec![VarInput {
            name: "GH_TOKEN".into(),
            value: Some("fixture-token-1".into()),
        }];
        let saved = build(first, &[], home).unwrap();
        let mut edit = input("Acme");
        edit.id = Some(saved.id.clone());
        edit.vars = vec![VarInput {
            name: "GH_TOKEN".into(),
            value: None,
        }];
        let again = build(edit, std::slice::from_ref(&saved), home).unwrap();
        assert_eq!(again.vars, saved.vars);
        let view = AccountProfileView::of(&again);
        assert_eq!(
            view.vars,
            vec![VarView {
                name: "GH_TOKEN".into(),
                has_value: true
            }]
        );
        // A view não carrega o valor.
        assert!(!serde_json::to_string(&view)
            .unwrap()
            .contains("fixture-token-1"));
    }

    #[test]
    fn same_folder_in_two_profiles_is_refused() {
        let home = Path::new("/h");
        let mut a = input("Acme");
        a.folders = vec!["~/acme/*".into()];
        let a = build(a, &[], home).unwrap();
        let mut b = input("Outro");
        b.folders = vec!["~/acme/*".into()];
        let err = build(b, std::slice::from_ref(&a), home).unwrap_err();
        assert_eq!(err.code, "account_profile.folder_taken");
        // Editar o próprio perfil com o mesmo padrão passa.
        let mut same = input("Acme");
        same.id = Some(a.id.clone());
        same.folders = vec!["~/acme/*".into()];
        assert!(build(same, std::slice::from_ref(&a), home).is_ok());
    }

    #[test]
    fn wildcard_in_the_middle_is_refused_on_save() {
        let mut i = input("Acme");
        i.folders = vec!["~/*/acme".into()];
        assert_eq!(
            build(i, &[], Path::new("/h")).unwrap_err().code,
            "account_profile.folder_wildcard_middle"
        );
    }
}
