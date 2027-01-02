//! O shell reserva (`[experimental] warm_shell`, ou a chave em Configurações →
//! Terminal, que grava no mesmo arquivo; desligado por padrão).
//!
//! Abrir um pane custa o `.zshrc` do dono. Aqui o core mantém UM zsh de login
//! já com o rc lido, parado num FIFO antes do primeiro prompt
//! (`tyba-zsh-warm.sh`), e o entrega quando um pedido casa. O id da sessão
//! nasce com a reserva: `TYBA_PANE`, o token e o PTY já são os dela.
//!
//! **Casar** é comparar o comando que o pedido rodaria com o que a reserva
//! rodou ([`recipe`]): mesmo programa, argumentos e env, fora o que é de cada
//! sessão e a pasta. Preferência trocada, perfil novo ou editor diferente
//! mudam o comando, e a reserva velha é descartada em vez de entregue. O mesmo
//! para os arquivos de partida do dono ([`RcStamp`]).
//!
//! **O que não equivale a um shell novo não vira reserva.** O rc que não chega
//! ao ponto de espera em [`READY_WITHIN`] (pergunta algo, troca de shell com
//! `exec`), que sai antes dele [`MAX_EARLY_EXITS`] vezes seguidas, que não para
//! nele ou que muda de pasta sozinho faz a vaga desistir ([`GaveUp`]): a reserva morre e outra só nasce quando o rc ou o env mudar, ou
//! quando o dono desligar e ligar a chave.
//!
//! **Sem o core, a reserva sai.** Ele segura a única ponta de escrita do FIFO:
//! se morre, o shell parado lê EOF e se mata, sem rodar nada do dono.
//! No daemon, que sobrevive ao app, a reserva não entregue também morre com a
//! última conexão dele, mesmo presa no meio do rc. Descartar é o `kill` do pool
//! (o process group do shell). O job que o rc deixou em segundo plano tem grupo
//! próprio e fica, como ao fechar uma aba.
//!
//! Limites conhecidos: `docs/SECURITY.md`, "Shell reserva".

use std::ffi::CString;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;
use portable_pty::CommandBuilder;
use tauri::{AppHandle, Runtime};

use crate::permissions::{self, Grant};
use crate::pty::{PtyError, PtyPool};
use crate::session::{SessionId, SessionKind};

/// O caminho do FIFO, só para o rc gerado: o `.zshenv` do TYBA o tira do env.
/// É também o que faz o daemon esconder a reserva de quem não é este app.
pub(crate) const FIFO_ENV: &str = tyba_ptyd::protocol::RESERVE_ENV;

/// O env que é de cada sessão e não entra na comparação ([`recipe`]).
const PER_SESSION_ENV: &[&str] = &[
    "TYBA_SESSION_ID",
    "TYBA_SESSION",
    "TYBA_PANE",
    "TYBA_PANE_TOKEN",
];

/// Repor depois de uma abertura sem reserva: o shell que acabou de nascer está
/// lendo o rc, e o da reserva disputaria CPU com ele.
pub(crate) const REFILL_AFTER_COLD: Duration = Duration::from_secs(1);
/// No arranque e ao ligar a flag.
pub(crate) const REFILL_AFTER_BOOT: Duration = Duration::from_secs(3);

/// O rc que não chega ao ponto de espera neste prazo não chega sozinho.
pub(crate) const READY_WITHIN: Duration = Duration::from_secs(15);
/// Quanto a entrega espera o shell ler a pasta. Parado no FIFO, ele a lê em
/// milissegundos.
const TAKEN_WITHIN: Duration = Duration::from_secs(2);
/// A reserva que avisou e largou o FIFO sem entrega: a folga é a da notícia da
/// saída, que chega depois de o processo morrer.
const LEFT_GRACE: Duration = Duration::from_secs(1);
/// A reserva mais velha que isto não é entregue: o que o rc exportou ao subir
/// (token, `SSH_AUTH_SOCK`) pode já não valer. Conferida na entrega, sem timer.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(30 * 60);
/// Quantas reservas seguidas podem sair antes do `ready` até a vaga culpar o rc.
/// Uma só não o acusa: o daemon conta a morte por sinal (`killall zsh`) e a
/// própria queda com o código de um `exit 1`.
const MAX_EARLY_EXITS: u8 = 3;
pub(crate) const SETTLE_POLL: Duration = Duration::from_millis(100);

