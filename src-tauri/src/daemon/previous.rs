//! Daemons de outra versão (D6). O app de uma versão não usa o daemon de
//! outra: cada versão do protocolo e cada build têm o próprio socket e a
//! própria trava (`daemon-v{N}-b{build}.sock`; de #489 até o D7 (c),
//! `daemon-v{N}.sock`; antes do D6, todas em `daemon.sock`), e por isso o
//! app atualizado sobe o daemon dele mesmo com o antigo vivo. As sessões que
//! seguem no antigo continuam do dono: o app novo as mostra como "rodando
//! numa versão anterior" e as encerra quando ele pede.
//!
//! Para isso fala com o daemon antigo NA VERSÃO DELE, e só o mínimo: `hello`,
//! `list` e `kill`. Esses pedidos e as respostas deles (`hello_ok`, `ptys`,
//! `ok`, `error`) não mudam de forma incompatível entre versões — campo novo
//! só com padrão (regra em [`super::protocol`]). Um daemon antigo nunca
//! recebe um pedido que não entende, e mata cada PTY com a varredura que
//! anotou quando ele nasceu.

use std::io::BufReader;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use uuid::Uuid;

use super::protocol::{read_frame, write_frame, Frame, PtyInfo, Reply, Request, PROTOCOL_VERSION};
use super::BUILD_ID;

/// Onde todo daemon servia antes do endereço por versão (v1 a v6).
pub(crate) const LEGACY_SOCKET: &str = "daemon.sock";
/// A versão mais provável em [`LEGACY_SOCKET`]: a última que servia lá. Se
/// for outra, o daemon diz qual na recusa do `hello`.
const LAST_LEGACY_VERSION: u32 = 6;
/// A primeira versão que diz se um app está ligado ao PTY (`attached`). Antes
/// dela, "ligado" é "não sei" — nunca "livre".
const ATTACHED_SINCE: u32 = 6;
/// Teto de cada passo com um daemon de outra versão, do `connect` à
/// resposta: travado (ou com a fila de `accept` cheia), ele não segura o boot.
const TIMEOUT: Duration = Duration::from_secs(2);

/// Um daemon de outra versão e o que fazer com as sessões dele.
#[derive(Debug, Clone)]
pub struct Previous {
    socket: PathBuf,
    version: u32,
    /// As entradas que o dono pode encerrar: as vivas e as que já saíram.
    ids: Vec<Uuid>,
    /// Destas, as que seguem rodando: o que o dono vê.
    pub alive: Vec<Uuid>,
    /// Vivas que não são deste app oferecer nem dar por mortas: ligadas a
    /// outra instância, de um daemon de versão MAIS NOVA, ou de daemon sem
    /// `attached` com outra instância do TYBA rodando ("não sei").
    pub held: Vec<Uuid>,
}

/// O nome do socket do build `build` na versão `v` do protocolo (D7 (c)).
/// O build é a hora da compilação ([`BUILD_ID`]), em hexa de largura fixa.
pub(crate) fn socket_name(v: u32, build: u64) -> String {
    format!("daemon-v{v}-b{build:016x}.sock")
}

/// O nome de #489 até o D7 (c), sem o build: o daemon desse nome conta como
/// o build 0, anterior a qualquer outro da mesma versão.
pub(crate) fn unbuilt_socket_name(v: u32) -> String {
    format!("daemon-v{v}.sock")
}

/// Versão e build de um nome de socket de daemon; só o nome canônico vale
/// (`parse` aceita "+6" e "06").
fn parse_socket_name(name: &str) -> Option<(u32, u64)> {
    let rest = name.strip_prefix("daemon-v")?.strip_suffix(".sock")?;
    let (v, build) = match rest.split_once("-b") {
        Some((v, build)) => (v.parse().ok()?, u64::from_str_radix(build, 16).ok()?),
        None => (rest.parse().ok()?, 0),
    };
    let canonical = if rest.contains("-b") {
        socket_name(v, build)
    } else {
        unbuilt_socket_name(v)
    };
    (name == canonical).then_some((v, build))
}

