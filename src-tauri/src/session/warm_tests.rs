//! Tudo aqui é sintético: HOME temporária e rc escrito à mão.

use super::*;
use crate::session::store::Store;
use crate::session::{CreateSessionOpts, Session, SessionManager, SessionOwner};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use tauri::test::MockRuntime;

const WAIT: Duration = Duration::from_secs(20);

fn has_zsh() -> bool {
    std::process::Command::new("zsh")
        .arg("--version")
        .output()
        .is_ok()
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "não aconteceu: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn alive(pid: u32) -> bool {
    // SAFETY: sinal 0 só confere.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// Encerra no fim, mesmo com assert falhado, os processos que o rc da fixture
/// deixou (um pid por linha).
pub(crate) struct KillJobs(pub(crate) PathBuf);

impl Drop for KillJobs {
    fn drop(&mut self) {
        for pid in std::fs::read_to_string(&self.0).unwrap_or_default().lines() {
            if let Ok(pid) = pid.trim().parse::<libc::pid_t>() {
                // SAFETY: o `sleep` que a fixture subiu.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }
}

struct Bench {
    _tmp: tempfile::TempDir,
    _app: tauri::App<MockRuntime>,
    app: AppHandle<MockRuntime>,
    root: PathBuf,
    home: PathBuf,
    zdot: PathBuf,
    fifos: PathBuf,
    pool: PtyPool,
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.pool.kill_all();
    }
}

fn bench(zshrc: &str) -> Bench {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (home, zdot, fifos) = (root.join("home"), root.join("zdot"), root.join("fifos"));
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join(".zshrc"), zshrc).unwrap();
    for dir in [&zdot, &fifos] {
        crate::session::create_private_dir(dir).unwrap();
    }
    crate::session::write_zsh_integration_in(&zdot).unwrap();
    let app = tauri::test::mock_app();
    Bench {
        _tmp: tmp,
        app: app.handle().clone(),
        _app: app,
        root,
        home,
        zdot,
        fifos,
        pool: PtyPool::new(),
    }
}

impl Bench {
    fn cmd(&self) -> CommandBuilder {
        let mut cmd = CommandBuilder::new("zsh");
        cmd.arg("-l");
        cmd.cwd(&self.home);
        cmd.env_clear();
        cmd.env("PATH", "/usr/bin:/bin");
        cmd.env("HOME", &self.home);
        cmd.env("TERM", "xterm-256color");
        cmd.env("ZDOTDIR", &self.zdot);
        cmd.env("TYBA_USER_ZDOTDIR", &self.home);
        cmd
    }

    fn reserve(&self) -> Reserve {
        self.reserve_as(SessionId::new_v4())
    }

    fn reserve_as(&self, id: SessionId) -> Reserve {
        Reserve::spawn(
            self.app.clone(),
            &self.pool,
            id,
            self.cmd(),
            &self.home,
            &self.fifos,
            (80, 24),
        )
        .expect("a reserva sobe")
    }

    fn ready(&self) -> Reserve {
        let reserve = self.reserve();
        until("o shell chegar ao FIFO", || reserve.reached());
        reserve
    }

    /// Entrega em `dir` e devolve a pasta que o `.zlogin` da fixture gravou.
    fn landed(&self, dir: &Path) -> String {
        let out = self.home.join("landed");
        let _ = std::fs::remove_file(&out);
        std::fs::write(
            self.home.join(".zlogin"),
            "print -rn -- \"$PWD\" > ~/landed.tmp && mv ~/landed.tmp ~/landed\n",
        )
        .unwrap();
        let reserve = self.ready();
        let id = reserve.id;
        assert!(reserve.release(dir).is_ok());
        until("o .zlogin rodar", || out.exists());
        self.pool.kill(id).unwrap();
        std::fs::read_to_string(&out).unwrap()
    }

    fn fifo_count(&self) -> usize {
        std::fs::read_dir(&self.fifos).unwrap().count()
    }
}

#[test]
fn the_fifo_is_private_and_goes_away_with_the_reserve() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let handoff = Handoff::create(dir.path(), SessionId::new_v4()).unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&handoff.dir), 0o700);
    let meta = std::fs::symlink_metadata(handoff.fifo()).unwrap();
    assert!(meta.file_type().is_fifo());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert!(!handoff.reached());
    let path = handoff.dir.clone();
    drop(handoff);
    assert!(!path.exists());
}

fn hold_reader(fifo: &Path) -> File {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(fifo)
        .unwrap()
}

/// Um `fork` simultâneo herda a ponta de leitura do `create`: o FIFO tem
/// leitor, mas não é o shell. Só o `ready` dele, com leitor, conta.
#[test]
fn a_reader_that_is_not_the_shell_does_not_make_it_ready() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = Handoff::create(dir.path(), SessionId::new_v4()).unwrap();
    let leaked = hold_reader(&handoff.fifo());
    assert!(!handoff.reached(), "leitor herdado");
    std::fs::write(handoff.dir.join(READY), "").unwrap();
    assert!(handoff.reached(), "avisou e está lá");
    drop(leaked);
    // Espera: o `fork` de outro teste em paralelo pode segurar a ponta.
    until("avisou e morreu: não serve", || !handoff.reached());
}

/// O mesmo com o shell de verdade: lendo o rc, um pedido não leva a reserva.
#[test]
fn a_request_during_the_rc_never_gets_the_reserve() {
    if !has_zsh() {
        return;
    }
    let b = bench("while [[ ! -e ~/go ]]; do sleep 0.02; done\n");
    let warm = WarmShell::default();
    let (wanted, rc) = (recipe(&b.cmd()), RcStamp::of(&b.home));
    assert!(warm.set_enabled(true).is_none());
    assert!(warm.fill(|_| Some(b.reserve())).is_none());
    let fifo = warm.slot.lock().reserve.as_ref().unwrap().handoff.fifo();
    let _leaked = hold_reader(&fifo);
    assert!(matches!(warm.take(&wanted, &rc), Taken::None));
    std::fs::write(b.home.join("go"), "").unwrap();
    let mut got = None;
    until("a reserva servir", || {
        if let Taken::Ready(r) = warm.take(&wanted, &rc) {
            got = Some(r);
        }
        got.is_some()
    });
    b.pool.kill(got.unwrap().id).unwrap();
}