/// Por que o rc do dono não serve para o shell reserva.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GaveUp {
    /// Não parou no ponto de espera: passou do prazo, saiu antes
    /// [`MAX_EARLY_EXITS`] vezes seguidas ou seguiu sem entrega.
    NeverReady,
    /// Parou, recebeu a pasta e não a leu: ficou no FIFO além do prazo da
    /// entrega, ou o largou sem o recibo.
    DeliveryUnread,
    /// Terminou em outra pasta: num pane comum o `cd` dele venceria a pedida.
    ChangesFolder,
}

/// Por que uma reserva não serve ([`Reserve::failure`]).
enum Failure {
    /// O rc não serve.
    Rc(GaveUp),
    /// Saiu antes do `ready`: o rc a encerrou, ou alguém a matou.
    EarlyExit,
}

/// O comando sem o que é de cada sessão.
pub(crate) fn recipe(cmd: &CommandBuilder) -> CommandBuilder {
    let mut cmd = cmd.clone();
    for name in PER_SESSION_ENV {
        cmd.env_remove(name);
    }
    cmd.env_remove(FIFO_ENV);
    cmd.clear_cwd();
    cmd
}

/// Tamanho e data dos arquivos de partida do dono: quem edita o `.zshrc` e
/// abre uma aba espera o novo. O que eles carregam por `source` não entra.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RcStamp(Vec<Option<(u64, SystemTime)>>);

impl RcStamp {
    pub(crate) fn of(zdotdir: &Path) -> Self {
        Self(
            [".zshenv", ".zprofile", ".zshrc", ".zlogin"]
                .iter()
                .map(|name| {
                    let meta = std::fs::metadata(zdotdir.join(name)).ok()?;
                    Some((meta.len(), meta.modified().ok()?))
                })
                .collect(),
        )
    }
}

/// O `on_exit` do PTY da reserva, que só ganha dono na entrega.
#[derive(Default)]
struct ExitRelay {
    exited: bool,
    run: Option<Box<dyn FnOnce() + Send>>,
}

const FIFO: &str = "fifo";
/// O shell o cria depois de abrir o FIFO para ler (`tyba-zsh-warm.sh`).
const READY: &str = "ready";
/// O shell o cria, e sai, se o rc o deixou em outra pasta.
const MOVED: &str = "moved";
/// O recibo da entrega: o shell o cria depois de ler a pasta, antes de largar
/// o FIFO. Largar o FIFO não prova nada, quem morre também o larga.
const TAKEN: &str = "taken";
/// Travado (`flock`) enquanto o core dono vive: é o que a faxina do boot olha.
const LOCK: &str = "lock";

/// A pasta da reserva (a trava, o FIFO e os avisos do shell) e a ponta de
/// escrita do core. Cai = a pasta some e o shell parado no FIFO lê EOF.
struct Handoff {
    dir: PathBuf,
    writer: File,
    _lock: File,
}

/// A trava exclusiva de `file`, sem esperar.
fn try_lock(file: &File) -> std::io::Result<()> {
    // SAFETY: o fd é de `file`, vivo durante a chamada.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Cria a trava de `dir` já presa: ela só ganha o nome que a faxina procura
/// depois do `flock`, e a faxina de outro TYBA nunca a vê solta.
fn hold_lock(dir: &Path) -> std::io::Result<File> {
    let fresh = dir.join("lock.new");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&fresh)?;
    try_lock(&file)?;
    std::fs::rename(&fresh, dir.join(LOCK))?;
    Ok(file)
}

