//! O perfil que segue o `cd` (Feature B): o lado do core.
//!
//! Uma sessão de shell em Automático com a integração do TYBA nasce com
//! [`spawn_env`]. O rc instala um gancho que, quando a cwd sai do escopo
//! estável da última resposta, roda `tyba _profile-env`; o core responde por
//! [`ProfileFollow::handle_profile_env`], com a cwd lida do kernel (nunca de
//! argumento) e o perfil resolvido como no spawn.
//!
//! - **Sessão que nasceu sem perfil:** o shell guarda um snapshot do que o
//!   perfil troca e o restaura ao sair. A resposta de Padrão vem vazia.
//! - **Sessão que nasceu num perfil:** não há snapshot (o env de origem já era
//!   o do perfil); o core devolve os valores do env de login para tudo o que
//!   um perfil pode ter trocado.
//!
//! As funções aqui são puras sobre o que recebem; quem as liga ao `lib.rs`
//! (o listener de `EVENT_CWD_CHANGED`, o spawn, o bump da geração) é a fatia 1.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::hook::{allowed_names, retain_allowed, ProfileEnvReply};
use super::resolve::{folder_for, resolve, Pattern};
use super::AccountProfile;
use crate::session::SessionId;

/// Liga o gancho no rc (só sessão Auto com integração).
pub const FOLLOW_VAR: &str = "TYBA_PROFILE_FOLLOW";
/// Caminho do contador de geração, lido pelo rc a cada prompt.
pub const GEN_FILE_VAR: &str = "TYBA_PROFILE_GEN_FILE";
pub const GEN_FILE: &str = "profiles.gen";
/// `shared::prepare` roda no máximo uma vez por perfil e geração nesta janela.
pub const PREPARE_TTL: Duration = Duration::from_secs(30);

/// O pane dono de um token, como a fatia 1 o conhece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowSession {
    pub id: SessionId,
    /// Modo Automático: o perfil segue a pasta. Manual nunca é respondido.
    pub auto: bool,
    /// O perfil aplicado no spawn (o env de origem do shell).
    pub born_in: Option<String>,
    /// O shell nasceu com o gancho. Fixado depois (Manual), a resposta é o
    /// `stop`: o shell tira o gancho e fica como está.
    pub hooked: bool,
}

/// O que o core precisa da sessão e do resto do app. A fatia 1 implementa
/// `session_for_token` e `profiles`; os outros têm o padrão de produção e só
/// o teste troca.
pub trait FollowHost: Send + Sync {
    /// O pane **vivo** dono de `token` (`TYBA_PANE_TOKEN`), comparado em
    /// tempo constante (`SessionManager::session_for_pane_token`), e só se
    /// `peer_pid` descende do líder dele: o token sozinho não basta.
    fn session_for_token(&self, token: &str, peer_pid: u32) -> Option<FollowSession>;

    /// Os perfis na ordem de criação (`store.load_account_profiles`).
    fn profiles(&self) -> Vec<AccountProfile>;

    fn home(&self) -> Option<PathBuf> {
        crate::session::cwd::home()
    }

    /// O env do shell de login, para quem nasceu num perfil voltar ao Padrão.
    fn login_env(&self) -> HashMap<String, String> {
        crate::shell_path::login_shell_vars().unwrap_or_else(|| std::env::vars().collect())
    }

    /// As pastas do perfil, como no spawn.
    fn prepare(&self, profile: &AccountProfile) {
        super::shared::prepare(profile, &|k| std::env::var(k).ok());
    }
}

/// O env que liga o gancho no spawn.
pub fn spawn_env(gen_file: &Path) -> [(String, String); 2] {
    [
        (FOLLOW_VAR.to_string(), "1".to_string()),
        (
            GEN_FILE_VAR.to_string(),
            gen_file.to_string_lossy().into_owned(),
        ),
    ]
}

/// `profiles.gen` na pasta privada (0700) do TYBA.
pub fn gen_file() -> std::io::Result<PathBuf> {
    Ok(crate::session::integration_dir("follow")?.join(GEN_FILE))
}

/// A geração atual; arquivo ausente ou ilegível vale 0.
pub fn read_gen(path: &Path) -> u64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Soma 1 à geração (escrita atômica, 0600). Chamar a cada mudança de perfil:
/// os shells refazem a pergunta no próximo `cd`/prompt.
pub fn bump_gen(path: &Path) -> std::io::Result<u64> {
    static BUMP: Mutex<()> = Mutex::new(());
    let _one = BUMP.lock().unwrap_or_else(|e| e.into_inner());
    let next = read_gen(path).wrapping_add(1);
    let (dir, name) = match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => (dir, name.to_string_lossy()),
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "caminho da geração sem pasta",
            ))
        }
    };
    crate::session::write_private(dir, &name, &format!("{next}\n"))?;
    Ok(next)
}

/// Os padrões lidos de todos os perfis: (índice do perfil, padrão).
fn patterns(profiles: &[AccountProfile], home: &Path) -> Vec<(usize, Pattern)> {
    profiles
        .iter()
        .enumerate()
        .flat_map(|(i, p)| {
            p.folders
                .iter()
                .filter_map(move |raw| Pattern::parse(raw, home).ok().map(|pat| (i, pat)))
        })
        .collect()
}

/// O padrão tem curinga no último componente (`~/c/acme-*`)?
fn has_glob(pattern: &Pattern) -> bool {
    pattern.literal_len() != pattern.anchor().as_os_str().len()
}

/// As âncoras de todos os perfis, mais a raiz dos worktrees gerenciados (que
/// resolvem pelo repo de origem): fora de todas elas e sem perfil aplicado,
/// o shell não pergunta.
pub fn anchors(profiles: &[AccountProfile], home: &Path) -> Vec<PathBuf> {
    let mut out: BTreeSet<PathBuf> = patterns(profiles, home)
        .into_iter()
        .map(|(_, p)| p.anchor().to_path_buf())
        .collect();
    if let Ok(root) = crate::worktree::managed_root() {
        out.insert(crate::repo::canonicalize_or(&root));
    }
    out.into_iter().collect()
}

/// O perfil efetivo de `cwd` e o escopo onde ele continua valendo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution<'a> {
    pub profile: Option<&'a AccountProfile>,
    pub scope: Option<PathBuf>,
}

/// Resolve como o spawn (a pasta do repo num worktree gerenciado).
pub fn resolve_cwd<'a>(profiles: &'a [AccountProfile], cwd: &Path, home: &Path) -> Resolution<'a> {
    let cwd = crate::repo::canonicalize_or(cwd);
    let folder = folder_for(&cwd, None);
    let profile = resolve(profiles, &folder, home);
    let scope = match profile {
        Some(p) if folder == cwd => stable_scope(profiles, p, &cwd, home),
        _ => None,
    };
    Resolution { profile, scope }
}