/// Duas instâncias nos mesmos dados: a faxina de uma nunca encosta na reserva
/// da outra, nem no FIFO dela, e só apaga a de um core morto.
#[test]
fn the_boot_sweeps_only_what_a_dead_core_left() {
    let root = tempfile::tempdir().unwrap();
    let live = Handoff::create(root.path(), SessionId::new_v4()).unwrap();
    // A entrega da outra instância, no meio do caminho: nenhum byte some.
    let mut reader = hold_reader(&live.fifo());
    (&live.writer).write_all(b"/pasta\0").unwrap();
    let crashed = Handoff::create(root.path(), SessionId::new_v4()).unwrap();
    let orphan = crashed.dir.clone();
    // A queda: a trava solta sem o `Drop` apagar a pasta.
    let kept = root.path().join("kept");
    std::fs::rename(&orphan, &kept).unwrap();
    drop(crashed);
    std::fs::rename(&kept, &orphan).unwrap();
    // A outra instância entre o `mkdir` e a trava, e logo antes do `mkfifo`.
    let newborn = root.path().join(SessionId::new_v4().to_string());
    std::fs::create_dir(&newborn).unwrap();
    let locking = root.path().join(SessionId::new_v4().to_string());
    std::fs::create_dir(&locking).unwrap();
    let _held = hold_lock(&locking).unwrap();
    let other = root.path().join("outra-coisa");
    std::fs::create_dir(&other).unwrap();

    // Espera: o `fork` de outro teste em paralelo pode segurar a trava.
    until("o órfão sair", || {
        sweep_leftovers_in(root.path());
        !orphan.exists()
    });
    assert!(live.fifo().exists() && newborn.exists() && locking.exists() && other.exists());
    let mut got = [0u8; 16];
    let n = std::io::Read::read(&mut reader, &mut got).unwrap();
    assert_eq!(&got[..n], b"/pasta\0");
}

/// A pasta é dado: nome que parece comando, opção ou expansão não roda nada.
#[test]
fn the_folder_is_never_read_as_a_command() {
    if !has_zsh() {
        return;
    }
    let b = bench("PS1='%# '\n");
    for name in [
        "$(touch pwned)",
        "`touch pwned`; touch pwned",
        "-P +1 ~ *",
        "com espaço\ne quebra 'aspas\" \\",
    ] {
        let dir = b.root.join(name);
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(b.landed(&dir), dir.to_str().unwrap());
        assert!(!dir.join("pwned").exists());
    }
    assert!(!b.home.join("pwned").exists());
}

#[test]
fn a_folder_that_is_gone_lands_at_home() {
    if !has_zsh() {
        return;
    }
    let b = bench("PS1='%# '\n");
    assert_eq!(b.landed(&b.root.join("sumiu")), b.home.to_str().unwrap());
}

/// O core morreu: a ponta de escrita fecha e o shell sai sozinho, parado no
/// FIFO ou ainda lendo o rc. Não roda o `.zlogout` nem mexe no histórico.
#[test]
fn a_reserve_without_its_core_leaves_by_itself() {
    if !has_zsh() {
        return;
    }
    let b = bench("sleep 0.5\nHISTFILE=~/hist SAVEHIST=10 HISTSIZE=10\n");
    std::fs::write(b.home.join(".zlogout"), "touch ~/logout-ran\n").unwrap();
    std::fs::write(b.home.join("hist"), "fixture\n").unwrap();
    for waits in [true, false] {
        let reserve = if waits { b.ready() } else { b.reserve() };
        let exit = Arc::clone(&reserve.exit);
        // Sem `kill`: só o que a morte do core faria, com o arquivo no lugar.
        let dir = reserve.handoff.dir.clone();
        let keep = b.root.join("kept");
        std::fs::rename(&dir, &keep).unwrap();
        drop(reserve);
        std::fs::rename(&keep, &dir).unwrap();
        until("o shell sair", || exit.lock().exited);
        std::fs::remove_dir_all(&dir).unwrap();
    }
    assert!(!b.home.join("logout-ran").exists());
    assert_eq!(
        std::fs::read_to_string(b.home.join("hist")).unwrap(),
        "fixture\n"
    );
}

/// Um job do rc em segundo plano faz o zsh recusar o `exit` (CHECK_JOBS): a
/// reserva sem core sai assim mesmo, sem chegar ao prompt.
#[test]
fn a_background_job_in_the_rc_does_not_keep_the_reserve_alive() {
    if !has_zsh() {
        return;
    }
    let b = bench("setopt check_jobs check_running_jobs\nsleep 60 &\nprint $! > ~/job\n");
    let _jobs = KillJobs(b.home.join("job"));
    std::fs::write(b.home.join(".zlogin"), "touch ~/went-on\n").unwrap();
    let reserve = b.ready();
    let exit = Arc::clone(&reserve.exit);
    let (dir, keep) = (reserve.handoff.dir.clone(), b.root.join("kept"));
    std::fs::rename(&dir, &keep).unwrap();
    drop(reserve);
    until("o shell sair", || exit.lock().exited);
    assert!(!b.home.join("went-on").exists(), "seguiu para o prompt");
}

/// O shell que sai sem ter sido sessão não roda nada do dono: nem `zshexit`,
/// nem `trap EXIT`, nem `.zlogout`.
#[test]
fn a_discarded_reserve_runs_none_of_the_exit_hooks() {
    if !has_zsh() {
        return;
    }
    let b = bench("zshexit() { touch ~/hook-ran }\ntrap 'touch ~/hook-ran' EXIT\n");
    std::fs::write(b.home.join(".zlogout"), "touch ~/hook-ran\n").unwrap();
    let reserve = b.ready();
    let exit = Arc::clone(&reserve.exit);
    let (dir, keep) = (reserve.handoff.dir.clone(), b.root.join("kept"));
    std::fs::rename(&dir, &keep).unwrap();
    drop(reserve);
    until("o shell sair", || exit.lock().exited);
    assert!(!b.home.join("hook-ran").exists());
}

/// Opção, função e alias do usuário não mudam a espera: ela para no FIFO e sai
/// na pasta pedida. Fora daqui o `ignore_braces` (e o `emulate sh`, que o liga):
/// com ele o zsh já não lê o rc do TYBA inteiro, que vem antes da espera, e a
/// reserva cai no prazo.
#[test]
fn the_wait_is_immune_to_what_the_rc_changes() {
    if !has_zsh() {
        return;
    }
    for rc in [
        "setopt no_clobber",
        "read() { : }",
        "exec() { : }; kill() { : }; local() { : }; typeset() { : }; unset() { : }",
        "cd() { : }; alias cd=: read=: exec=: kill=: unset=: builtin=: emulate=:",
        "alias -g -- '-r=-q'",
        "setopt ksh_arrays sh_word_split no_unset glob_subst err_exit extended_glob",
        "emulate ksh",
    ] {
        let b = bench(&format!("{rc}\n"));
        let dir = b.root.join("com espaço");
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(b.landed(&dir), dir.to_str().unwrap(), "{rc}");
    }
}