impl Handoff {
    /// Cria a pasta (0700) de `id` em `root`, a trava e o FIFO (0600) nela, já
    /// com a ponta de escrita aberta: o shell que chega nele espera a mensagem, nunca
    /// o EOF.
    fn create(root: &Path, id: SessionId) -> std::io::Result<Self> {
        let dir = root.join(id.to_string());
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let path = dir.join(FIFO);
        let open = || -> std::io::Result<(File, File)> {
            let lock = hold_lock(&dir)?;
            let raw = CString::new(path.as_os_str().as_bytes())?;
            // SAFETY: `raw` é uma string C válida durante a chamada.
            if unsafe { libc::mkfifo(raw.as_ptr(), 0o600) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Sem leitor o `open` só de escrita falharia (`ENXIO`): uma ponta
            // de leitura existe só enquanto ele acontece.
            let _reader = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)?;
            Ok((Self::open_writer(&path)?, lock))
        };
        match open() {
            Ok((writer, _lock)) => Ok(Self { dir, writer, _lock }),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(e)
            }
        }
    }

    fn fifo(&self) -> PathBuf {
        self.dir.join(FIFO)
    }

    fn open_writer(path: &Path) -> std::io::Result<File> {
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
    }

    /// O shell já leu o rc e está no FIFO? Quem diz é ele, pelo `ready`: um
    /// leitor do outro lado não basta, porque um `fork` simultâneo herda por um
    /// instante a ponta de leitura do [`Self::create`]. E sem leitor (`ENXIO`)
    /// o shell que tinha chegado já morreu.
    fn reached(&self) -> bool {
        self.dir.join(READY).exists() && self.has_reader()
    }

    /// Há leitor no FIFO? Parado nele, o shell é o leitor.
    fn has_reader(&self) -> bool {
        Self::open_writer(&self.fifo()).is_ok()
    }

    /// Manda a pasta e espera o recibo do shell ([`TAKEN`]). O FIFO sem leitor
    /// e sem recibo é o shell que saiu sem ler.
    fn send(&mut self, dir: &Path, within: Duration) -> Result<(), Undelivered> {
        let mut message = dir.as_os_str().as_bytes().to_vec();
        message.push(0);
        self.writer
            .write_all(&message)
            .map_err(|_| Undelivered::Gone)?;
        let taken = self.dir.join(TAKEN);
        let deadline = Instant::now() + within;
        loop {
            // O leitor é visto antes do recibo: o shell grava um e só depois
            // larga o outro.
            let reading = self.has_reader();
            if taken.exists() {
                return Ok(());
            }
            if !reading || Instant::now() >= deadline {
                return Err(Undelivered::Ignored);
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }
}

/// Por que a entrega não aconteceu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Undelivered {
    /// O shell já não estava no FIFO: saiu neste instante.
    Gone,
    /// Recebeu e não leu: segue no FIFO, ou o largou sem o recibo.
    Ignored,
}

impl Drop for Handoff {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Um zsh com o rc lido (ou lendo), vivo no pool sob o id da sessão futura.
pub(crate) struct Reserve {
    pub(crate) id: SessionId,
    /// Quando o processo subiu: é a idade dele para o acesso ao disco
    /// ([`crate::permissions`]), não a da entrega.
    pub(crate) spawned_at: Instant,
    ready_by: Instant,
    /// Desde quando avisou `ready` e não está mais no FIFO.
    left: Option<Instant>,
    recipe: CommandBuilder,
    rc: RcStamp,
    handoff: Handoff,
    exit: Arc<Mutex<ExitRelay>>,
}

impl Reserve {
    /// Sobe a reserva pelo spawn de sempre do pool. `cmd` já vem com o env de
    /// `id`; a pasta é a home, até a entrega.
    pub(crate) fn spawn<R: Runtime>(
        app: AppHandle<R>,
        pool: &PtyPool,
        id: SessionId,
        mut cmd: CommandBuilder,
        zdotdir: &Path,
        fifo_dir: &Path,
        (cols, rows): (u16, u16),
    ) -> Result<Self, PtyError> {
        let handoff =
            Handoff::create(fifo_dir, id).map_err(|e| PtyError::Spawn(format!("fifo: {e}")))?;
        let recipe = recipe(&cmd);
        let rc = RcStamp::of(zdotdir);
        cmd.env(FIFO_ENV, handoff.fifo());
        let exit: Arc<Mutex<ExitRelay>> = Arc::default();
        let relay = Arc::clone(&exit);
        // O daemon não a lista; um de antes do filtro, sim: que diga o que é.
        pool.set_label(id, "shell reserva".into());
        let spawned_at = Instant::now();
        pool.spawn(
            app,
            id,
            cmd,
            None,
            None,
            cols,
            rows,
            &SessionKind::Shell,
            Box::new(move || {
                let run = {
                    let mut relay = relay.lock();
                    relay.exited = true;
                    relay.run.take()
                };
                if let Some(run) = run {
                    run();
                }
            }),
        )?;
        Ok(Self {
            id,
            spawned_at,
            ready_by: spawned_at + READY_WITHIN,
            left: None,
            recipe,
            rc,
            handoff,
            exit,
        })
    }