/// Os sockets de outros daemons ao lado de `current`: o [`LEGACY_SOCKET`]
/// (versão a descobrir) e os de outra versão ou de outro build — os mais
/// novos também, para as sessões deles não serem dadas por mortas
/// ([`classify`]). Cada um com a versão (`None`: a descobrir) e o build.
/// Pasta que não é privada nem é lida.
fn candidates(current: &Path) -> Vec<(PathBuf, Option<u32>, u64)> {
    let Some(dir) = current.parent() else {
        return Vec::new();
    };
    if crate::session::verify_private_dir(dir).is_err() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(PathBuf, Option<u32>, u64)> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_socket()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if name == LEGACY_SOCKET {
                return Some((e.path(), None, 0));
            }
            let (v, build) = parse_socket_name(&name)?;
            if (v, build) == (PROTOCOL_VERSION, BUILD_ID) {
                return None;
            }
            Some((e.path(), Some(v), build))
        })
        .filter(|(path, _, _)| path != current)
        .collect();
    found.sort();
    found
}

/// O que este app pode oferecer de um daemon da versão `version` e do build
/// `build`: as entradas que o dono pode encerrar e as vivas que ficam de
/// fora (`held`).
/// - Mais novo (versão mais nova, ou a mesma com build mais novo): não é
///   "anterior" — nada a oferecer, e todas as vivas ficam de fora. Builds
///   Dev de branches diferentes não têm ordem de verdade: a hora do build é
///   a aproximação, e o mais novo segue de fora como no gate do #489.
/// - Com `attached` (v6+): a ligada a um app é de outra instância.
/// - Sem `attached` (v1–v5): com outra instância do TYBA rodando, "ligada"
///   é "não sei", e nada é oferecido; sem outra, todas.
fn classify(
    version: u32,
    build: u64,
    ptys: Vec<PtyInfo>,
    another_instance: &dyn Fn() -> bool,
) -> (Vec<PtyInfo>, Vec<Uuid>) {
    let held = |ptys: &[PtyInfo]| -> Vec<Uuid> {
        ptys.iter()
            .filter(|p| p.exited.is_none())
            .map(|p| p.id)
            .collect()
    };
    if (version, build) > (PROTOCOL_VERSION, BUILD_ID) {
        return (Vec::new(), held(&ptys));
    }
    if version >= ATTACHED_SINCE {
        let (attached, free): (Vec<_>, Vec<_>) = ptys.into_iter().partition(|p| p.attached);
        return (free, held(&attached));
    }
    if ptys.is_empty() || !another_instance() {
        return (ptys, Vec::new());
    }
    (Vec::new(), held(&ptys))
}

/// As sessões de daemons de outras versões, para o dono ver e encerrar.
/// Daemon que não responde (ou não é do usuário) fica de fora. O daemon de
/// antes do D6 (que não sai sozinho) sem nada vivo nem ligado é encerrado
/// aqui mesmo: as entradas que já saíram saem da tabela e ele recebe SIGTERM.
pub fn find(current: &Path) -> Vec<Previous> {
    let another = std::cell::OnceCell::new();
    find_with(
        current,
        &|| *another.get_or_init(another_instance),
        &signal_term,
        std::process::id(),
    )
}

pub(super) fn find_with(
    current: &Path,
    another_instance: &dyn Fn() -> bool,
    signal: &dyn Fn(u32),
    own: u32,
) -> Vec<Previous> {
    candidates(current)
        .into_iter()
        .filter_map(|(socket, hint, build)| {
            let mut conn = Conn::open(&socket, hint).ok()?;
            let ptys = conn.list().ok()?;
            let (offer, held) = classify(conn.version, build, ptys, another_instance);
            let alive: Vec<Uuid> = offer
                .iter()
                .filter(|p| p.exited.is_none())
                .map(|p| p.id)
                .collect();
            if is_legacy(&socket) && alive.is_empty() && held.is_empty() {
                // Nada a mostrar: tira o que saiu e encerra o daemon vazio.
                for info in &offer {
                    let _ = conn.kill(info.id);
                }
                if conn.list().is_ok_and(|left| left.is_empty()) {
                    conn.terminate_with(own, signal);
                }
                return None;
            }
            if offer.is_empty() && held.is_empty() {
                return None;
            }
            Some(Previous {
                ids: offer.iter().map(|p| p.id).collect(),
                alive,
                held,
                version: conn.version,
                socket,
            })
        })
        .collect()
}