/// O `chpwd` do usuário roda com as opções dele, não com as da espera.
#[test]
fn chpwd_sees_the_users_options() {
    if !has_zsh() {
        return;
    }
    let b =
        bench("setopt no_clobber extended_glob\nchpwd() { setopt > ~/seen }\nsetopt > ~/mine\n");
    b.landed(&b.root);
    let read = |name| {
        let text = std::fs::read_to_string(b.home.join(name)).unwrap();
        // O zsh põe esta sozinho dentro de função.
        text.lines()
            .filter(|l| *l != "localoptions")
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert!(read("mine").contains(&"noclobber".to_string()));
    assert_eq!(read("mine"), read("seen"));
}

/// Avisou e largou o FIFO sem entrega: sai da vaga depois da folga, e uma
/// thread só acompanha a vaga.
#[test]
fn a_reserve_that_leaves_the_fifo_is_given_up() {
    if !has_zsh() {
        return;
    }
    let b = bench("PS1='%# '\n");
    let warm = WarmShell::default();
    assert!(warm.set_enabled(true).is_none());
    assert!(warm.fill(|_| Some(b.ready())).is_none());
    assert!(warm.watch() && !warm.watch(), "um posto só");
    assert!(matches!(warm.settle(), Settled::Done));
    // Um leitor que não é o shell toma a entrega dele: ele segue sem a vaga.
    {
        let slot = warm.slot.lock();
        let handoff = &slot.reserve.as_ref().unwrap().handoff;
        (&handoff.writer).write_all(b"/\0").unwrap();
    }
    until("largar o FIFO", || {
        !warm.slot.lock().reserve.as_ref().unwrap().reached()
    });
    assert!(warm.watch(), "o posto ficou livre");
    let mut why = None;
    until("desistir", || match warm.settle() {
        Settled::Waiting => false,
        Settled::GaveUp(r, reason) => {
            b.pool.kill(r.id).unwrap();
            why = Some(reason);
            true
        }
        Settled::Exited(_) | Settled::Done => true,
    });
    assert_eq!(why, Some(GaveUp::NeverReady));
    assert!(warm.watch(), "livre de novo");
}

/// Ninguém lê a entrega, ou não há mais ninguém: o erro volta no prazo.
#[test]
fn an_unread_delivery_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut handoff = Handoff::create(dir.path(), SessionId::new_v4()).unwrap();
    let reader = hold_reader(&handoff.fifo());
    let short = Duration::from_millis(20);
    assert_eq!(
        handoff.send(Path::new("/x"), short),
        Err(Undelivered::Ignored)
    );
    drop(reader);
    // Espera: o `fork` de outro teste em paralelo pode segurar a ponta.
    until("sem leitor", || {
        handoff.send(Path::new("/x"), short) == Err(Undelivered::Gone)
    });
}

/// Largar o FIFO não é recibo: quem morre depois de receber também o larga. Só
/// o `taken` do shell prova que ele leu.
#[test]
fn only_the_receipt_proves_the_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let mut handoff = Handoff::create(dir.path(), SessionId::new_v4()).unwrap();
    let reader = hold_reader(&handoff.fifo());
    let leaves = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        drop(reader);
    });
    assert_eq!(
        handoff.send(Path::new("/x"), WAIT),
        Err(Undelivered::Ignored),
        "largou sem recibo"
    );
    leaves.join().unwrap();
    let _reader = hold_reader(&handoff.fifo());
    std::fs::write(handoff.dir.join(TAKEN), "").unwrap();
    assert_eq!(handoff.send(Path::new("/x"), WAIT), Ok(()));
}

/// Para o shell de `pid` onde está e o mata logo depois: o que recebe a
/// entrega e morre sem a ler.
fn dies_with_the_delivery(pid: u32) -> std::thread::JoinHandle<()> {
    let pid = pid as libc::pid_t;
    // SAFETY: o shell que a fixture subiu.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        // SAFETY: o mesmo.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    })
}

/// O shell morre entre receber a pasta e a ler: a entrega é recusada, e não
/// vira um pane de shell morto.
#[test]
fn a_shell_that_dies_with_the_delivery_unread_is_not_handed_over() {
    if !has_zsh() {
        return;
    }
    let b = bench("PS1='%# '\n");
    let reserve = b.ready();
    let dies = dies_with_the_delivery(b.pool.leader_pid(reserve.id).unwrap());
    let Err((reserve, why)) = reserve.release(&b.root) else {
        panic!("entregue sem recibo");
    };
    assert_eq!(why, Undelivered::Ignored);
    dies.join().unwrap();
    b.pool.kill(reserve.id).unwrap();
}

/// A reserva guarda o que o rc exportou quando subiu: passada a idade máxima
/// ela não é entregue, mesmo casando em tudo.
#[test]
fn a_reserve_past_its_age_is_not_handed_over() {
    if !has_zsh() {
        return;
    }
    let b = bench("PS1='%# '\n");
    let warm = WarmShell::default();
    let (wanted, rc) = (recipe(&b.cmd()), RcStamp::of(&b.home));
    assert!(warm.set_enabled(true).is_none());
    let born = |warm: &WarmShell| {
        assert!(warm.fill(|_| Some(b.ready())).is_none());
        warm.slot.lock().reserve.as_ref().unwrap().spawned_at
    };
    let at = born(&warm) + MAX_AGE;
    let Taken::Stale(old) = warm.take_at(&wanted, &rc, at + Duration::from_secs(1), None) else {
        panic!("velha demais");
    };
    b.pool.kill(old.id).unwrap();
    assert_eq!(warm.id(), None);
    let at = born(&warm) + MAX_AGE;
    let Taken::Ready(fresh) = warm.take_at(&wanted, &rc, at, None) else {
        panic!("no limite ainda serve");
    };
    b.pool.kill(fresh.id).unwrap();
}

/// A reserva que subiu antes do acesso total ao disco não o tem: não é
/// entregue, pelo mesmo critério que lista os panes a reabrir.
#[test]
fn a_reserve_from_before_the_disk_grant_is_not_handed_over() {
    if !has_zsh() {
        return;
    }
    let b = bench("PS1='%# '\n");
    let warm = WarmShell::default();
    let (wanted, rc) = (recipe(&b.cmd()), RcStamp::of(&b.home));
    assert!(warm.set_enabled(true).is_none());
    for (after_birth, fits) in [
        (Some(Duration::from_millis(1)), false),
        (Some(Duration::ZERO), true),
        (None, true),
    ] {
        assert!(warm.fill(|_| Some(b.ready())).is_none());
        let born = warm.slot.lock().reserve.as_ref().unwrap().spawned_at;
        // `None`: liberado antes desta execução, e a reserva é sempre dela.
        let grant = after_birth.map_or(Grant::BeforeRun, |d| Grant::At(born + d));
        let now = born + Duration::from_secs(1);
        let (reserve, handed) = match warm.take_at(&wanted, &rc, now, Some(grant)) {
            Taken::Ready(r) => (r, true),
            Taken::Stale(r) => (r, false),
            Taken::None => panic!("pronta: {grant:?}"),
        };
        b.pool.kill(reserve.id).unwrap();
        assert_eq!(handed, fits, "{grant:?}");
        assert_eq!(warm.id(), None);
    }
}

/// O PTY da reserva entra no pool antes de ela entrar na vaga: o id já é o da
/// vaga, senão o "Encerrar todas" a mataria como sessão do dono.
#[test]
fn a_reserve_still_rising_is_already_known_by_its_id() {
    if !has_zsh() {
        return;
    }
    let b = bench("PS1='%# '\n");
    let warm = WarmShell::default();
    assert!(warm.set_enabled(true).is_none());
    let mut rising = None;
    assert!(warm
        .fill(|id| {
            let reserve = b.reserve_as(id);
            assert!(b.pool.ids().contains(&id));
            assert_eq!(warm.id(), Some(id), "no pool e fora da vaga");
            rising = Some(id);
            Some(reserve)
        })
        .is_none());
    assert_eq!(warm.id(), rising);
    b.pool.kill(warm.close().unwrap().id).unwrap();
    assert_eq!(warm.id(), None);

    // O spawn que falha não deixa id para trás.
    let warm = WarmShell::default();
    assert!(warm.set_enabled(true).is_none());
    assert!(warm.fill(|_| None).is_none());
    assert_eq!(warm.id(), None);
}