    /// Já leu o rc e espera a entrega?
    pub(crate) fn reached(&self) -> bool {
        self.handoff.reached()
    }

    /// O shell já criou o aviso `name`?
    fn told(&self, name: &str) -> bool {
        self.handoff.dir.join(name).exists()
    }

    /// Não serve para reserva? `None` também na que ainda está lendo o rc.
    fn failure(&mut self) -> Option<Failure> {
        // Lida antes dos avisos: quem saiu já os deixou.
        let exited = self.exit.lock().exited;
        if self.told(MOVED) {
            return Some(Failure::Rc(GaveUp::ChangesFolder));
        }
        let now = Instant::now();
        let never = if !self.told(READY) {
            if exited {
                return Some(Failure::EarlyExit);
            }
            now >= self.ready_by
        } else if exited || self.handoff.has_reader() {
            self.left = None;
            false
        } else {
            now.duration_since(*self.left.get_or_insert(now)) >= LEFT_GRACE
        };
        never.then_some(Failure::Rc(GaveUp::NeverReady))
    }

    /// Serve a quem pede agora (`now`)? Não a que saiu, a de outro comando ou
    /// rc, a que passou de [`MAX_AGE`], nem a que subiu antes do acesso total ao
    /// disco (`grant`), que não vale para ela.
    fn fits(
        &self,
        recipe: &CommandBuilder,
        rc: &RcStamp,
        now: Instant,
        grant: Option<Grant>,
    ) -> bool {
        !self.exit.lock().exited
            && self.recipe == *recipe
            && self.rc == *rc
            && now.saturating_duration_since(self.spawned_at) <= MAX_AGE
            && permissions::stale_panes(grant, &[(self.id, Some(self.spawned_at))]).is_empty()
    }

    /// Solta o shell na pasta `dir` (absoluta) e confere que ele a leu. Quem
    /// chama já registrou a sessão: o gancho de perfil pergunta por ela no
    /// primeiro `cd`. No erro a reserva volta, para morrer.
    pub(crate) fn release(mut self, dir: &Path) -> Result<Released, (Box<Self>, Undelivered)> {
        match self.handoff.send(dir, TAKEN_WITHIN) {
            Ok(()) => Ok(Released(self.exit)),
            Err(why) => Err((Box::new(self), why)),
        }
    }
}

/// O shell entregue, à espera de quem ouça a saída dele.
pub(crate) struct Released(Arc<Mutex<ExitRelay>>);

impl Released {
    pub(crate) fn on_exit(self, run: impl FnOnce() + Send + 'static) {
        let mut relay = self.0.lock();
        if relay.exited {
            drop(relay);
            run();
        } else {
            relay.run = Some(Box::new(run));
        }
    }
}

#[derive(Default)]
struct Slot {
    reserve: Option<Reserve>,
    /// O id da reserva que está subindo: o PTY dela entra no pool antes de ela
    /// entrar na vaga.
    filling: Option<SessionId>,
    /// O app está fechando: nada mais nasce.
    closed: bool,
    /// O comando e o rc de que a vaga desistiu, e por quê.
    gave_up: Option<(CommandBuilder, RcStamp, GaveUp)>,
    /// Reservas seguidas que saíram antes do `ready`.
    early_exits: u8,
    /// Já há quem acompanhe a vaga ([`WarmShell::watch`]).
    watched: bool,
}

impl Slot {
    /// Tira da vaga a reserva que não serve. Com o porquê, a vaga desistiu do
    /// rc; sem ele, a próxima reposição tenta de novo.
    fn give_up(&mut self) -> Option<(Reserve, Option<GaveUp>)> {
        let reserve = self.reserve.as_mut()?;
        let failure = reserve.failure();
        if reserve.told(READY) {
            self.early_exits = 0;
        }
        let why = match failure? {
            Failure::Rc(why) => Some(why),
            Failure::EarlyExit => {
                self.early_exits += 1;
                (self.early_exits >= MAX_EARLY_EXITS).then_some(GaveUp::NeverReady)
            }
        };
        let reserve = self.reserve.take()?;
        if let Some(why) = why {
            self.note(&reserve, why);
        }
        Some((reserve, why))
    }