fn is_legacy(socket: &Path) -> bool {
    socket.file_name().is_some_and(|n| n == LEGACY_SOCKET)
}

/// As sessões vivas que o dono pode encerrar: o boot do Orbit não dá por
/// morto (nem manda ao "Retomar") o agente que segue num daemon antigo.
pub fn alive_ids(found: &[Previous]) -> std::collections::HashSet<String> {
    found
        .iter()
        .flat_map(|p| p.alive.iter().map(Uuid::to_string))
        .collect()
}

/// As vivas que ficam de fora ([`Previous::held`]): para o boot, são como
/// as ligadas a outra instância — nada religa, fecha nem vai ao "Retomar".
pub fn held_ids(found: &[Previous]) -> std::collections::HashSet<String> {
    found
        .iter()
        .flat_map(|p| p.held.iter().map(Uuid::to_string))
        .collect()
}

/// Encerra o que [`find`] achou que o dono pode encerrar — só o que segue
/// sem app ligado — pelo próprio daemon de cada um (`killpg`/varredura de
/// lá). O daemon de antes do D6 não sai sozinho: vazio, ele recebe um
/// SIGTERM. Devolve as sessões vivas que morreram.
pub fn kill(found: &[Previous]) -> Vec<Uuid> {
    kill_only(found, None)
}

/// [`kill`] só da sessão `id` (a aba que o dono encerrou). `Ok`: ela morreu
/// agora ou já tinha saído. `Err`: não deu para matar — o daemon não
/// respondeu, um app daquela versão está ligado a ela, ou o kill foi
/// recusado —, e ela pode seguir viva: quem chamou não dá a aba por morta.
pub fn kill_one(found: &[Previous], id: Uuid) -> Result<(), String> {
    let previous = found
        .iter()
        .find(|p| p.ids.contains(&id))
        .ok_or("a sessão não está num daemon de versão anterior")?;
    let mut conn = Conn::open(&previous.socket, Some(previous.version))?;
    match conn.list()?.into_iter().find(|p| p.id == id) {
        // Já saiu da tabela: morreu antes.
        None => {}
        Some(info) if info.attached => {
            return Err("um app daquela versão está ligado a ela".into());
        }
        Some(_) => conn.kill(id)?,
    }
    if is_legacy(&previous.socket) && conn.list().is_ok_and(|left| left.is_empty()) {
        conn.terminate_with(std::process::id(), &signal_term);
    }
    Ok(())
}

fn kill_only(found: &[Previous], only: Option<Uuid>) -> Vec<Uuid> {
    let mut killed = Vec::new();
    for previous in found {
        let Ok(mut conn) = Conn::open(&previous.socket, Some(previous.version)) else {
            continue;
        };
        let Ok(now) = conn.list() else {
            continue;
        };
        for info in now.iter().filter(|p| {
            !p.attached && previous.ids.contains(&p.id) && only.is_none_or(|o| o == p.id)
        }) {
            match conn.kill(info.id) {
                Ok(()) if info.exited.is_none() => killed.push(info.id),
                Ok(()) => {}
                Err(e) => eprintln!(
                    "tyba: sessão {} da versão anterior não morreu: {e}",
                    info.id
                ),
            }
        }
        if is_legacy(&previous.socket) && conn.list().is_ok_and(|left| left.is_empty()) {
            conn.terminate_with(std::process::id(), &signal_term);
        }
    }
    killed
}

fn signal_term(pid: u32) {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    // SAFETY: `kill` só manda o sinal; quem chama conferiu o pid.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
}