/// Morta de fora antes do `ready`, a reserva não acusa o rc: a próxima tenta de
/// novo. Só [`MAX_EARLY_EXITS`] seguidas desistem, e um `ready` zera a conta.
#[test]
fn a_reserve_killed_before_it_is_ready_does_not_blame_the_rc() {
    if !has_zsh() {
        return;
    }
    let b = bench("while [[ ! -e ~/go ]]; do sleep 0.02; done\n");
    let go = b.home.join("go");
    let warm = WarmShell::default();
    assert!(warm.set_enabled(true).is_none());
    // `true`: a vaga desistiu do rc.
    let killed = || {
        assert!(warm.fill(|_| Some(b.reserve())).is_none());
        let pid = b.pool.leader_pid(warm.id().unwrap()).unwrap();
        // SAFETY: o shell que a fixture subiu.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        let mut blamed = None;
        until("a morte chegar", || {
            let (reserve, gave_up) = match warm.settle() {
                Settled::Waiting => return false,
                Settled::Exited(r) => (r, false),
                Settled::GaveUp(r, why) => {
                    assert_eq!(why, GaveUp::NeverReady);
                    (r, true)
                }
                Settled::Done => panic!("nunca ficou pronta"),
            };
            b.pool.kill(reserve.id).unwrap();
            blamed = Some(gave_up);
            true
        });
        assert_eq!(warm.gave_up().is_some(), blamed.unwrap());
        blamed.unwrap()
    };
    for _ in 1..MAX_EARLY_EXITS {
        assert!(!killed());
    }

    std::fs::write(&go, "").unwrap();
    assert!(warm.fill(|_| Some(b.ready())).is_none());
    assert!(matches!(warm.settle(), Settled::Done));
    let (wanted, rc) = (recipe(&b.cmd()), RcStamp::of(&b.home));
    let Taken::Ready(reserve) = warm.take(&wanted, &rc) else {
        panic!("pronta");
    };
    b.pool.kill(reserve.id).unwrap();
    std::fs::remove_file(&go).unwrap();

    for _ in 1..MAX_EARLY_EXITS {
        assert!(!killed(), "o `ready` zerou a conta");
    }
    assert!(killed(), "seguidas demais");
}

/// Liga a vaga com a reserva de `b` e espera o veredito. `expired`: o prazo já
/// passou (o teste não espera os 15 s).
fn verdict(b: &Bench, expired: bool) -> (WarmShell, Option<GaveUp>) {
    let warm = WarmShell::default();
    assert!(warm.set_enabled(true).is_none());
    assert!(warm.fill(|_| Some(b.reserve())).is_none());
    if expired {
        // O rc chegou ao que o prende antes de o prazo vencer.
        until("o rc rodar", || b.home.join("rc-ran").exists());
        assert!(matches!(warm.settle(), Settled::Waiting));
        warm.slot.lock().reserve.as_mut().unwrap().ready_by = Instant::now();
    }
    let mut why = None;
    until("o veredito", || match warm.settle() {
        Settled::Waiting => false,
        Settled::GaveUp(reserve, reason) => {
            let pid = b.pool.leader_pid(reserve.id);
            b.pool.kill(reserve.id).unwrap();
            if let Some(pid) = pid {
                until("a reserva morrer", || !alive(pid));
            }
            why = Some(reason);
            true
        }
        // Uma saída só não acusa o rc: a próxima reposição.
        Settled::Exited(reserve) => {
            b.pool.kill(reserve.id).unwrap();
            assert_eq!(warm.gave_up(), None);
            assert!(warm.fill(|_| Some(b.reserve())).is_none());
            false
        }
        Settled::Done => true,
    });
    (warm, why)
}

/// O rc que pergunta algo, o que troca de shell e o que sai no meio: a vaga
/// desiste, e só outro rc, outro env ou a chave religada a fazem tentar.
#[test]
fn an_rc_that_never_gets_there_is_given_up_until_it_changes() {
    if !has_zsh() {
        return;
    }
    for (rc, expired) in [
        ("touch ~/rc-ran\nread answer\n", true),
        ("touch ~/rc-ran\nexec /bin/sh -i\n", true),
        ("exit 0\n", false),
    ] {
        let b = bench(rc);
        let (warm, why) = verdict(&b, expired);
        assert_eq!(why, Some(GaveUp::NeverReady), "{rc:?}");
        assert_eq!((warm.gave_up(), warm.id()), (why, None));
        assert_eq!(b.fifo_count(), 0);

        let (same, stamp) = (recipe(&b.cmd()), RcStamp::of(&b.home));
        assert!(warm.gave_up_on(&same, &stamp));
        std::fs::write(b.home.join(".zshrc"), "PS1='%# ' # corrigido\n").unwrap();
        assert!(!warm.gave_up_on(&same, &RcStamp::of(&b.home)), "rc mudou");
        assert_eq!(warm.gave_up(), None);
    }

    let b = bench("exit 0\n");
    let (same, stamp) = (recipe(&b.cmd()), RcStamp::of(&b.home));
    let mut other = b.cmd();
    other.env("EDITOR", "outro");
    let (warm, _) = verdict(&b, false);
    assert!(!warm.gave_up_on(&recipe(&other), &stamp), "env mudou");
    let (warm, _) = verdict(&b, false);
    assert!(warm.set_enabled(false).is_none() && warm.set_enabled(true).is_none());
    assert!(!warm.gave_up_on(&same, &stamp), "chave religada");
}

/// O `cd` do próprio rc venceria a pasta pedida num pane comum: essa reserva
/// não serve. O que vai e volta serve.
#[test]
fn an_rc_that_changes_folder_is_given_up_without_waiting() {
    if !has_zsh() {
        return;
    }
    let (_, why) = verdict(&bench("cd /\n"), false);
    assert_eq!(why, Some(GaveUp::ChangesFolder));
    let b = bench("cd /\ncd ~\n");
    let (warm, why) = verdict(&b, false);
    assert_eq!(why, None);
    b.pool.kill(warm.close().unwrap().id).unwrap();
}

/// Já na pasta pedida, a entrega não faz `cd`: o `chpwd` do usuário não roda,
/// como não roda no shell que nasce nela. Em outra pasta, roda uma vez.
#[test]
fn the_handoff_runs_chpwd_only_when_the_folder_changes() {
    if !has_zsh() {
        return;
    }
    let b = bench("chpwd() { print x >> ~/chpwd-ran }\n");
    let ran = || std::fs::read_to_string(b.home.join("chpwd-ran")).unwrap_or_default();
    assert_eq!(b.landed(&b.home), b.home.to_str().unwrap());
    assert_eq!(ran(), "");
    assert_eq!(b.landed(&b.root), b.root.to_str().unwrap());
    assert_eq!(ran(), "x\n");
}