/// A maior pasta em volta de `cwd` onde toda subpasta resolve para `winner`:
/// a âncora do padrão vencedor (ou a filha que o curinga casou). Recusada
/// quando outro padrão começa dentro dela (âncora aninhada) ou na própria
/// pasta com curinga, ou quando os worktrees gerenciados moram ali dentro.
pub fn stable_scope(
    profiles: &[AccountProfile],
    winner: &AccountProfile,
    cwd: &Path,
    home: &Path,
) -> Option<PathBuf> {
    let all = patterns(profiles, home);
    let winner_idx = profiles.iter().position(|p| p.id == winner.id)?;
    let (win_at, win) = all
        .iter()
        .enumerate()
        .filter(|(_, (i, p))| *i == winner_idx && p.matches(cwd))
        .max_by(|(ia, (_, a)), (ib, (_, b))| {
            // O mais específico; empate, o primeiro.
            a.literal_len().cmp(&b.literal_len()).then(ib.cmp(ia))
        })
        .map(|(at, (_, p))| (at, p))?;
    let scope = if has_glob(win) {
        let rest = cwd.strip_prefix(win.anchor()).ok()?;
        win.anchor().join(rest.components().next()?)
    } else {
        win.anchor().to_path_buf()
    };
    let nested = all.iter().enumerate().any(|(at, (_, p))| {
        at != win_at
            && ((p.anchor() != scope && p.anchor().starts_with(&scope))
                || (p.anchor() == scope && has_glob(p)))
    });
    if nested {
        return None;
    }
    if let Ok(root) = crate::worktree::managed_root() {
        if crate::repo::canonicalize_or(&root).starts_with(&scope) {
            return None;
        }
    }
    Some(scope)
}

/// O que a cwd pede, quando a sessão não troca sozinha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileHint {
    Profile(String),
    /// A pasta é de Padrão (sem perfil).
    Default,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CwdProfile {
    /// O perfil efetivo da sessão depois do `cd`.
    pub effective: Option<String>,
    /// Sem gancho (ou em Manual), o perfil que a pasta pediria, quando difere
    /// do efetivo.
    pub hint: Option<ProfileHint>,
}

/// No `EVENT_CWD_CHANGED`, com a cwd do kernel: em Auto com gancho o perfil
/// efetivo passa a ser o da pasta; sem gancho ele fica, e a pasta vira dica.
/// Em Manual o efetivo fica (o fixado é escolha da pessoa); só a pasta de
/// outro perfil vira dica, para a faixa oferecer voltar ao Automático. Pasta
/// sem perfil não pede nada a quem fixou.
pub fn on_cwd_changed(
    profiles: &[AccountProfile],
    cwd: &Path,
    home: &Path,
    auto: bool,
    follows_cd: bool,
    current: Option<&str>,
) -> CwdProfile {
    let keep = CwdProfile {
        effective: current.map(str::to_string),
        hint: None,
    };
    let wanted = resolve_cwd(profiles, cwd, home)
        .profile
        .map(|p| p.id.clone());
    if !auto {
        return match wanted {
            Some(id) if Some(id.as_str()) != current => CwdProfile {
                hint: Some(ProfileHint::Profile(id)),
                ..keep
            },
            _ => keep,
        };
    }
    if follows_cd {
        return CwdProfile {
            effective: wanted,
            hint: None,
        };
    }
    if wanted.as_deref() == current {
        return keep;
    }
    CwdProfile {
        hint: Some(match wanted {
            Some(id) => ProfileHint::Profile(id),
            None => ProfileHint::Default,
        }),
        ..keep
    }
}

/// O perfil da pasta em que o agente trabalha, quando ela é de um perfil e
/// esse perfil não é o da conta em que o agente roda (`runs_in`; `None` é o
/// Padrão). Pasta sem perfil não pede nada: o aviso é sobre a conta de outro
/// perfil, não sobre sair de um.
pub fn agent_folder_profile(
    profiles: &[AccountProfile],
    cwd: &Path,
    home: &Path,
    runs_in: Option<&str>,
) -> Option<String> {
    let folder = resolve_cwd(profiles, cwd, home).profile?;
    (Some(folder.id.as_str()) != runs_in).then(|| folder.id.clone())
}

/// O estado do core para o gancho: o host e o `prepare` com TTL.
pub struct ProfileFollow {
    host: Box<dyn FollowHost>,
    gen_file: PathBuf,
    prepared: Mutex<HashMap<String, (u64, Instant)>>,
}

impl ProfileFollow {
    pub fn new(host: Box<dyn FollowHost>, gen_file: PathBuf) -> Self {
        Self {
            host,
            gen_file,
            prepared: Mutex::new(HashMap::new()),
        }
    }

    /// O op `profile_env` do canal. `None` = recusado (token desconhecido,
    /// sessão em Manual sem gancho, cwd ilegível, teto): o cliente sai com 1
    /// e o shell fica como está. `admit` é o teto de pedidos do canal, que só
    /// conta depois de o token valer: token desconhecido não ocupa nada.
    pub fn handle_profile_env(
        &self,
        token: &str,
        peer_pid: u32,
        known_gen: Option<u64>,
        admit: &dyn Fn() -> bool,
    ) -> Option<ProfileEnvReply> {
        let session = self.host.session_for_token(token, peer_pid)?;
        if !admit() {
            return None;
        }
        if !session.auto {
            // Fixado com o gancho ainda no shell: que ele saia.
            return session.hooked.then(|| ProfileEnvReply {
                gen: read_gen(&self.gen_file),
                stop: true,
                ..Default::default()
            });
        }
        let cwd = crate::repo::process_cwd(peer_pid)?;
        self.reply_for_cwd(&session, &cwd, known_gen)
    }