/// Outro app TYBA rodando além deste: processo do mesmo usuário cujo
/// executável tem o nosso nome e cujo primeiro argumento não é um modo
/// (`_daemon`, `_hook`, `_cli`…). Pelo nome e não pelo caminho (D6): a
/// mesma pasta de sockets serve o `.app` de um worktree, a AppImage montada
/// em outro lugar, o build de teste — todos do mesmo perfil. Na dúvida é
/// "há outro" (nada é oferecido nem morre). Processo que não dá para ler
/// (de outro usuário) não fala com o nosso daemon.
pub(crate) fn another_instance() -> bool {
    let Some(me) = std::env::current_exe().ok() else {
        // Sem saber quem somos, não dá para dizer que não há outro.
        return true;
    };
    let own = std::process::id();
    crate::agent::process_probe::snapshot()
        .into_iter()
        .filter(|row| row.pid != own)
        .filter_map(|row| crate::agent::process_probe::exe_and_first_arg(row.pid))
        .any(|(exe, first)| same_app(&me, &exe, first.as_deref()))
}

/// `exe` rodando com `first` é um app como o `me` (ver [`another_instance`]).
fn same_app(me: &Path, exe: &Path, first: Option<&str>) -> bool {
    me.file_name().is_some()
        && exe.file_name() == me.file_name()
        && !first.is_some_and(|a| a.starts_with('_'))
}

/// O que o boot achou nos daemons de versão anterior (D6): o aviso da volta,
/// a aba marcada "rodando numa versão anterior" e o menu leem daqui.
#[derive(Default)]
pub struct Left {
    found: parking_lot::Mutex<Vec<Previous>>,
    /// Abas da grade (sessões do banco) cuja sessão segue lá.
    tabs: parking_lot::Mutex<std::collections::HashSet<Uuid>>,
}

impl Left {
    pub fn set(&self, found: Vec<Previous>, tabs: std::collections::HashSet<Uuid>) {
        *self.found.lock() = found;
        *self.tabs.lock() = tabs;
    }

    pub fn tabs(&self) -> Vec<Uuid> {
        let mut tabs: Vec<Uuid> = self.tabs.lock().iter().copied().collect();
        tabs.sort();
        tabs
    }

    /// O que o boot achou, para encerrar a sessão da aba `id`. A marca fica:
    /// só sai com [`Left::ended`], depois que a sessão morreu de fato.
    /// `None`: a aba não está marcada.
    pub fn found_for(&self, id: Uuid) -> Option<Vec<Previous>> {
        self.tabs
            .lock()
            .contains(&id)
            .then(|| self.found.lock().clone())
    }

    /// Sessões que morreram lá: as abas delas deixam de estar marcadas.
    /// Devolve essas abas.
    pub fn ended(&self, killed: &[Uuid]) -> Vec<Uuid> {
        let mut tabs = self.tabs.lock();
        killed
            .iter()
            .copied()
            .filter(|id| tabs.remove(id))
            .collect()
    }
}

/// O botão que encerra no aviso da volta. O padrão (Return) é o outro,
/// [`KEEP_LABEL`]: na dúvida, nada morre.
pub const END_LABEL: &str = "Encerrar";
pub const KEEP_LABEL: &str = "Deixar rodando";

/// O dono escolheu encerrar? Só o clique em [`END_LABEL`] encerra: Return,
/// Esc ou fechar o diálogo deixam rodando.
pub fn ends(clicked: Option<&str>) -> bool {
    clicked == Some(END_LABEL)
}

/// Título do aviso da volta (D6).
pub const PROMPT_TITLE: &str = "Sessões numa versão anterior";

/// O aviso da volta: `alive` sessões seguem vivas em daemons de outra
/// versão. Nenhuma: sem aviso.
pub fn prompt(alive: usize) -> Option<String> {
    match alive {
        0 => None,
        1 => Some(
            "1 sessão (terminal ou agente) segue rodando numa versão anterior do TYBA e não \
             volta nesta. Encerrar agora?"
                .into(),
        ),
        n => Some(format!(
            "{n} sessões (terminais ou agentes) seguem rodando numa versão anterior do TYBA \
             e não voltam nesta. Encerrar agora?"
        )),
    }
}