#[test]
fn the_slot_holds_one_reserve_and_gives_back_what_no_longer_fits() {
    if !has_zsh() {
        return;
    }
    let b = bench("sleep 0.5\n");
    let warm = WarmShell::default();
    let rc = RcStamp::of(&b.home);
    let wanted = recipe(&b.cmd());
    let discard = |r: Reserve| b.pool.kill(r.id).unwrap();

    assert!(warm.fill(|_| panic!("desligada não sobe nada")).is_none());
    assert!(warm.set_enabled(true).is_none());
    assert!(warm.fill(|_| Some(b.reserve())).is_none());
    let id = warm.id().unwrap();
    assert!(warm.fill(|_| panic!("já há uma")).is_none());

    // Lendo o rc: não serve ainda, mas fica.
    assert!(matches!(warm.take(&wanted, &rc), Taken::None));
    assert_eq!(warm.id(), Some(id));
    until("a reserva ficar pronta", || {
        warm.slot.lock().reserve.as_ref().unwrap().reached()
    });
    let Taken::Ready(reserve) = warm.take(&wanted, &rc) else {
        panic!("pronta e casando: entrega");
    };
    assert_eq!((reserve.id, warm.id()), (id, None));
    discard(reserve);

    // Env diferente, rc editado, shell que saiu: nenhum serve.
    let mut other = b.cmd();
    other.env("EDITOR", "outro");
    assert!(warm.fill(|_| Some(b.ready())).is_none());
    let Taken::Stale(r) = warm.take(&recipe(&other), &rc) else {
        panic!("env diferente");
    };
    discard(r);
    assert!(warm.fill(|_| Some(b.ready())).is_none());
    std::fs::write(b.home.join(".zshrc"), "sleep 0.1 # editado\n").unwrap();
    let edited = RcStamp::of(&b.home);
    let Taken::Stale(r) = warm.take(&wanted, &edited) else {
        panic!("rc editado");
    };
    discard(r);
    assert!(warm.fill(|_| Some(b.ready())).is_none());
    b.pool.terminate(warm.id().unwrap()).unwrap();
    until("a saída chegar", || {
        warm.slot
            .lock()
            .reserve
            .as_ref()
            .unwrap()
            .exit
            .lock()
            .exited
    });
    let Taken::Stale(r) = warm.take(&wanted, &edited) else {
        panic!("shell que saiu");
    };
    discard(r);

    // Desligada ou fechada no meio do spawn: a reserva volta para morrer.
    let lost = warm.fill(|_| {
        let r = b.reserve();
        assert!(warm.set_enabled(false).is_none());
        Some(r)
    });
    discard(lost.expect("devolvida"));
    assert!(warm.set_enabled(true).is_none());
    assert!(warm.close().is_none());
    assert!(warm.fill(|_| panic!("fechando")).is_none());
    assert_eq!(b.fifo_count(), 0, "nenhum FIFO fica");
}

// --- A sessão de verdade -----------------------------------------------------
//
// O `create_shell_session` lê HOME, SHELL e a pasta de dados do processo. Para
// nunca encostar no rc real, o corpo roda num processo filho (este binário, só
// com o teste `child_*`) cujo env é todo da fixture.

/// Um rc com o que difere entre nascer na pasta e chegar nela: gancho de
/// `chpwd` (o `.nvmrc`), AUTO_PUSHD, pilha própria, `cd` trocado por função.
const RC: &str = r#"
PS1='%~ %# '
setopt auto_pushd no_clobber extended_glob
read() { print -r -- 'read do usuario' }
HISTFILE=~/hist HISTSIZE=50 SAVEHIST=50
export FROM_RC=1
cd() { print -r -- "cd do usuario"; builtin cd "$@"; }
use_version() {
  if [[ -r .fixture-version ]]; then export FIXTURE_VERSION="$(<.fixture-version)"
  else export FIXTURE_VERSION=default; fi
}
autoload -Uz add-zsh-hook
add-zsh-hook chpwd use_version
use_version
env > ~/rc-env
report() {
  {
    env | LC_ALL=C sort
    print -r -- "pwd=$PWD oldpwd=$OLDPWD size=${COLUMNS}x${LINES} dirs=${(j:|:)dirstack}"
    print -r -- "stty=$(stty size)"
    print -r -- "hist=$(fc -l -n 1 1)"
    setopt
    print -rl -- ${(ok)functions} ${(ok)aliases}
    print -rl -- ${(ok)parameters}
    print -r -- "precmd=$precmd_functions chpwd=$chpwd_functions"
    print -r -- "fds=$(ls /dev/fd | wc -l)"
  } > $1.tmp 2>&1
  mv $1.tmp $1
}
"#;