    fn note(&mut self, reserve: &Reserve, why: GaveUp) {
        self.early_exits = 0;
        self.gave_up = Some((reserve.recipe.clone(), reserve.rc.clone(), why));
    }
}

/// Em que pé está a reserva da vaga ([`WarmShell::settle`]).
pub(crate) enum Settled {
    /// Ainda lendo o rc, ou acabou de largar o FIFO. Nunca além de
    /// [`READY_WITHIN`] mais [`LEFT_GRACE`] por reserva.
    Waiting,
    /// O rc não serve: quem chama a mata.
    GaveUp(Box<Reserve>, GaveUp),
    /// Saiu antes do `ready`, sem acusar o rc ainda: quem chama a descarta.
    Exited(Box<Reserve>),
    /// Pronta, ou já fora da vaga.
    Done,
}

type Refill = Box<dyn Fn(Duration) + Send + Sync>;

/// A vaga da reserva: uma por vez.
#[derive(Default)]
pub(crate) struct WarmShell {
    enabled: AtomicBool,
    slot: Mutex<Slot>,
    /// O tamanho do último pane aberto: a reserva nasce nele, e o que o rc
    /// imprime já sai na largura provável. `None` antes do primeiro.
    size: Mutex<Option<(u16, u16)>>,
    /// Repõe em segundo plano depois do prazo ([`WarmShell::on_refill`]).
    refill: OnceLock<Refill>,
}

/// O que a vaga respondeu a um pedido.
pub(crate) enum Taken {
    Ready(Reserve),
    /// Não serve mais (outro env, rc editado, shell que saiu, velha demais,
    /// anterior ao acesso total ao disco): quem chama mata.
    Stale(Reserve),
    /// Sem reserva, ou ainda lendo o rc: esta fica na vaga.
    None,
}

impl WarmShell {
    pub(crate) fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub(crate) fn on_refill(&self, refill: impl Fn(Duration) + Send + Sync + 'static) {
        let _ = self.refill.set(Box::new(refill));
    }

    pub(crate) fn request_refill(&self, after: Duration) {
        if let Some(refill) = self.refill.get().filter(|_| self.enabled()) {
            refill(after);
        }
    }

    /// Liga ou desliga. Desligar devolve a reserva, para quem chama matar.
    #[must_use]
    pub(crate) fn set_enabled(&self, on: bool) -> Option<Reserve> {
        // Sob a trava da vaga: um `fill` que termina agora vê o valor novo.
        let mut slot = self.slot.lock();
        self.enabled.store(on, Ordering::SeqCst);
        if on {
            None
        } else {
            // Ligar de novo é pedir outra tentativa.
            slot.gave_up = None;
            slot.early_exits = 0;
            slot.reserve.take()
        }
    }

    /// O app está fechando: a vaga não enche mais.
    #[must_use]
    pub(crate) fn close(&self) -> Option<Reserve> {
        let mut slot = self.slot.lock();
        slot.closed = true;
        slot.reserve.take()
    }

    pub(crate) fn size(&self) -> (u16, u16) {
        self.size.lock().unwrap_or((80, 24))
    }

    pub(crate) fn set_size(&self, size: (u16, u16)) {
        *self.size.lock() = Some(size);
    }

    /// A reserva da vaga, ou a que está subindo para ela.
    pub(crate) fn id(&self) -> Option<SessionId> {
        let slot = self.slot.lock();
        slot.reserve.as_ref().map(|r| r.id).or(slot.filling)
    }

    /// A reserva para quem rodaria `recipe` com o rc `rc`. O pedido que difere
    /// da reserva por escolha dele não chega aqui ([`super::SessionManager`]):
    /// aqui, o que não casa é a reserva que ficou velha.
    pub(crate) fn take(&self, recipe: &CommandBuilder, rc: &RcStamp) -> Taken {
        self.take_at(recipe, rc, Instant::now(), permissions::full_disk_grant())
    }

    /// [`Self::take`] com o relógio e a liberação do disco de quem chama.
    fn take_at(
        &self,
        recipe: &CommandBuilder,
        rc: &RcStamp,
        now: Instant,
        grant: Option<Grant>,
    ) -> Taken {
        let mut slot = self.slot.lock();
        if let Some((reserve, _)) = slot.give_up() {
            return Taken::Stale(reserve);
        }
        match slot.reserve.take() {
            None => Taken::None,
            Some(r) if !r.fits(recipe, rc, now, grant) => Taken::Stale(r),
            Some(r) if !r.reached() => {
                slot.reserve = Some(r);
                Taken::None
            }
            Some(r) => Taken::Ready(r),
        }
    }