    /// [`Self::handle_profile_env`] depois de a cwd sair do kernel.
    pub fn reply_for_cwd(
        &self,
        session: &FollowSession,
        cwd: &Path,
        known_gen: Option<u64>,
    ) -> Option<ProfileEnvReply> {
        let home = self.host.home()?;
        let profiles = self.host.profiles();
        let gen = read_gen(&self.gen_file);
        let resolution = resolve_cwd(&profiles, cwd, &home);
        let text = |p: &Path| p.to_string_lossy().into_owned();
        let mut reply = ProfileEnvReply {
            gen,
            profile: resolution.profile.map(|p| p.id.clone()),
            scope: resolution.scope.as_deref().map(text),
            anchors: if known_gen == Some(gen) {
                Vec::new()
            } else {
                anchors(&profiles, &home).iter().map(|p| text(p)).collect()
            },
            ..Default::default()
        };

        if let Some(target) = resolution.profile {
            self.prepare_once(target, gen);
            let env = super::env::profile_env(target, &|k| {
                (k == "HOME").then(|| home.to_string_lossy().into_owned())
            });
            reply.set = env.set;
            reply.unset = env.unset;
        }
        // Quem nasceu num perfil volta ao env de login em tudo o que um
        // perfil pode ter trocado e o alvo não define.
        if session.born_in.is_some() {
            let login = self.host.login_env();
            for name in allowed_names(&profiles) {
                let covered =
                    reply.set.iter().any(|(k, _)| *k == name) || reply.unset.contains(&name);
                if covered {
                    continue;
                }
                match login.get(&name) {
                    Some(v) if name != super::env::PROFILE_VAR => reply.set.push((name, v.clone())),
                    _ => reply.unset.push(name),
                }
            }
        }
        retain_allowed(&mut reply, &allowed_names(&profiles));
        Some(reply)
    }

    /// Prepara as pastas de todos os perfis agora e guarda que estão
    /// prontas: chamado fora do pedido (no setup do app e quando um perfil é
    /// criado ou editado), para o handler só conferir o cache. A primeira
    /// preparação de um processo resolve o PATH do shell de login (medido:
    /// ~600 ms), que não cabe nos 50 ms do cliente.
    pub fn warm(&self) {
        let gen = read_gen(&self.gen_file);
        for profile in self.host.profiles() {
            self.host.prepare(&profile);
            self.prepared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(profile.id.clone(), (gen, Instant::now()));
        }
    }

    fn prepare_once(&self, profile: &AccountProfile, gen: u64) {
        let now = Instant::now();
        {
            let mut done = self.prepared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((g, at)) = done.get(&profile.id) {
                if *g == gen && now.duration_since(*at) < PREPARE_TTL {
                    return;
                }
            }
            done.insert(profile.id.clone(), (gen, now));
        }
        self.host.prepare(profile);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{GitAccess, ProfileColor};
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn profile(id: &str, folders: &[&str], vars: &[(&str, &str)]) -> AccountProfile {
        AccountProfile {
            id: id.into(),
            name: id.into(),
            color: ProfileColor::Blue,
            folders: folders.iter().map(|s| s.to_string()).collect(),
            git_access: GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    fn mkdir(p: &Path) -> PathBuf {
        std::fs::create_dir_all(p).unwrap();
        std::fs::canonicalize(p).unwrap()
    }

    #[test]
    fn scope_is_the_anchor_or_the_globbed_child() {
        let tmp = tempfile::tempdir().unwrap();
        let home = mkdir(&tmp.path().join("home"));
        let deep = mkdir(&home.join("acme/web/src"));
        let client = mkdir(&home.join("clients/acme-api/lib"));
        let ps = vec![
            profile("acme", &["~/acme/*"], &[]),
            profile("cli", &["~/clients/acme-*"], &[]),
        ];
        let r = resolve_cwd(&ps, &deep, &home);
        assert_eq!(r.profile.map(|p| p.id.as_str()), Some("acme"));
        assert_eq!(r.scope, Some(home.join("acme")));
        let r = resolve_cwd(&ps, &client, &home);
        assert_eq!(r.profile.map(|p| p.id.as_str()), Some("cli"));
        assert_eq!(r.scope, Some(home.join("clients/acme-api")));
        let outside = mkdir(&home.join("pessoal"));
        assert_eq!(resolve_cwd(&ps, &outside, &home).profile, None);
        assert_eq!(resolve_cwd(&ps, &outside, &home).scope, None);
    }

    #[test]
    fn agent_folder_profile_is_the_folder_profile_only_when_it_differs() {
        let tmp = tempfile::tempdir().unwrap();
        let home = mkdir(&tmp.path().join("home"));
        let web = mkdir(&home.join("acme/web/src"));
        let outside = mkdir(&home.join("pessoal"));
        let ps = vec![profile("acme", &["~/acme/*"], &[])];
        let acme = Some("acme".to_string());
        assert_eq!(agent_folder_profile(&ps, &web, &home, None), acme);
        assert_eq!(agent_folder_profile(&ps, &web, &home, Some("cli")), acme);
        assert_eq!(agent_folder_profile(&ps, &web, &home, Some("acme")), None);
        assert_eq!(agent_folder_profile(&ps, &outside, &home, None), None);
        assert_eq!(
            agent_folder_profile(&ps, &outside, &home, Some("acme")),
            None
        );
    }

    #[test]
    fn a_nested_anchor_refuses_the_stable_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let home = mkdir(&tmp.path().join("home"));
        let web = mkdir(&home.join("work/web"));
        mkdir(&home.join("work/acme"));
        // `~/work` é de um perfil, `~/work/acme` de outro: em `~/work/web` o
        // perfil é `work`, mas `~/work` não é escopo estável.
        let ps = vec![
            profile("work", &["~/work/*"], &[]),
            profile("acme", &["~/work/acme"], &[]),
        ];
        let r = resolve_cwd(&ps, &web, &home);
        assert_eq!(r.profile.map(|p| p.id.as_str()), Some("work"));
        assert_eq!(r.scope, None);
        // Curinga na mesma pasta também muda o perfil lá dentro.
        let ps = vec![
            profile("work", &["~/work/*"], &[]),
            profile("acme", &["~/work/acme-*"], &[]),
        ];
        assert_eq!(resolve_cwd(&ps, &web, &home).scope, None);
        // No `acme`, sem nada dentro dele, o escopo vale.
        let ps = vec![
            profile("work", &["~/work/*"], &[]),
            profile("acme", &["~/work/acme"], &[]),
        ];
        let acme = home.join("work/acme");
        assert_eq!(resolve_cwd(&ps, &acme, &home).scope, Some(acme.clone()));
    }

    #[test]
    fn anchors_cover_every_pattern() {
        let tmp = tempfile::tempdir().unwrap();
        let home = mkdir(&tmp.path().join("home"));
        mkdir(&home.join("acme"));
        mkdir(&home.join("clients"));
        let ps = vec![
            profile("acme", &["~/acme/*"], &[]),
            profile("cli", &["~/clients/acme-*", "~/acme"], &[]),
        ];
        let a = anchors(&ps, &home);
        assert!(a.contains(&home.join("acme")));
        assert!(a.contains(&home.join("clients")));
    }

    #[test]
    fn gen_file_counts_up_and_starts_at_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(GEN_FILE);
        assert_eq!(read_gen(&path), 0);
        assert_eq!(bump_gen(&path).unwrap(), 1);
        assert_eq!(bump_gen(&path).unwrap(), 2);
        assert_eq!(read_gen(&path), 2);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "2\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let env = spawn_env(&path);
        assert_eq!(env[0], ("TYBA_PROFILE_FOLLOW".into(), "1".into()));
        assert_eq!(env[1].0, "TYBA_PROFILE_GEN_FILE");
    }

    #[test]
    fn cwd_change_follows_in_auto_and_hints_without_the_hook() {
        let tmp = tempfile::tempdir().unwrap();
        let home = mkdir(&tmp.path().join("home"));
        let acme = mkdir(&home.join("acme/web"));
        let other = mkdir(&home.join("pessoal"));
        let ps = vec![profile("acme", &["~/acme/*"], &[])];
        let follow = on_cwd_changed(&ps, &acme, &home, true, true, None);
        assert_eq!(follow.effective.as_deref(), Some("acme"));
        assert_eq!(follow.hint, None);
        let back = on_cwd_changed(&ps, &other, &home, true, true, Some("acme"));
        assert_eq!(back.effective, None);
        let hint = on_cwd_changed(&ps, &acme, &home, true, false, None);
        assert_eq!(hint.effective, None);
        assert_eq!(hint.hint, Some(ProfileHint::Profile("acme".into())));
        let hint = on_cwd_changed(&ps, &other, &home, true, false, Some("acme"));
        assert_eq!(hint.effective.as_deref(), Some("acme"));
        assert_eq!(hint.hint, Some(ProfileHint::Default));
        let same = on_cwd_changed(&ps, &acme, &home, true, false, Some("acme"));
        assert_eq!(same.hint, None);
        let manual = on_cwd_changed(&ps, &other, &home, false, true, Some("acme"));
        assert_eq!(manual.effective.as_deref(), Some("acme"));
        assert_eq!(manual.hint, None);
    }

    /// Fixado: o efetivo nunca muda; a pasta de outro perfil vira dica (a
    /// faixa oferece voltar ao Automático), a do próprio ou sem perfil, não.
    #[test]
    fn pinned_session_keeps_its_profile_and_hints_only_another_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let home = mkdir(&tmp.path().join("home"));
        let acme = mkdir(&home.join("acme/web"));
        let pessoal = mkdir(&home.join("pessoal"));
        let loose = mkdir(&home.join("solto"));
        let ps = vec![
            profile("acme", &["~/acme/*"], &[]),
            profile("pessoal", &["~/pessoal"], &[]),
        ];
        for follows_cd in [true, false] {
            let own = on_cwd_changed(&ps, &acme, &home, false, follows_cd, Some("acme"));
            assert_eq!(own.effective.as_deref(), Some("acme"));
            assert_eq!(own.hint, None);
            let other = on_cwd_changed(&ps, &pessoal, &home, false, follows_cd, Some("acme"));
            assert_eq!(other.effective.as_deref(), Some("acme"));
            assert_eq!(other.hint, Some(ProfileHint::Profile("pessoal".into())));
            let none = on_cwd_changed(&ps, &loose, &home, false, follows_cd, Some("acme"));
            assert_eq!(none.effective.as_deref(), Some("acme"));
            assert_eq!(none.hint, None);
        }
        // Padrão fixado: a pasta de um perfil também vira dica.
        let default = on_cwd_changed(&ps, &acme, &home, false, false, None);
        assert_eq!(default.effective, None);
        assert_eq!(default.hint, Some(ProfileHint::Profile("acme".into())));
    }