fn run_child(name: &str) {
    if !has_zsh() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (home, temp) = (root.join("home"), root.join("t"));
    for dir in [&home, &temp] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::write(home.join(".zshrc"), RC).unwrap();
    std::fs::write(home.join("hist"), "echo fixture-history\n").unwrap();
    let zsh = ["/bin/zsh", "/usr/bin/zsh"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or("zsh");
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--ignored", "--nocapture"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("SHELL", zsh)
        .env("TMPDIR", &temp)
        .env("LANG", "en_US.UTF-8")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    println!("{text}");
    assert!(
        out.status.success() && text.contains("1 passed"),
        "filho falhou:\n{text}"
    );
}

struct World {
    _app: tauri::App<MockRuntime>,
    app: AppHandle<MockRuntime>,
    home: PathBuf,
    pool: crate::pty::SharedPtyPool,
    sessions: SessionManager,
}

impl Drop for World {
    fn drop(&mut self) {
        self.pool.kill_all();
    }
}

fn world() -> World {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    assert!(
        std::env::var_os("TMPDIR").is_some_and(|t| Path::new(&t).parent() == home.parent()),
        "só dentro do `run_child`: nunca com a HOME real"
    );
    let app = tauri::test::mock_app();
    World {
        app: app.handle().clone(),
        _app: app,
        home,
        pool: Arc::new(PtyPool::new()),
        sessions: SessionManager::new(Arc::new(Store::open_in_memory().unwrap())),
    }
}

impl World {
    fn opts(&self, cwd: &Path) -> CreateSessionOpts {
        serde_json::from_value(serde_json::json!({
            "kind": serde_json::to_value(SessionKind::Shell).unwrap(),
            "title": "aba", "cwd": cwd, "cols": 120, "rows": 40,
        }))
        .unwrap()
    }

    fn open(&self, cwd: &Path) -> (Session, Receiver<SessionId>) {
        let (tx, rx) = channel();
        let session = self
            .sessions
            .create_shell_session(self.app.clone(), &self.pool, self.opts(cwd), move |id| {
                let _ = tx.send(id);
            })
            .unwrap();
        (session, rx)
    }

    fn prompt(&self, id: SessionId) {
        let gate = self.pool.line_editor_gate(id).unwrap();
        assert!(gate.wait_open(WAIT), "sem prompt");
    }

    fn fill(&self) -> (SessionId, u32) {
        self.sessions.fill_warm(&self.app, &self.pool);
        let id = self.sessions.warm_id().expect("há reserva");
        until("a reserva ficar pronta", || {
            let slot = self.sessions.warm.slot.lock();
            slot.reserve.as_ref().unwrap().reached()
        });
        (id, self.pool.leader_pid(id).unwrap())
    }

    /// O que o shell de `s` diz de si, sem o que é de cada sessão.
    fn report(&self, s: &Session) -> String {
        self.prompt(s.id);
        let out = self.home.join(format!("report-{}", s.id));
        self.pool
            .write(s.id, format!("report {}\r", out.display()).as_bytes())
            .unwrap();
        until("o relatório", || out.exists());
        let raw = std::fs::read_to_string(&out).unwrap();
        let token = raw
            .lines()
            .find_map(|l| l.strip_prefix("TYBA_PANE_TOKEN="))
            .expect("token no env");
        assert_eq!(self.sessions.session_for_pane_token(token), Some(s.id));
        raw.replace(token, "<token>")
            .replace(&s.id.to_string(), "<id>")
    }
}

#[test]
fn a_handed_over_session_equals_a_fresh_one() {
    run_child("session::warm::tests::child_equivalence");
}

#[test]
#[ignore = "roda só pelo `run_child`"]
fn child_equivalence() {
    let w = world();
    let real = w.home.join("projeto");
    std::fs::create_dir(&real).unwrap();
    std::fs::write(real.join(".fixture-version"), "20").unwrap();
    let link = w.home.join("atalho");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let (cold, _rx) = w.open(&link);
    let cold_report = w.report(&cold);
    assert!(w.sessions.warm_id().is_none(), "desligada: nenhuma reserva");

    w.sessions.set_warm_shell(&w.pool, true);
    let (id, _) = w.fill();
    let rc_env = std::fs::read_to_string(w.home.join("rc-env")).unwrap();
    assert!(!rc_env.contains("WARM"), "o rc do usuário não vê o FIFO");
    assert!(w.sessions.get(id).is_none(), "a reserva não é sessão");

    assert_ne!(w.pool.shell_at_prompt(id), Some(true), "à espera");
    let (warm, exit) = w.open(&link);
    assert_eq!(warm.id, id, "a sessão é a reserva");
    let warm_report = w.report(&warm);
    for (c, h) in cold_report.lines().zip(warm_report.lines()) {
        assert_eq!(c, h);
    }
    assert_eq!(cold_report, warm_report);
    assert!(warm_report.contains("FIXTURE_VERSION=20"), "chpwd rodou");
    assert!(warm_report.contains("size=120x40"));

    // O que o core sabe das duas.
    let mut same = warm.clone();
    same.id = cold.id;
    same.created_at = cold.created_at;
    assert_eq!(
        serde_json::to_value(&same).unwrap(),
        serde_json::to_value(&cold).unwrap()
    );
    for s in [&cold, &warm] {
        until("o prompt de volta", || {
            w.pool.shell_at_prompt(s.id) == Some(true)
        });
        assert_eq!(w.pool.prompt_mode(s.id), Some(true));
        assert_eq!(w.pool.hook_expected(s.id), Some(true));
        assert_eq!(w.pool.last_exit_code(s.id), Some(0));
        assert_eq!(w.pool.shown_cwd(s.id).unwrap().cwd, real.to_str().unwrap());
        assert_eq!(
            w.pool.shell_boot(s.id).unwrap().rc.as_deref(),
            Some("~/.zshrc")
        );
    }
    w.pool.write(id, b"exit\r").unwrap();
    assert_eq!(exit.recv_timeout(WAIT), Ok(id), "a saída acha a sessão");
    w.pool.kill_all();
}

#[test]
fn only_a_plain_shell_takes_the_reserve_and_none_is_left_behind() {
    run_child("session::warm::tests::child_lifecycle");
}

#[test]
#[ignore = "roda só pelo `run_child`"]
fn child_lifecycle() {
    let w = world();
    w.sessions.set_warm_shell(&w.pool, true);
    let (id, pid) = w.fill();

    // Env do grafo e nó do Orbit: caminho de sempre, e a reserva fica.
    let graph = [("FIXTURE".to_string(), "1".to_string())];
    for (owner, env) in [
        (SessionOwner::Orbit, &graph[..]),
        (SessionOwner::Grid, &graph[..]),
        (SessionOwner::Orbit, &[][..]),
    ] {
        let s = w
            .sessions
            .create_shell_session_as(w.app.clone(), &w.pool, w.opts(&w.home), owner, env, |_| {})
            .unwrap();
        assert_ne!(s.id, id);
    }
    assert_eq!(w.sessions.warm_id(), Some(id));

    // Preferência que muda o env do shell: a reserva velha morre.
    w.sessions
        .store
        .set_setting("pref.promptMode", "off")
        .unwrap();
    let (s, _) = w.open(&w.home);
    assert_ne!(s.id, id);
    assert_eq!(w.sessions.warm_id(), None);
    until("a reserva velha morrer", || !alive(pid));
    assert!(!w.sessions.pane_tokens.lock().contains_key(&id));

    // Desligar a flag e fechar o app não deixam ninguém.
    let (id, pid) = w.fill();
    w.sessions.set_warm_shell(&w.pool, false);
    until("desligar mata", || !alive(pid));
    assert!(!w.pool.is_alive(id));
    w.sessions.set_warm_shell(&w.pool, true);
    let (_, pid) = w.fill();
    w.sessions.close_warm(&w.pool);
    until("fechar mata", || !alive(pid));
    w.sessions.fill_warm(&w.app, &w.pool);
    assert_eq!(w.sessions.warm_id(), None, "fechando não repõe");
    assert_eq!(std::fs::read_dir(fifo_dir().unwrap()).unwrap().count(), 0);
    w.pool.kill_all();
}

/// Pela sessão: o rc que não serve fica de fora até mudar, sem sobrar token nem
/// processo, e o pane abre como sempre.
#[test]
fn a_session_stops_refilling_until_the_rc_changes() {
    run_child("session::warm::tests::child_gives_up");
}

#[test]
#[ignore = "roda só pelo `run_child`"]
fn child_gives_up() {
    let w = world();
    let rc = w.home.join(".zshrc");
    std::fs::write(&rc, format!("{RC}builtin cd /\n")).unwrap();
    w.sessions.set_warm_shell(&w.pool, true);
    for _ in 0..2 {
        w.sessions.fill_warm(&w.app, &w.pool);
        w.sessions.settle_warm(&w.pool);
        assert_eq!(w.sessions.warm_gave_up(), Some(GaveUp::ChangesFolder));
        assert_eq!(w.sessions.warm_id(), None);
        assert!(w.sessions.pane_tokens.lock().is_empty());
        assert!(w.pool.ids().is_empty());
    }
    let (s, _rx) = w.open(&w.home);
    w.prompt(s.id);
    std::fs::write(&rc, RC).unwrap();
    let (id, _) = w.fill();
    w.sessions.settle_warm(&w.pool);
    assert_eq!(w.sessions.warm_gave_up(), None);
    assert_eq!(w.open(&w.home).0.id, id);
    w.pool.kill_all();
}

/// Pela sessão: a reserva morta de fora no meio do rc sai sem deixar token nem
/// PTY, e a próxima reposição sobe outra.
#[test]
fn a_session_refills_after_the_reserve_is_killed_from_outside() {
    run_child("session::warm::tests::child_killed_outside");
}

#[test]
#[ignore = "roda só pelo `run_child`"]
fn child_killed_outside() {
    let w = world();
    let rc = w.home.join(".zshrc");
    let slow = format!("while [[ ! -e ~/go ]]; do sleep 0.02; done\n{RC}");
    std::fs::write(&rc, slow).unwrap();
    w.sessions.set_warm_shell(&w.pool, true);
    w.sessions.fill_warm(&w.app, &w.pool);
    let pid = w.pool.leader_pid(w.sessions.warm_id().unwrap()).unwrap();
    // SAFETY: o shell que a fixture subiu.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    w.sessions.settle_warm(&w.pool);
    assert_eq!(w.sessions.warm_gave_up(), None);
    assert_eq!(w.sessions.warm_id(), None);
    assert!(w.sessions.pane_tokens.lock().is_empty() && w.pool.ids().is_empty());
    std::fs::write(w.home.join("go"), "").unwrap();
    let (id, _) = w.fill();
    assert_eq!(w.open(&w.home).0.id, id);
    w.pool.kill_all();
}

/// Pela sessão: o shell que morre sem ler a entrega não vira pane. O pedido
/// abre frio, nada da reserva fica, e a vaga desiste dizendo o porquê.
#[test]
fn a_session_never_gets_a_shell_that_left_the_delivery_unread() {
    run_child("session::warm::tests::child_delivery_unread");
}

#[test]
#[ignore = "roda só pelo `run_child`"]
fn child_delivery_unread() {
    let w = world();
    w.sessions.set_warm_shell(&w.pool, true);
    let (id, pid) = w.fill();
    let dies = dies_with_the_delivery(pid);
    let (s, exit) = w.open(&w.home);
    dies.join().unwrap();
    assert_ne!(s.id, id, "o pane é outro shell");
    until("a reserva morrer", || !alive(pid));
    assert!(w.sessions.get(id).is_none() && !w.pool.is_alive(id));
    assert!(!w.sessions.pane_tokens.lock().contains_key(&id));
    assert_eq!(w.sessions.warm_gave_up(), Some(GaveUp::DeliveryUnread));
    w.prompt(s.id);
    assert!(exit.try_recv().is_err(), "o pane segue aberto");
    w.sessions.fill_warm(&w.app, &w.pool);
    assert_eq!(w.sessions.warm_id(), None, "desistiu: não repõe");
    w.pool.kill_all();
}

/// O rc que tira o `read` do shell: a reserva avisa que chegou e morre em
/// seguida, com ou sem entrega. Nenhum pane aberto nessa janela é o shell
/// morto: todos chegam ao prompt.
#[test]
fn an_rc_that_disables_read_never_opens_a_dead_pane() {
    run_child("session::warm::tests::child_read_disabled");
}

#[test]
#[ignore = "roda só pelo `run_child`"]
fn child_read_disabled() {
    let w = world();
    std::fs::write(w.home.join(".zshrc"), format!("{RC}disable read\n")).unwrap();
    w.sessions.set_warm_shell(&w.pool, true);
    for _ in 0..4 {
        w.sessions.fill_warm(&w.app, &w.pool);
        if let Some(id) = w.sessions.warm_id() {
            let told = fifo_dir().unwrap().join(id.to_string()).join(READY);
            until("a reserva avisar", || told.exists());
        }
        let (s, exit) = w.open(&w.home);
        w.prompt(s.id);
        assert!(exit.try_recv().is_err(), "pane de shell morto");
    }
    w.pool.kill_all();
}

/// O pedido que difere da reserva por escolha dele (modo de perfil fixo, outro
/// tipo de sessão, outros argumentos) abre frio e a deixa intacta para o
/// próximo, em vez de a matar a cada pane.
#[test]
fn a_request_that_would_never_match_leaves_the_reserve_alone() {
    run_child("session::warm::tests::child_never_matches");
}

#[test]
#[ignore = "roda só pelo `run_child`"]
fn child_never_matches() {
    use crate::account_profile::{AccountProfile, GitAccess, ProfileColor};
    let w = world();
    // Com perfis e o contador ligado, a reserva (Automático) sobe com o gancho
    // que segue o `cd`; o pane de perfil fixo em "nenhum" não o tem.
    let elsewhere = w.home.join("acme");
    w.sessions
        .store
        .upsert_account_profile(
            &AccountProfile {
                id: "acme".into(),
                name: "acme".into(),
                color: ProfileColor::Blue,
                folders: vec![format!("{}/*", elsewhere.display())],
                git_access: GitAccess::HttpsGh,
                git_name: None,
                git_email: None,
                vars: vec![],
            },
            0,
        )
        .unwrap();
    w.sessions.set_gen_file(w.home.join("profiles.gen"));
    w.sessions.set_warm_shell(&w.pool, true);
    let (id, pid) = w.fill();
    let intact = |what: &str| {
        assert_eq!(w.sessions.warm_id(), Some(id), "{what}");
        assert!(alive(pid), "{what}");
    };

    let mut fixed = w.opts(&w.home);
    fixed.profile_mode = Some(crate::session::ProfileMode::Manual { id: None });
    let s = w
        .sessions
        .create_shell_session(w.app.clone(), &w.pool, fixed, |_| {})
        .unwrap();
    assert_ne!(s.id, id);
    intact("perfil fixo em nenhum");

    let mut other_kind = w.opts(&w.home);
    other_kind.kind = SessionKind::Ssh {
        host_id: "fixture".into(),
    };
    let s = w
        .sessions
        .create_shell_session(w.app.clone(), &w.pool, other_kind, |_| {})
        .unwrap();
    assert_ne!(s.id, id);
    intact("sessão que não é de shell");

    let (mut cmd, zdotdir) = w.sessions.warm_command().unwrap();
    cmd.arg("--no-globalrcs");
    let taken = w
        .sessions
        .take_warm(&w.pool, &cmd, Some(&zdotdir), &w.home, "aba");
    assert!(taken.is_none());
    intact("outros argumentos");

    assert_eq!(w.open(&w.home).0.id, id, "o pedido comum ainda a leva");
    w.pool.kill_all();
}

/// O `Label` da entrega falha (recusado entre o app e o daemon): a reserva
/// morre sem ser entregue, e o pane abre pelo caminho de sempre, no daemon.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_reserve_that_cannot_be_named_is_not_handed_over() {
    run_child("session::warm::tests::child_label_fails");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[ignore = "roda só pelo `run_child`"]
fn child_label_fails() {
    use crate::daemon::{client::DaemonClient, endpoint, host::Host, server::Server};
    let w = world();
    let temp = std::env::temp_dir();
    let (real, front) = (temp.join("d/s"), temp.join("p"));
    let published = endpoint::publish(&real).unwrap();
    let host = Arc::new(Host::new());
    let server = Server::new(Arc::clone(&host));
    std::thread::spawn(move || server.serve(&published.listener));
    let refuse = Arc::new(AtomicBool::new(false));
    refuse_labels(&front, real, Arc::clone(&refuse), Arc::default());
    w.pool.set_daemon(DaemonClient::connect(&front).unwrap());
    let listed = || host.list().iter().map(|p| p.id).collect::<Vec<_>>();
    let dir = w.home.join("projeto");
    std::fs::create_dir(&dir).unwrap();
    w.sessions.set_warm_shell(&w.pool, true);

    let (id, _) = w.fill();
    assert!(w.pool.in_daemon(id));
    let (s, _rx) = w.open(&dir);
    assert_eq!((s.id, listed()), (id, vec![id]), "com nome: entregue");
    w.prompt(s.id);

    let (id, pid) = w.fill();
    refuse.store(true, Ordering::SeqCst);
    let (cold, exit) = w.open(&dir);
    assert_ne!(cold.id, id);
    until("a reserva sem nome morrer", || !alive(pid));
    assert!(w.sessions.get(id).is_none() && w.sessions.warm_id().is_none());
    assert!(!w.sessions.pane_tokens.lock().contains_key(&id));
    assert!(!host.list().iter().any(|p| p.id == id));
    assert!(w.pool.in_daemon(cold.id) && listed().contains(&cold.id));
    w.prompt(cold.id);
    assert_eq!(
        w.pool.shown_cwd(cold.id).unwrap().cwd,
        dir.to_str().unwrap()
    );
    w.pool.write(cold.id, b"exit\r").unwrap();
    assert_eq!(exit.recv_timeout(WAIT), Ok(cold.id), "a saída é a do pane");
}

/// O kill que o daemon recusa não some: o `kill_checked` o conta a quem
/// descarta a reserva (que avisa no log), e o `kill` de sempre segue calado.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_kill_that_fails_is_told_to_whoever_discards_the_reserve() {
    run_child("session::warm::tests::child_kill_fails");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[ignore = "roda só pelo `run_child`"]
fn child_kill_fails() {
    use crate::daemon::{client::DaemonClient, endpoint, host::Host, server::Server};
    let w = world();
    let temp = std::env::temp_dir();
    let (real, front) = (temp.join("d/s"), temp.join("p"));
    let published = endpoint::publish(&real).unwrap();
    let server = Server::new(Arc::new(Host::new()));
    std::thread::spawn(move || server.serve(&published.listener));
    let refuse = Arc::new(AtomicBool::new(true));
    refuse_labels(&front, real, Arc::default(), Arc::clone(&refuse));
    w.pool.set_daemon(DaemonClient::connect(&front).unwrap());
    w.sessions.set_warm_shell(&w.pool, true);

    // Descartar com o kill recusado avisa no log e não quebra nada: a vaga e
    // o token saem.
    w.fill();
    w.sessions.set_warm_shell(&w.pool, false);
    assert!(w.sessions.warm_id().is_none() && w.sessions.pane_tokens.lock().is_empty());

    w.sessions.set_warm_shell(&w.pool, true);
    let (id, _) = w.fill();
    assert!(matches!(
        w.pool.kill_checked(id),
        Err(crate::pty::PtyError::Io(_))
    ));
    assert!(matches!(
        w.pool.kill_checked(id),
        Err(crate::pty::PtyError::NotFound(_))
    ));
    w.sessions.set_warm_shell(&w.pool, false);
    let (s, _rx) = w.open(&w.home);
    assert!(
        w.pool.kill(s.id).is_ok(),
        "o kill de sempre não conta a falha"
    );
    refuse.store(false, Ordering::SeqCst);
}

/// Um intermediário entre o app e o daemon que responde erro a todo `Label`
/// (com `refuse`) e a todo `Kill` (com `refuse_kills`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn refuse_labels(
    front: &Path,
    real: PathBuf,
    refuse: Arc<AtomicBool>,
    refuse_kills: Arc<AtomicBool>,
) {
    use crate::daemon::protocol::{read_frame, write_frame, Frame, Reply, Request};
    use std::os::unix::net::{UnixListener, UnixStream};
    let listener = UnixListener::bind(front).unwrap();
    std::thread::spawn(move || {
        for app in listener.incoming().flatten() {
            let daemon = UnixStream::connect(&real).unwrap();
            let to_app = Arc::new(Mutex::new(app.try_clone().unwrap()));
            let (mut from_app, mut to_daemon) = (app, daemon.try_clone().unwrap());
            let (answers, refuse) = (Arc::clone(&to_app), Arc::clone(&refuse));
            let refuse_kills = Arc::clone(&refuse_kills);
            std::thread::spawn(move || {
                while let Ok(Some(frame)) = read_frame::<Request>(&mut from_app) {
                    let sent = match frame.header {
                        Request::Label { seq, .. } if refuse.load(Ordering::SeqCst) => {
                            let message = "recusado".into();
                            let error = Frame::new(Reply::Error { seq, message });
                            write_frame(&mut *answers.lock(), &error)
                        }
                        Request::Kill { seq, .. } if refuse_kills.load(Ordering::SeqCst) => {
                            let message = "recusado".into();
                            let error = Frame::new(Reply::Error { seq, message });
                            write_frame(&mut *answers.lock(), &error)
                        }
                        _ => write_frame(&mut to_daemon, &frame),
                    };
                    if sent.is_err() {
                        break;
                    }
                }
                let _ = to_daemon.shutdown(std::net::Shutdown::Both);
            });
            let mut from_daemon = daemon;
            std::thread::spawn(move || {
                while let Ok(Some(frame)) = read_frame::<Reply>(&mut from_daemon) {
                    if write_frame(&mut *to_app.lock(), &frame).is_err() {
                        break;
                    }
                }
            });
        }
    });
}