    /// `true` a quem passa a acompanhar a vaga com [`Self::settle`] até ela se
    /// resolver; `false` se outra thread já o faz (e seguirá com a reserva que
    /// estiver nela).
    pub(crate) fn watch(&self) -> bool {
        !std::mem::replace(&mut self.slot.lock().watched, true)
    }

    pub(crate) fn settle(&self) -> Settled {
        let mut slot = self.slot.lock();
        let settled = match (slot.give_up(), &slot.reserve) {
            (Some((reserve, Some(why))), _) => Settled::GaveUp(Box::new(reserve), why),
            (Some((reserve, None)), _) => Settled::Exited(Box::new(reserve)),
            (None, Some(r)) if !r.reached() && !r.exit.lock().exited => return Settled::Waiting,
            _ => Settled::Done,
        };
        // Sob a trava: quem encher a vaga depois acha o posto livre.
        slot.watched = false;
        settled
    }

    /// `reserve`, já fora da vaga, não leu a entrega.
    pub(crate) fn note_ignored(&self, reserve: &Reserve) {
        self.slot.lock().note(reserve, GaveUp::DeliveryUnread);
    }

    pub(crate) fn gave_up(&self) -> Option<GaveUp> {
        self.slot.lock().gave_up.as_ref().map(|(_, _, why)| *why)
    }

    /// A vaga já desistiu deste comando com este rc? Outro a faz tentar de novo.
    pub(crate) fn gave_up_on(&self, recipe: &CommandBuilder, rc: &RcStamp) -> bool {
        let mut slot = self.slot.lock();
        let same = slot
            .gave_up
            .as_ref()
            .is_some_and(|(r, stamp, _)| r == recipe && stamp == rc);
        if !same {
            slot.gave_up = None;
        }
        same
    }

    /// Enche a vaga com `spawn`, que recebe o id da reserva, se ela está
    /// ligada, vazia e ninguém a enche.
    /// Devolve a reserva que perdeu a vaga no meio (flag desligada, app
    /// fechando), para quem chama matar.
    #[must_use]
    pub(crate) fn fill(&self, spawn: impl FnOnce(SessionId) -> Option<Reserve>) -> Option<Reserve> {
        let id = SessionId::new_v4();
        {
            let mut slot = self.slot.lock();
            if !self.enabled() || slot.closed || slot.filling.is_some() || slot.reserve.is_some() {
                return None;
            }
            slot.filling = Some(id);
        }
        let fresh = spawn(id);
        let mut slot = self.slot.lock();
        slot.filling = None;
        if !self.enabled() || slot.closed {
            return fresh;
        }
        slot.reserve = fresh;
        None
    }
}

fn fifo_root() -> Option<PathBuf> {
    Some(crate::lsp::resolve_data_dir()?.join("warm"))
}

/// No boot: apaga o que um TYBA que caiu deixou na pasta das reservas.
pub(crate) fn sweep_leftovers() {
    if let Some(root) = fifo_root().filter(|root| super::verify_private_dir(root).is_ok()) {
        sweep_leftovers_in(&root);
    }
}

fn sweep_leftovers_in(root: &Path) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let is_ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| SessionId::parse_str(name).is_ok());
        // `file_type` não segue symlink.
        if is_ours && entry.file_type().is_ok_and(|t| t.is_dir()) && abandoned(&entry.path()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// O core dono morreu? A trava dele se solta com o processo. Pasta ainda sem
/// trava pode ser de um TYBA que acabou de a criar: fica.
fn abandoned(dir: &Path) -> bool {
    std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join(LOCK))
        .is_ok_and(|lock| try_lock(&lock).is_ok())
}

/// A pasta privada (0700) das reservas, nos dados do TYBA — nunca no temporário
/// compartilhado.
pub(crate) fn fifo_dir() -> std::io::Result<PathBuf> {
    let dir =
        fifo_root().ok_or_else(|| std::io::Error::other("sem pasta de dados do TYBA (HOME)"))?;
    if let Some(data) = dir.parent() {
        std::fs::create_dir_all(data)?;
    }
    super::create_private_dir(&dir)?;
    super::verify_private_dir(&dir)?;
    Ok(dir)
}

#[cfg(test)]
#[path = "warm_tests.rs"]
pub(crate) mod tests;