    struct FakeHost {
        home: PathBuf,
        profiles: Vec<AccountProfile>,
        sessions: Vec<(String, FollowSession)>,
        login: HashMap<String, String>,
        prepared: Arc<AtomicUsize>,
    }

    impl FollowHost for FakeHost {
        fn session_for_token(&self, token: &str, _peer_pid: u32) -> Option<FollowSession> {
            self.sessions
                .iter()
                .find(|(t, _)| t == token)
                .map(|(_, s)| s.clone())
        }
        fn profiles(&self) -> Vec<AccountProfile> {
            self.profiles.clone()
        }
        fn home(&self) -> Option<PathBuf> {
            Some(self.home.clone())
        }
        fn login_env(&self) -> HashMap<String, String> {
            self.login.clone()
        }
        fn prepare(&self, _profile: &AccountProfile) {
            self.prepared.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        gen_file: PathBuf,
        prepared: Arc<AtomicUsize>,
        follow: ProfileFollow,
    }

    fn session(born_in: Option<&str>, auto: bool) -> FollowSession {
        FollowSession {
            id: uuid::Uuid::new_v4(),
            auto,
            born_in: born_in.map(str::to_string),
            hooked: auto,
        }
    }

    fn yes() -> bool {
        true
    }

    fn fixture(sessions: Vec<(String, FollowSession)>) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let home = mkdir(&tmp.path().join("home"));
        mkdir(&home.join("acme/web"));
        mkdir(&home.join("beta/app"));
        mkdir(&home.join("pessoal"));
        let gen_file = tmp.path().join(GEN_FILE);
        let prepared = Arc::new(AtomicUsize::new(0));
        let host = FakeHost {
            home: home.clone(),
            profiles: vec![
                profile(
                    "acme",
                    &["~/acme/*"],
                    &[("GH_TOKEN", "fixture-acme"), ("AWS_PROFILE", "acme")],
                ),
                profile(
                    "beta",
                    &["~/beta/*"],
                    &[("NPM_TOKEN", "fixture-beta"), ("GIT_CONFIG_COUNT", "9")],
                ),
            ],
            sessions,
            login: [
                ("GH_TOKEN".to_string(), "fixture-login".to_string()),
                ("TYBA_PROFILE".to_string(), "nunca".to_string()),
            ]
            .into_iter()
            .collect(),
            prepared: prepared.clone(),
        };
        Fixture {
            follow: ProfileFollow::new(Box::new(host), gen_file.clone()),
            _tmp: tmp,
            home,
            gen_file,
            prepared,
        }
    }