/// Medição (fatia 5): do `create_shell_session` ao `633;P` do primeiro prompt
/// visto pelo core. Só imprime: o teste afirma que cada entrega
/// aconteceu, não quanto levou.
#[test]
fn a_reserve_reaches_the_prompt_after_the_handoff() {
    run_child("session::warm::tests::child_timing");
}

#[test]
#[ignore = "roda só pelo `run_child`"]
fn child_timing() {
    const ROUNDS: usize = 3;
    std::fs::write(
        PathBuf::from(std::env::var_os("HOME").unwrap()).join(".zshrc"),
        format!("sleep 0.5\n{RC}"),
    )
    .unwrap();
    let w = world();
    let round = |warm: bool| {
        let expected = warm.then(|| w.fill().0);
        let started = Instant::now();
        let (s, _rx) = w.open(&w.home);
        let created = started.elapsed();
        w.prompt(s.id);
        let prompt = started.elapsed();
        assert!(expected.is_none_or(|id| id == s.id));
        w.sessions.dispose(&w.pool, s.id);
        (created, prompt)
    };
    for warm in [false, true] {
        w.sessions.set_warm_shell(&w.pool, warm);
        let (mut created, mut prompt): (Vec<_>, Vec<_>) = (0..ROUNDS).map(|_| round(warm)).unzip();
        for (what, took) in [("create", &mut created), ("create -> 633;P", &mut prompt)] {
            took.sort();
            let ms = |d: Duration| d.as_secs_f64() * 1e3;
            let mid = took[ROUNDS / 2];
            println!(
                "reserva={warm} {what}: mediana {:.1} ms, min {:.1}, max {:.1} ({ROUNDS} rodadas)",
                ms(mid),
                ms(took[0]),
                ms(took[ROUNDS - 1])
            );
        }
    }
}