#[cfg(test)]
mod instance_tests {
    use super::same_app;
    use std::path::Path;

    /// D6 fatia 2: outra instância em outro caminho (o `.app` de um worktree,
    /// uma AppImage) também conta; os modos do mesmo binário, não.
    #[test]
    fn another_instance_is_told_by_name_not_by_path() {
        let me = Path::new("/Applications/Tyba.app/Contents/MacOS/tyba");
        let elsewhere = Path::new("/tmp/wt/target/release/bundle/Tyba.app/Contents/MacOS/tyba");
        assert!(same_app(me, elsewhere, None));
        assert!(same_app(me, elsewhere, Some("--flag")));
        assert!(!same_app(me, elsewhere, Some("_daemon")));
        assert!(!same_app(me, Path::new("/usr/bin/zsh"), None));
    }
}

/// Uma conexão com um daemon, na versão dele.
struct Conn {
    out: UnixStream,
    input: BufReader<UnixStream>,
    version: u32,
    /// O pid que o daemon disse no `hello`.
    pid: u32,
    /// O pid do outro lado, pelo kernel.
    peer: u32,
    seq: u64,
}

enum Hello {
    Ok(Conn),
    /// Recusou: fala outra versão (a que ele disse, quando disse).
    Other(Option<u32>),
}

/// "protocolo do daemon é a versão N": a recusa do `hello` desde o D1.
fn version_in(message: &str) -> Option<u32> {
    message.rsplit(' ').next()?.parse().ok()
}

impl Conn {
    /// Na versão `hint`; sem ela (o socket de antes do D6), tenta a última
    /// que servia lá e, recusado, a que o daemon disser.
    fn open(socket: &Path, hint: Option<u32>) -> Result<Conn, String> {
        let asked = hint.unwrap_or(LAST_LEGACY_VERSION);
        match Conn::hello(socket, asked)? {
            Hello::Ok(conn) => Ok(conn),
            Hello::Other(Some(v)) if hint.is_none() && v != asked => {
                match Conn::hello(socket, v)? {
                    Hello::Ok(conn) => Ok(conn),
                    Hello::Other(_) => Err(format!("o daemon recusou a versão {v}")),
                }
            }
            Hello::Other(_) => Err(format!("o daemon recusou a versão {asked}")),
        }
    }

    fn hello(socket: &Path, v: u32) -> Result<Hello, String> {
        let stream = connect_within(socket, TIMEOUT)?;
        let own_uid = unsafe { libc::getuid() };
        let peer = crate::hook_ipc::peercred::peer_cred(&stream)
            .filter(|cred| crate::hook_ipc::peercred::is_trusted_peer(cred, own_uid))
            .ok_or("o socket do daemon não é deste usuário")?;
        stream
            .set_read_timeout(Some(TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(TIMEOUT)))
            .map_err(|e| e.to_string())?;
        let input = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        let mut conn = Conn {
            out: stream,
            input,
            version: v,
            pid: 0,
            peer: peer.pid,
            seq: 0,
        };
        conn.send(Request::Hello { v })?;
        match conn.next()? {
            Reply::HelloOk { v: got, pid } if got == v => {
                conn.pid = pid;
                Ok(Hello::Ok(conn))
            }
            Reply::Error { message, .. } => Ok(Hello::Other(version_in(&message))),
            other => Err(format!("hello sem resposta válida: {other:?}")),
        }
    }

    fn send(&mut self, request: Request) -> Result<(), String> {
        write_frame(&mut self.out, &Frame::new(request)).map_err(|e| e.to_string())
    }