    fn get<'a>(r: &'a ProfileEnvReply, k: &str) -> Option<&'a str> {
        r.set.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }

    #[test]
    fn the_handler_refuses_unknown_tokens_and_manual_sessions() {
        let fixed_with_hook = FollowSession {
            hooked: true,
            ..session(Some("acme"), false)
        };
        let f = fixture(vec![
            ("manual".into(), session(None, false)),
            ("fixado".into(), fixed_with_hook),
        ]);
        let me = std::process::id();
        let counted = std::cell::Cell::new(0);
        let admit = || {
            counted.set(counted.get() + 1);
            true
        };
        assert_eq!(
            f.follow
                .handle_profile_env("desconhecido", me, None, &admit),
            None
        );
        // Token desconhecido não conta no teto.
        assert_eq!(counted.get(), 0);
        assert_eq!(
            f.follow.handle_profile_env("manual", me, None, &admit),
            None
        );
        // Fixado com o gancho no shell: `stop`, com a geração atual.
        bump_gen(&f.gen_file).unwrap();
        let stop = f
            .follow
            .handle_profile_env("fixado", me, None, &admit)
            .unwrap();
        assert_eq!(
            stop,
            ProfileEnvReply {
                gen: 1,
                stop: true,
                ..Default::default()
            }
        );
        assert_eq!(counted.get(), 2);
        // Teto estourado: recusado, mesmo com token bom.
        assert_eq!(
            f.follow.handle_profile_env("fixado", me, None, &|| false),
            None
        );
    }

    /// Aquecido, o pedido não prepara de novo: só lê o cache.
    #[test]
    fn warm_prepares_every_profile_so_the_handler_only_reads() {
        let f = fixture(vec![]);
        f.follow.warm();
        assert_eq!(f.prepared.load(Ordering::SeqCst), 2);
        let s = session(None, true);
        f.follow
            .reply_for_cwd(&s, &f.home.join("acme/web"), None)
            .unwrap();
        assert_eq!(f.prepared.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_handler_reads_the_cwd_of_the_peer() {
        let f = fixture(vec![("auto".into(), session(None, true))]);
        // O peer aqui é o próprio teste: a cwd dele não é de perfil nenhum.
        let r = f
            .follow
            .handle_profile_env("auto", std::process::id(), None, &yes)
            .expect("resposta");
        assert_eq!(r.profile, None);
        assert!(r.set.is_empty() && r.unset.is_empty());
    }

    #[test]
    fn entering_a_profile_folder_sets_its_env() {
        let f = fixture(vec![]);
        let s = session(None, true);
        let r = f
            .follow
            .reply_for_cwd(&s, &f.home.join("acme/web"), None)
            .unwrap();
        assert_eq!(r.profile.as_deref(), Some("acme"));
        assert_eq!(r.scope, Some(f.home.join("acme").to_string_lossy().into()));
        assert_eq!(get(&r, "GH_TOKEN"), Some("fixture-acme"));
        assert_eq!(get(&r, "TYBA_PROFILE"), Some("acme"));
        assert!(get(&r, "CLAUDE_CONFIG_DIR")
            .unwrap()
            .ends_with("profiles/acme/claude"));
        assert!(r.unset.iter().any(|n| n == "OPENAI_API_KEY"));
        assert!(!r.unset.iter().any(|n| n == "GH_TOKEN"));
        assert!(r.anchors.iter().any(|a| a.ends_with("/acme")));
        // Nasceu sem perfil: nada do outro perfil vem (o snapshot do shell
        // cuida da volta).
        assert_eq!(get(&r, "NPM_TOKEN"), None);
        assert!(!r.unset.iter().any(|n| n == "NPM_TOKEN"));
        // Padrão para quem nasceu sem perfil: resposta vazia.
        let r = f
            .follow
            .reply_for_cwd(&s, &f.home.join("pessoal"), None)
            .unwrap();
        assert_eq!(r.profile, None);
        assert!(r.set.is_empty() && r.unset.is_empty());
    }

    #[test]
    fn born_in_a_profile_goes_back_to_the_login_env() {
        let f = fixture(vec![]);
        let s = session(Some("beta"), true);
        let r = f
            .follow
            .reply_for_cwd(&s, &f.home.join("pessoal"), None)
            .unwrap();
        assert_eq!(r.profile, None);
        assert_eq!(get(&r, "GH_TOKEN"), Some("fixture-login"));
        for gone in [
            "NPM_TOKEN",
            "AWS_PROFILE",
            "CLAUDE_CONFIG_DIR",
            "TYBA_PROFILE",
        ] {
            assert!(r.unset.iter().any(|n| n == gone), "{gone}");
        }
        // Do `beta` para o `acme`: o `NPM_TOKEN` do `beta` sai.
        let r = f
            .follow
            .reply_for_cwd(&s, &f.home.join("acme/web"), None)
            .unwrap();
        assert_eq!(get(&r, "GH_TOKEN"), Some("fixture-acme"));
        assert!(r.unset.iter().any(|n| n == "NPM_TOKEN"));
        assert_eq!(get(&r, "TYBA_PROFILE"), Some("acme"));
    }

    #[test]
    fn the_guard_rail_never_leaves_the_handler() {
        let f = fixture(vec![]);
        for born in [None, Some("beta")] {
            for dir in ["beta/app", "acme/web", "pessoal"] {
                let r = f
                    .follow
                    .reply_for_cwd(&session(born, true), &f.home.join(dir), None)
                    .unwrap();
                let names = r.set.iter().map(|(k, _)| k).chain(&r.unset);
                for n in names {
                    assert!(
                        !n.starts_with("GIT_CONFIG") || n == "GIT_CONFIG_GLOBAL",
                        "{n}"
                    );
                }
                assert!(super::super::hook::encode(&r).is_ok());
            }
        }
    }

    #[test]
    fn anchors_only_when_the_generation_changed() {
        let f = fixture(vec![]);
        let s = session(None, true);
        bump_gen(&f.gen_file).unwrap();
        let cwd = f.home.join("acme/web");
        let r = f.follow.reply_for_cwd(&s, &cwd, Some(0)).unwrap();
        assert_eq!(r.gen, 1);
        assert!(!r.anchors.is_empty());
        let r = f.follow.reply_for_cwd(&s, &cwd, Some(1)).unwrap();
        assert!(r.anchors.is_empty());
    }

    #[test]
    fn prepare_runs_once_per_profile_and_generation() {
        let f = fixture(vec![]);
        let s = session(None, true);
        let cwd = f.home.join("acme/web");
        for _ in 0..3 {
            f.follow.reply_for_cwd(&s, &cwd, None).unwrap();
        }
        assert_eq!(f.prepared.load(Ordering::SeqCst), 1);
        bump_gen(&f.gen_file).unwrap();
        f.follow.reply_for_cwd(&s, &cwd, None).unwrap();
        assert_eq!(f.prepared.load(Ordering::SeqCst), 2);
        f.follow
            .reply_for_cwd(&s, &f.home.join("beta/app"), None)
            .unwrap();
        assert_eq!(f.prepared.load(Ordering::SeqCst), 3);
    }
}

/// O gancho num shell de verdade (zsh, bash 3.2 do macOS e o bash do PATH),
/// com um `TYBA_BIN` falso: um script sintético que registra cada chamada e
/// devolve a resposta montada para a pasta onde foi chamado.
#[cfg(all(test, unix))]
mod shell_tests {
    use super::super::hook::{encode, ProfileEnvReply};
    use std::path::{Path, PathBuf};

    const SECRET: &str = "fixture-secret-7f3a";

    fn hostile() -> String {
        format!(
            "{SECRET} $(touch pwned) `touch pwned2`; touch pwned3\nsegunda linha 'aspas' \"duplas\" çã 🙂"
        )
    }

    struct Bed {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
        web: PathBuf,
        pessoal: PathBuf,
        log: PathBuf,
        payloads: PathBuf,
        fake: PathBuf,
        gen: PathBuf,
    }

    fn records(parts: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for p in parts {
            out.extend_from_slice(p.as_bytes());
            out.push(0);
        }
        out
    }

    fn bed() -> Bed {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let mk = |p: PathBuf| {
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let home = mk(root.join("home"));
        let acme = mk(home.join("acme"));
        let web = mk(acme.join("web"));
        mk(web.join("sub"));
        let pessoal = mk(home.join("pessoal"));
        for d in ["neg", "neg2", "trunc", "op"] {
            mk(acme.join(d));
        }
        let payloads = mk(root.join("payloads"));
        let anchor = acme.to_string_lossy().into_owned();
        let write = |name: &str, bytes: &[u8]| std::fs::write(payloads.join(name), bytes).unwrap();
        // Fora de perfil: `pessoal` e a própria home.
        for name in ["pessoal", "home"] {
            write(
                name,
                &encode(&ProfileEnvReply {
                    gen: 0,
                    anchors: vec![anchor.clone()],
                    ..Default::default()
                })
                .unwrap(),
            );
        }
        // O que o core responde ao pane fixado (servido com `STOP` presente).
        write(
            "stop-reply",
            &encode(&ProfileEnvReply {
                gen: 1,
                stop: true,
                ..Default::default()
            })
            .unwrap(),
        );
        write(
            "web",
            &encode(&ProfileEnvReply {
                gen: 0,
                profile: Some("acme".into()),
                scope: Some(anchor.clone()),
                anchors: vec![anchor.clone()],
                set: vec![
                    ("GH_TOKEN".into(), hostile()),
                    ("TYBA_PROFILE".into(), "acme".into()),
                ],
                unset: vec!["OPENAI_API_KEY".into()],
                stop: false,
            })
            .unwrap(),
        );
        let head = ["TYBA-PENV 1", "gen 0", "profile acme", "scope "];
        let bad = |extra: &[&str], end: bool| {
            let mut parts: Vec<&str> = head.to_vec();
            parts.extend(extra);
            parts.push("set GH_TOKEN fixture-bad");
            if end {
                parts.push("end");
            }
            records(&parts)
        };
        write("neg", &bad(&["set PATH /evil"], true));
        write("neg2", &bad(&["set GIT_CONFIG_COUNT 1"], true));
        write("trunc", &bad(&[], false));
        write("op", &bad(&["eval touch pwned"], true));

        let log = root.join("calls.log");
        let fake = root.join("fake-tyba");
        crate::test_exec::write_exec(
            &fake,
            0o755,
            "#!/bin/sh\n\
             printf 'call %s\\n' \"$1\" >> \"$FAKE_LOG\"\n\
             [ -f \"$FAKE_PAYLOADS/STOP\" ] && exec cat \"$FAKE_PAYLOADS/stop-reply\"\n\
             f=\"$FAKE_PAYLOADS/$(basename \"$(pwd -P)\")\"\n\
             [ -f \"$f\" ] || exit 1\n\
             cat \"$f\"\n",
        );
        let gen = root.join("profiles.gen");
        std::fs::write(&gen, "0\n").unwrap();
        Bed {
            _tmp: tmp,
            root,
            home,
            web,
            pessoal,
            log,
            payloads,
            fake,
            gen,
        }
    }

    impl Bed {
        fn calls(&self) -> usize {
            std::fs::read_to_string(&self.log)
                .map(|s| s.lines().count())
                .unwrap_or(0)
        }

        fn pwned(&self) -> Vec<PathBuf> {
            fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
                for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        walk(&path, out);
                    } else if entry.file_name().to_string_lossy().starts_with("pwned") {
                        out.push(path);
                    }
                }
            }
            let mut out = Vec::new();
            walk(&self.root, &mut out);
            out
        }

        fn acme(&self, name: &str) -> String {
            self.home
                .join("acme")
                .join(name)
                .to_string_lossy()
                .into_owned()
        }

        /// Roda `script` num shell interativo com o rc do TYBA. Devolve
        /// stdout + stderr juntos (o xtrace vai para o stderr).
        fn run(&self, shell: &str, follow: bool, script: &str) -> String {
            self.run_in(&self.pessoal, shell, follow, script)
        }

        /// Como [`Bed::run`], nascendo em `cwd`.
        fn run_in(&self, cwd: &Path, shell: &str, follow: bool, script: &str) -> String {
            let mut cmd = std::process::Command::new(shell);
            cmd.env_clear()
                .current_dir(cwd)
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &self.home)
                .env("TERM", "dumb")
                .env("LC_ALL", "en_US.UTF-8")
                .env("TYBA_BIN", &self.fake)
                .env("TYBA_PROFILE_GEN_FILE", &self.gen)
                .env("FAKE_LOG", &self.log)
                .env("FAKE_PAYLOADS", &self.payloads)
                .env("GH_TOKEN", "fixture-original")
                .env("OPENAI_API_KEY", "fixture-openai")
                .env("EXPECTED_GH", hostile());
            if follow {
                cmd.env("TYBA_PROFILE_FOLLOW", "1");
            }
            if shell.ends_with("zsh") {
                let zdot = self.root.join("zdot");
                crate::session::create_private_dir(&zdot).unwrap();
                crate::session::write_zsh_integration_in(&zdot).unwrap();
                cmd.arg("-i")
                    .env("ZDOTDIR", &zdot)
                    .env("TYBA_USER_ZDOTDIR", &self.home);
            } else {
                let rc = self.root.join("tyba-bash-rc.sh");
                std::fs::write(&rc, crate::session::TYBA_BASH_RC).unwrap();
                cmd.arg("--rcfile").arg(&rc).arg("-i");
            }
            cmd.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = cmd.spawn().expect("shell");
            {
                use std::io::Write;
                let stdin = child.stdin.as_mut().unwrap();
                stdin.write_all(script.as_bytes()).unwrap();
                stdin.write_all(b"\nexit\n").unwrap();
            }
            let out = child.wait_with_output().expect("saída");
            format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        }
    }

    /// zsh, o `/bin/bash` (3.2 no macOS) e qualquer outro bash instalado.
    fn shells() -> Vec<String> {
        let mut seen = Vec::new();
        let mut out = Vec::new();
        for candidate in [
            "zsh",
            "/bin/bash",
            "/opt/homebrew/bin/bash",
            "/usr/local/bin/bash",
            "/usr/bin/bash",
            "bash",
        ] {
            let Ok(version) = std::process::Command::new(candidate)
                .arg("--version")
                .output()
            else {
                continue;
            };
            let version = String::from_utf8_lossy(&version.stdout).into_owned();
            if !seen.contains(&version) {
                seen.push(version);
                out.push(candidate.to_string());
            }
        }
        assert!(out.iter().any(|s| s == "/bin/bash" || s == "bash"));
        out
    }

    fn quoted(p: &Path) -> String {
        format!("'{}'", p.display())
    }

    #[test]
    fn entering_and_leaving_restores_and_values_never_run() {
        for shell in shells() {
            let b = bed();
            let script = format!(
                "cd {web}\n\
                 [ \"$GH_TOKEN\" = \"$EXPECTED_GH\" ] && echo '<<A:same>>'\n\
                 echo \"<<A:P=${{TYBA_PROFILE-unset}} O=${{OPENAI_API_KEY-unset}}>>\"\n\
                 cd sub\n\
                 echo \"<<S:P=${{TYBA_PROFILE-unset}}>>\"\n\
                 cd {pessoal}\n\
                 echo \"<<B:GH=$GH_TOKEN P=${{TYBA_PROFILE-unset}} O=${{OPENAI_API_KEY-unset}}>>\"",
                web = quoted(&b.web),
                pessoal = quoted(&b.pessoal),
            );
            let out = b.run(&shell, true, &script);
            assert!(out.contains("<<A:same>>"), "{shell}: {out}");
            assert!(out.contains("<<A:P=acme O=unset>>"), "{shell}: {out}");
            assert!(out.contains("<<S:P=acme>>"), "{shell}: {out}");
            assert!(
                out.contains("<<B:GH=fixture-original P=unset O=fixture-openai>>"),
                "{shell}: {out}"
            );
            assert_eq!(b.pwned(), Vec::<PathBuf>::new(), "{shell}");
            // Uma no primeiro prompt, uma ao entrar em `web`. `sub` está no
            // escopo e `pessoal` fora de toda âncora: caminho rápido.
            assert_eq!(b.calls(), 2, "{shell}: {out}");
        }
    }

    #[test]
    fn xtrace_never_shows_a_value() {
        for shell in shells() {
            let b = bed();
            let script = format!(
                "set -x\ncd {web}\ncd {pessoal}\ncd {web}\nset +x\n\
                 [ \"$GH_TOKEN\" = \"$EXPECTED_GH\" ] && echo '<<X:same>>'",
                web = quoted(&b.web),
                pessoal = quoted(&b.pessoal),
            );
            let out = b.run(&shell, true, &script);
            assert!(out.contains("<<X:same>>"), "{shell}: {out}");
            assert!(!out.contains(SECRET), "{shell}: {out}");
            assert!(out.contains("cd "), "{shell}: o xtrace nem ligou: {out}");
        }
    }

    #[test]
    fn without_the_flag_the_binary_is_never_called() {
        for shell in shells() {
            let b = bed();
            let script = format!(
                "cd {web}\necho \"<<N:GH=$GH_TOKEN>>\"",
                web = quoted(&b.web)
            );
            let out = b.run(&shell, false, &script);
            assert!(out.contains("<<N:GH=fixture-original>>"), "{shell}: {out}");
            assert_eq!(b.calls(), 0, "{shell}: {out}");
        }
    }

    #[test]
    fn a_refused_reply_changes_nothing() {
        for shell in shells() {
            let b = bed();
            let mut script = String::new();
            for dir in ["neg", "neg2", "trunc", "op"] {
                script.push_str(&format!(
                    "cd '{}'\necho \"<<{dir}:GH=$GH_TOKEN P=${{TYBA_PROFILE-unset}}>>\"\n",
                    b.acme(dir)
                ));
            }
            script.push_str("echo \"<<PATH=$PATH>>\"\n");
            let out = b.run(&shell, true, &script);
            for dir in ["neg", "neg2", "trunc", "op"] {
                assert!(
                    out.contains(&format!("<<{dir}:GH=fixture-original P=unset>>")),
                    "{shell} {dir}: {out}"
                );
            }
            assert!(out.contains("<<PATH=/usr/bin:/bin>>"), "{shell}: {out}");
            assert_eq!(b.pwned(), Vec::<PathBuf>::new(), "{shell}");
            // As quatro respostas ruins foram pedidas (e jogadas fora).
            assert_eq!(b.calls(), 5, "{shell}: {out}");
        }
    }

    /// O caso do gate: nasce em `~`, entra em `~/acme/web` (perfil acme),
    /// o dono fixa em acme (a geração sobe e o core passa a responder
    /// `stop`), sai e volta. O shell fica com o token de acme o tempo todo:
    /// o gancho sai sem restaurar o snapshot, e ninguém mais pergunta.
    #[test]
    fn pinning_with_the_hook_on_stops_it_and_keeps_the_env() {
        for shell in shells() {
            let b = bed();
            let script = format!(
                "cd {web}\n\
                 [ \"$GH_TOKEN\" = \"$EXPECTED_GH\" ] && echo '<<IN:acme>>'\n\
                 : > \"$FAKE_PAYLOADS/STOP\"; printf '1\\n' > \"$TYBA_PROFILE_GEN_FILE\"\n\
                 cd {home}\n\
                 [ \"$GH_TOKEN\" = \"$EXPECTED_GH\" ] && echo '<<OUT:acme>>'\n\
                 echo \"<<OUT:P=${{TYBA_PROFILE-unset}} O=${{OPENAI_API_KEY-unset}} S=${{__tyba_o_GH_TOKEN-none}}>>\"\n\
                 cd {web}\n\
                 cd {pessoal}\n\
                 [ \"$GH_TOKEN\" = \"$EXPECTED_GH\" ] && echo '<<AGAIN:acme>>'",
                web = quoted(&b.web),
                home = quoted(&b.home),
                pessoal = quoted(&b.pessoal),
            );
            let out = b.run_in(&b.home, &shell, true, &script);
            assert!(out.contains("<<IN:acme>>"), "{shell}: {out}");
            assert!(out.contains("<<OUT:acme>>"), "{shell}: {out}");
            assert!(
                out.contains("<<OUT:P=acme O=unset S=none>>"),
                "{shell}: {out}"
            );
            assert!(out.contains("<<AGAIN:acme>>"), "{shell}: {out}");
            assert_eq!(b.pwned(), Vec::<PathBuf>::new(), "{shell}");
            // Primeiro prompt, `web`, e a volta à home (geração nova: pergunta
            // e recebe o `stop`). Depois, o gancho não existe mais.
            assert_eq!(b.calls(), 3, "{shell}: {out}");
        }
    }

    /// Um hook no formato do direnv (posto na frente da lista pelo rc do
    /// usuário, como o `direnv hook` faz): dentro do projeto o `.envrc`
    /// vale sobre o perfil; fora dele, o token do `.envrc` some.
    #[test]
    fn a_direnv_style_hook_runs_after_ours() {
        // Como o direnv: ao entrar guarda o valor de antes e aplica o
        // `.envrc`; ao sair devolve o de antes.
        const FAKE_DIRENV: &str = r#"
_fake_direnv() {
  case $PWD in
    */acme/web|*/acme/web/*)
      if [ -z "${__fd_on:-}" ]; then
        __fd_prev=$GH_TOKEN; __fd_on=1; export GH_TOKEN=fixture-envrc
      fi ;;
    *)
      if [ -n "${__fd_on:-}" ]; then
        __fd_on=; export GH_TOKEN="$__fd_prev"
      fi ;;
  esac
}
"#;
        for shell in shells() {
            let b = bed();
            if shell.ends_with("zsh") {
                std::fs::write(
                    b.home.join(".zshrc"),
                    format!(
                        "{FAKE_DIRENV}\ntypeset -ag precmd_functions chpwd_functions\n\
                         precmd_functions=(_fake_direnv $precmd_functions)\n\
                         chpwd_functions=(_fake_direnv ${{chpwd_functions[@]}})\n"
                    ),
                )
                .unwrap();
            } else {
                std::fs::write(
                    b.home.join(".bashrc"),
                    format!(
                        "{FAKE_DIRENV}\n\
                         PROMPT_COMMAND=\"_fake_direnv${{PROMPT_COMMAND:+;$PROMPT_COMMAND}}\"\n"
                    ),
                )
                .unwrap();
            }
            let script = format!(
                "cd {web}\n\
                 echo \"<<IN:GH=$GH_TOKEN P=${{TYBA_PROFILE-unset}}>>\"\n\
                 cd {acme}\n\
                 [ \"$GH_TOKEN\" = \"$EXPECTED_GH\" ] && echo '<<ACME:profile>>'\n\
                 cd {pessoal}\n\
                 echo \"<<OUT:GH=$GH_TOKEN P=${{TYBA_PROFILE-unset}}>>\"",
                web = quoted(&b.web),
                acme = quoted(&b.home.join("acme")),
                pessoal = quoted(&b.pessoal),
            );
            let out = b.run(&shell, true, &script);
            assert!(
                out.contains("<<IN:GH=fixture-envrc P=acme>>"),
                "{shell}: {out}"
            );
            assert!(out.contains("<<ACME:profile>>"), "{shell}: {out}");
            assert!(
                out.contains("<<OUT:GH=fixture-original P=unset>>"),
                "{shell}: {out}"
            );
        }
    }

    /// `( cd x )` no zsh: o env do subshell morre com ele, nada a perguntar.
    #[test]
    fn zsh_cd_in_a_subshell_asks_nothing() {
        // Sem zsh na máquina (o runner do Ubuntu), não há o que provar.
        if !shells().iter().any(|s| s == "zsh") {
            return;
        }
        let b = bed();
        let script = format!(
            "( cd {web}; echo \"<<SUB:P=${{TYBA_PROFILE-unset}}>>\" )\n\
             echo \"<<AFTER:P=${{TYBA_PROFILE-unset}}>>\"",
            web = quoted(&b.web)
        );
        let out = b.run("zsh", true, &script);
        assert!(out.contains("<<SUB:P=unset>>"), "{out}");
        assert!(out.contains("<<AFTER:P=unset>>"), "{out}");
        // Só a do primeiro prompt.
        assert_eq!(b.calls(), 1, "{out}");
    }

    /// `set -a` do dono: o snapshot nunca vira env de quem o shell roda.
    #[test]
    fn allexport_never_exports_the_snapshot() {
        for shell in shells() {
            let b = bed();
            let on = if shell.ends_with("zsh") {
                "setopt allexport"
            } else {
                "set -a"
            };
            let script = format!(
                "{on}\ncd {web}\n\
                 echo \"<<ENV:$(env | grep -c '^__tyba_o')>>\"\n\
                 [ \"$GH_TOKEN\" = \"$EXPECTED_GH\" ] && echo '<<IN:acme>>'\n\
                 cd {pessoal}\n\
                 echo \"<<OUT:GH=$GH_TOKEN>>\"\n\
                 case $- in *a*) echo '<<A:still>>' ;; esac",
                web = quoted(&b.web),
                pessoal = quoted(&b.pessoal),
            );
            let out = b.run(&shell, true, &script);
            assert!(out.contains("<<ENV:0>>"), "{shell}: {out}");
            assert!(out.contains("<<IN:acme>>"), "{shell}: {out}");
            assert!(
                out.contains("<<OUT:GH=fixture-original>>"),
                "{shell}: {out}"
            );
            if !shell.ends_with("zsh") {
                assert!(
                    out.contains("<<A:still>>"),
                    "{shell}: o set -a do dono voltou"
                );
            }
        }
    }

    /// Um nome que o zsh trata como especial é recusado pelo rc mesmo fora
    /// da lista: a resposta inteira cai.
    #[test]
    fn zsh_refuses_any_special_parameter() {
        // Sem zsh na máquina (o runner do Ubuntu), não há o que provar.
        if !shells().iter().any(|s| s == "zsh") {
            return;
        }
        let b = bed();
        std::fs::create_dir_all(b.home.join("acme/special")).unwrap();
        // `aliases` é especial no zsh e, em minúsculas, não está no `case` do rc.
        let bytes = encode(&ProfileEnvReply {
            gen: 0,
            profile: Some("acme".into()),
            set: vec![
                ("GH_TOKEN".into(), "fixture-bad".into()),
                ("aliases".into(), "x".into()),
            ],
            ..Default::default()
        });
        // O core já recusa o nome; o rc tem de recusar sozinho também.
        assert!(bytes.is_err());
        let mut raw = Vec::new();
        for part in [
            "TYBA-PENV 1",
            "gen 0",
            "profile acme",
            "set GH_TOKEN fixture-bad",
            "set aliases x",
            "end",
        ] {
            raw.extend_from_slice(part.as_bytes());
            raw.push(0);
        }
        std::fs::write(b.payloads.join("special"), raw).unwrap();
        let script = format!(
            "cd '{}'\necho \"<<SP:GH=$GH_TOKEN>>\"",
            b.home.join("acme/special").display()
        );
        let out = b.run("zsh", true, &script);
        assert!(out.contains("<<SP:GH=fixture-original>>"), "{out}");
    }
}