    fn next(&mut self) -> Result<Reply, String> {
        match read_frame::<Reply>(&mut self.input) {
            Ok(Some(frame)) => Ok(frame.header),
            Ok(None) => Err("o daemon fechou a conexão".into()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn list(&mut self) -> Result<Vec<PtyInfo>, String> {
        self.seq += 1;
        self.send(Request::List { seq: self.seq })?;
        match self.next()? {
            Reply::Ptys { ptys, .. } => Ok(ptys),
            other => Err(format!("list: resposta inesperada {other:?}")),
        }
    }

    fn kill(&mut self, id: Uuid) -> Result<(), String> {
        self.seq += 1;
        self.send(Request::Kill { seq: self.seq, id })?;
        match self.next()? {
            Reply::Ok { .. } => Ok(()),
            Reply::Error { message, .. } => Err(message),
            other => Err(format!("kill: resposta inesperada {other:?}")),
        }
    }

    /// SIGTERM ao daemon, só se o pid que ele disse é o do outro lado desta
    /// conexão (aberta: o processo não foi colhido, o pid não foi reusado) e
    /// não é este processo (`own`).
    fn terminate_with(&self, own: u32, signal: &dyn Fn(u32)) {
        if may_terminate(self.pid, self.peer, own) {
            signal(self.pid);
        }
    }
}

fn may_terminate(said: u32, peer: u32, own: u32) -> bool {
    said != 0 && said == peer && said != own
}

/// `connect` com teto: no Linux, socket com a fila de `accept` cheia
/// bloqueia o `connect`. A thread fica para trás se ele não voltar.
pub(super) fn connect_within(socket: &Path, limit: Duration) -> Result<UnixStream, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let target = socket.to_path_buf();
    std::thread::Builder::new()
        .name("tyba-previous-connect".into())
        .spawn(move || {
            let _ = tx.send(UnixStream::connect(&target));
        })
        .map_err(|e| e.to_string())?;
    match rx.recv_timeout(limit) {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(_) => Err("o daemon não aceitou a conexão a tempo".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_counts_the_sessions_and_is_silent_without_them() {
        assert_eq!(prompt(0), None);
        assert_eq!(
            prompt(1).unwrap(),
            "1 sessão (terminal ou agente) segue rodando numa versão anterior do TYBA e não \
             volta nesta. Encerrar agora?"
        );
        assert!(prompt(3)
            .unwrap()
            .starts_with("3 sessões (terminais ou agentes) seguem"));
    }

    #[test]
    fn only_the_end_button_ends() {
        assert!(ends(Some(END_LABEL)));
        assert!(!ends(Some(KEEP_LABEL)));
        assert!(!ends(None), "Esc ou fechar o diálogo não encerra");
    }

    #[test]
    fn the_sigterm_needs_the_daemon_to_be_the_peer_and_not_us() {
        assert!(may_terminate(40, 40, 7));
        assert!(!may_terminate(40, 41, 7), "o pid dito não é o do peer");
        assert!(!may_terminate(7, 7, 7), "nunca o próprio app");
        assert!(!may_terminate(0, 0, 7));
    }

    fn pty(attached: bool, exited: Option<Option<i32>>) -> PtyInfo {
        PtyInfo {
            id: Uuid::new_v4(),
            pid: None,
            cols: 80,
            rows: 24,
            exited,
            meta: None,
            sweep: super::super::protocol::Sweep::Never,
            attached,
        }
    }

    /// Gate do #489: "ligado" sem o campo é "não sei"; versão mais nova não
    /// é anterior; a ligada a outro app é de outra instância.
    #[test]
    fn what_can_be_offered_depends_on_the_version_and_the_other_instances() {
        let (free, busy, gone) = (pty(false, None), pty(true, None), pty(false, Some(Some(0))));
        let all = vec![free.clone(), busy.clone(), gone.clone()];
        let ids = |v: &[PtyInfo]| v.iter().map(|p| p.id).collect::<Vec<_>>();

        let (offer, held) = classify(6, 0, all.clone(), &|| panic!("v6 diz quem está ligado"));
        assert_eq!(ids(&offer), vec![free.id, gone.id]);
        assert_eq!(held, vec![busy.id]);

        let v5 = vec![free.clone(), gone.clone()];
        let (offer, held) = classify(5, 0, v5.clone(), &|| false);
        assert_eq!(ids(&offer), vec![free.id, gone.id], "sem outra instância");
        assert!(held.is_empty());
        let (offer, held) = classify(5, 0, v5, &|| true);
        assert!(
            offer.is_empty(),
            "com outra instância, não sei: nada a oferecer"
        );
        assert_eq!(held, vec![free.id]);

        let (offer, held) = classify(PROTOCOL_VERSION + 1, 0, all.clone(), &|| false);
        assert!(offer.is_empty(), "versão mais nova não é anterior");
        assert_eq!(held, vec![free.id, busy.id]);

        // D7 (c): na mesma versão, o build decide.
        let (offer, held) = classify(PROTOCOL_VERSION, BUILD_ID + 1, all.clone(), &|| false);
        assert!(offer.is_empty(), "build mais novo não é anterior");
        assert_eq!(held, vec![free.id, busy.id]);
        let (offer, held) = classify(PROTOCOL_VERSION, BUILD_ID - 1, all, &|| false);
        assert_eq!(ids(&offer), vec![free.id, gone.id], "build mais velho é");
        assert_eq!(held, vec![busy.id], "menos a ligada a outro app");
    }

    #[test]
    fn a_tab_stays_marked_until_its_session_ends() {
        let left = Left::default();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        left.set(Vec::new(), [a, b].into());
        assert!(left.found_for(a).is_some());
        assert!(left.found_for(a).is_some(), "procurar não tira a marca");
        assert_eq!(left.ended(&[a]), vec![a]);
        assert!(left.found_for(a).is_none());
        assert_eq!(left.ended(&[a, b]), vec![b]);
        assert!(left.tabs().is_empty());
    }

    #[test]
    fn the_refusal_says_which_version_the_daemon_speaks() {
        assert_eq!(version_in("protocolo do daemon é a versão 3"), Some(3));
        assert_eq!(version_in("hello repetido"), None);
    }

    #[test]
    /// Só nomes canônicos de outra versão ou de outro build. Os mais novos
    /// entram aqui só para as sessões deles ficarem de fora ([`classify`]):
    /// nunca são oferecidos.
    fn only_other_versions_and_builds_are_candidates() {
        let dir =
            std::env::temp_dir().join(format!("tdp-{}", &Uuid::new_v4().simple().to_string()[..8]));
        crate::session::create_private_dir(&dir).unwrap();
        let v = PROTOCOL_VERSION;
        let current = dir.join(socket_name(v, BUILD_ID));
        let bind = |name: &str| std::os::unix::net::UnixListener::bind(dir.join(name)).unwrap();
        let _a = bind(&socket_name(v, BUILD_ID));
        let _b = bind(LEGACY_SOCKET);
        let _c = bind(&socket_name(v + 1, 7));
        let _d = bind("daemon-v07.sock");
        let _e = bind("outro.sock");
        let _f = bind(&unbuilt_socket_name(v - 1));
        let _g = bind(&unbuilt_socket_name(v));
        let _h = bind(&socket_name(v, BUILD_ID - 1));
        let _i = bind(&socket_name(v, BUILD_ID + 1));
        let _j = bind(&format!("daemon-v{v}-b{:x}.sock", 255));
        std::fs::write(dir.join(unbuilt_socket_name(2)), b"arquivo, nao socket").unwrap();

        let mut found = candidates(&current);
        found.sort();
        let mut want = vec![
            (dir.join(LEGACY_SOCKET), None, 0),
            (dir.join(unbuilt_socket_name(v - 1)), Some(v - 1), 0),
            (dir.join(unbuilt_socket_name(v)), Some(v), 0),
            (dir.join(socket_name(v + 1, 7)), Some(v + 1), 7),
            (
                dir.join(socket_name(v, BUILD_ID - 1)),
                Some(v),
                BUILD_ID - 1,
            ),
            (
                dir.join(socket_name(v, BUILD_ID + 1)),
                Some(v),
                BUILD_ID + 1,
            ),
        ];
        want.sort();
        assert_eq!(found, want);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
