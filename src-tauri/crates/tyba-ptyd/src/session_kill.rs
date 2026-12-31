//! Derrubar a sessão POSIX inteira de um PTY, não só o grupo do líder.
//!
//! Com controle de job ligado (`set -m`, todo shell interativo), cada job ganha
//! o próprio process group: `python -m http.server 8000 &` sobrevive ao
//! `killpg` do grupo do shell. Todos continuam na sessão (SID) que o
//! portable-pty abriu com `setsid` no spawn — é por ela que se acha cada grupo.
//!
//! Só para sessão efêmera (nó do Orbit, ver `PtyPool::set_ephemeral` no app),
//! no kill (Fechar, apagar, ■, ⌘Q) de todo nó. No `exit` do próprio shell só
//! o nó Terminal varre (`PtyPool::set_sweep_on_exit`): pelo EOF do
//! PTY (`sweep_after_exit`, macOS) e por um vigia da saída do líder
//! (`watch_leader_exit`, que é o que funciona no Linux).
//! Com o daemon, a sessão do Orbit mora nele e a varredura é a do
//! `host`: `kill_tree` no kill, `reap` e o vigia `watch_leader_exit`
//! de lá no `exit`. No ⌘Q ela desliga como a grade e o boot a religa ao nó
//! (D5); sem o daemon, o ⌘Q a mata com varredura.
//! A aba da grade segue com o `killpg` do líder: job com `nohup` sobreviver a
//! uma aba fechada é decisão de produto à parte.
//!
//! Escapa da varredura: processo que sai da sessão (`setsid`, daemon que faz
//! double-fork + `setsid`). Ele não carrega mais o SID e não há como achá-lo
//! por ele — é a mesma fronteira de qualquer terminal.
//!
//! Windows: sem SID nem process group. O spawn do ConPTY (`conpty_jailed`)
//! põe o líder num Job Object `KILL_ON_JOB_CLOSE`, e o kill faz
//! `TerminateJobObject`: a árvore inteira cai no kill e quando o handle é
//! solto. No `exit` do shell o Job segue aberto (o handle fica no mapa até o
//! nó fechar), então os filhos vivem até lá.

/// O SID a varrer no kill: o próprio pid do líder, só se ele É líder de
/// sessão. Um líder que não abriu sessão própria está na sessão de outro — a
/// do app, num caso torto — e varrer essa seria matar o terminal do dono.
///
/// Líder saindo ou já zumbi: no macOS ele não responde mais ao `getsid`
/// (ESRCH), e um shell rápido sai antes desta leitura. Ainda filho nosso, não
/// colhido, e nascido pelo `portable-pty`, que só sobe depois do `setsid`,
/// ele foi líder da própria sessão: o SID é o pid dele. Se não tivesse sido,
/// o número segue preso nele e nenhum processo carrega esse SID: varrer não
/// acha nada.
#[cfg(unix)]
pub fn session_of_leader(leader_pid: u32) -> Option<u32> {
    let pid = libc::pid_t::try_from(leader_pid).ok()?;
    let sid = match unsafe { libc::getsid(pid) } {
        -1 if leader_state(leader_pid) != Leader::Gone => pid,
        sid => sid,
    };
    let own = unsafe { libc::getsid(0) };
    (sid == pid && sid > 1 && sid != own).then_some(leader_pid)
}

#[cfg(not(unix))]
pub fn session_of_leader(_leader_pid: u32) -> Option<u32> {
    None
}

/// Onde está o líder (filho direto de quem o abriu: o app, ou o daemon) do
/// ponto de vista do `wait`.
#[derive(Debug, PartialEq, Eq)]
pub enum Leader {
    Running,
    /// Saiu e segue zumbi, sem `wait`: enquanto não é colhido, o número dele
    /// — que é o SID — não volta para processo nenhum, então quem ainda
    /// carrega aquele SID é da sessão que abrimos.
    #[cfg_attr(not(unix), allow(dead_code))]
    ExitedUnreaped,
    /// Já colhido (ECHILD) ou não é filho nosso: o número pode ter voltado.
    Gone,
}

/// Pergunta sem colher (`WNOWAIT`): quem colhe continua sendo o `child.kill`
/// no app, e o `kill_tree`/`reap` do `host` no daemon.
#[cfg(unix)]
pub fn leader_state(leader_pid: u32) -> Leader {
    let Ok(pid) = libc::pid_t::try_from(leader_pid) else {
        return Leader::Gone;
    };
    if pid <= 1 {
        return Leader::Gone;
    }
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    match (rc, unsafe { info.si_pid() }) {
        (0, p) if p == pid => Leader::ExitedUnreaped,
        (0, _) => Leader::Running,
        _ => Leader::Gone,
    }
}

#[cfg(not(unix))]
pub fn leader_state(_leader_pid: u32) -> Leader {
    Leader::Gone
}

/// O código de saída do líder que saiu e segue zumbi, lido sem colher
/// (`WNOWAIT`). Morto por sinal vale 1, como no `ExitStatus` do portable-pty.
/// `None` enquanto ele vive, ou se já não é filho nosso.
#[cfg(unix)]
pub fn unreaped_exit_code(leader_pid: u32) -> Option<i32> {
    let pid = libc::pid_t::try_from(leader_pid).ok().filter(|p| *p > 1)?;
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if rc != 0 || unsafe { info.si_pid() } != pid {
        return None;
    }
    Some(if info.si_code == libc::CLD_EXITED {
        unsafe { info.si_status() }
    } else {
        1
    })
}

/// Bloqueia até o líder sair, sem colher (`WNOWAIT`). `true` quando saiu;
/// `false` se ele não é (mais) filho nosso.
#[cfg(unix)]
pub fn wait_leader_exit(leader_pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(leader_pid) else {
        return false;
    };
    if pid <= 1 {
        return false;
    }
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            return unsafe { info.si_pid() } == pid;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return false;
        }
    }
}

#[cfg(not(unix))]
pub fn wait_leader_exit(_leader_pid: u32) -> bool {
    false
}

/// Os processos vivos que ainda carregam o SID `sid`. Zumbi não conta: no
/// Linux o líder não colhido (e o job morto à espera do `init`) segue em
/// `/proc` com o SID.
/// Só os testes do app usam.
#[doc(hidden)]
#[cfg(unix)]
pub fn pids_in_session(sid: u32) -> Vec<libc::pid_t> {
    let Ok(sid) = libc::pid_t::try_from(sid) else {
        return Vec::new();
    };
    all_pids()
        .into_iter()
        .filter(|pid| unsafe { libc::getsid(*pid) } == sid)
        .filter(|pid| !is_zombie(*pid))
        .collect()
}

#[doc(hidden)]
#[cfg(target_os = "linux")]
pub fn is_zombie(pid: libc::pid_t) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| Some(stat.rsplit_once(')')?.1.split_whitespace().next()? == "Z"))
        .unwrap_or(false)
}

/// No macOS o zumbi já não responde ao `getsid`.
#[doc(hidden)]
#[cfg(all(unix, not(target_os = "linux")))]
pub fn is_zombie(_pid: libc::pid_t) -> bool {
    false
}

/// SIGKILL em cada process group da sessão `sid`, o do líder por último.
///
/// Mais de uma passada: um job pode ter acabado de criar grupo novo entre a
/// listagem e o sinal. Para quando uma passada não acha grupo nenhum.
#[cfg(unix)]
pub fn kill_session(sid: u32) {
    let Ok(sid) = libc::pid_t::try_from(sid) else {
        return;
    };
    if sid <= 1 || sid == unsafe { libc::getsid(0) } {
        return;
    }
    let own_group = unsafe { libc::getpgid(0) };
    for _ in 0..3 {
        let groups = groups_in_session(sid, own_group);
        if groups.is_empty() {
            break;
        }
        for group in groups.iter().filter(|g| **g != sid) {
            unsafe { libc::killpg(*group, libc::SIGKILL) };
        }
        unsafe { libc::killpg(sid, libc::SIGKILL) };
    }
}

#[cfg(not(unix))]
pub fn kill_session(_sid: u32) {}

/// Para (`SIGSTOP`) ou retoma (`SIGCONT`) cada process group da sessão
/// `sid`: o shell do pane e o `claude` (ou outro job) que roda na frente
/// dele, cada um no próprio grupo. É o "Desfazer" do fechamento: fechado, o
/// agente não segue agindo escondido.
///
/// Para: o grupo do líder (o shell) primeiro, e os jobs só quando ele já
/// está parado — parado, ele não vê o job parar e não toma o terminal de
/// volta ("Stopped"). Sem a espera, o `wait4` em que o shell dorme acorda
/// pelo sinal, acha o job já parado antes de o shell parar e o relata na
/// volta (o dash do Linux tomava o terminal assim). Retoma: os jobs
/// primeiro, o shell por último; quando ele acorda o job já está rodando e
/// não há parada a relatar.
#[cfg(unix)]
pub fn signal_session(sid: u32, stop: bool) {
    let Ok(sid) = libc::pid_t::try_from(sid) else {
        return;
    };
    if sid <= 1 || sid == unsafe { libc::getsid(0) } {
        return;
    }
    let sig = if stop { libc::SIGSTOP } else { libc::SIGCONT };
    let own_group = unsafe { libc::getpgid(0) };
    if stop {
        unsafe { libc::killpg(sid, sig) };
        wait_stopped(sid);
    }
    // Duas passadas: um job pode ter aberto grupo entre a lista e o sinal.
    for _ in 0..2 {
        for group in groups_in_session(sid, own_group)
            .into_iter()
            .filter(|g| *g != sid)
        {
            unsafe { libc::killpg(group, sig) };
        }
    }
    if !stop {
        unsafe { libc::killpg(sid, sig) };
    }
}

#[cfg(not(unix))]
pub fn signal_session(_sid: u32, _stop: bool) {}

/// Espera `pid` parar, até um teto curto: passado dele, segue (pid morto ou
/// sem leitura também seguem).
#[cfg(unix)]
fn wait_stopped(pid: libc::pid_t) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while is_stopped(pid) == Some(false) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// O processo está parado? `T`/`t` no `/proc/<pid>/stat`.
#[cfg(target_os = "linux")]
fn is_stopped(pid: libc::pid_t) -> Option<bool> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let state = stat.rsplit_once(')')?.1.split_whitespace().next()?;
    Some(matches!(state, "T" | "t"))
}

/// O processo está parado? `SSTOP` (4, de `<sys/proc.h>`) no `pbi_status`.
#[cfg(target_os = "macos")]
fn is_stopped(pid: libc::pid_t) -> Option<bool> {
    const SSTOP: u32 = 4;
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (got == size).then_some(info.pbi_status == SSTOP)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn is_stopped(_pid: libc::pid_t) -> Option<bool> {
    None
}

/// Os grupos dos processos vivos cuja sessão é `sid`, nunca 0, 1 nem o do app.
#[cfg(unix)]
fn groups_in_session(sid: libc::pid_t, own_group: libc::pid_t) -> Vec<libc::pid_t> {
    let mut groups: Vec<libc::pid_t> = all_pids()
        .into_iter()
        .filter(|pid| unsafe { libc::getsid(*pid) } == sid)
        .map(|pid| unsafe { libc::getpgid(pid) })
        .filter(|group| *group > 1 && *group != own_group)
        .collect();
    groups.sort_unstable();
    groups.dedup();
    groups
}

#[cfg(target_os = "macos")]
fn all_pids() -> Vec<libc::pid_t> {
    const PROC_ALL_PIDS: u32 = 1;
    let needed = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return Vec::new();
    }
    let slots = needed as usize / std::mem::size_of::<libc::c_int>() + 16;
    let mut buf = vec![0 as libc::c_int; slots];
    let cap = (buf.len() * std::mem::size_of::<libc::c_int>()) as libc::c_int;
    let got = unsafe {
        libc::proc_listpids(PROC_ALL_PIDS, 0, buf.as_mut_ptr() as *mut libc::c_void, cap)
    };
    if got <= 0 {
        return Vec::new();
    }
    let count = got as usize / std::mem::size_of::<libc::c_int>();
    buf.into_iter().take(count).filter(|p| *p > 1).collect()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn all_pids() -> Vec<libc::pid_t> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<libc::pid_t>().ok())
        .filter(|p| *p > 1)
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// O estado do processo como o `ps` mostra (`T` = parado).
    fn stat(pid: libc::pid_t) -> String {
        let out = Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn until(what: &str, mut ok: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ok() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Um shell líder de sessão (como o do pane) com um job em grupo próprio
    /// (como o `claude` digitado): parar pega os dois grupos, retomar solta
    /// os dois, e o `killpg` de sempre derruba tudo depois. O job abre o
    /// grupo dele com `setpgrp`: o `set -m` do dash (o `/bin/sh` do Linux)
    /// sem tty desliga o controle de jobs e deixa o job no grupo do líder.
    #[test]
    fn signal_session_stops_and_resumes_every_group_of_the_session() {
        let mut leader = unsafe {
            Command::new("/bin/sh")
                .args([
                    "-c",
                    "perl -e 'setpgrp(0, 0); exec @ARGV' sleep 300 & echo $!; sleep 300",
                ])
                .stdout(Stdio::piped())
                .pre_exec(|| {
                    libc::setsid();
                    Ok(())
                })
                .spawn()
                .unwrap()
        };
        let sid = leader.id();
        let mut line = String::new();
        std::io::BufReader::new(leader.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let job: libc::pid_t = line.trim().parse().unwrap();
        until("o shell e os dois sleeps na sessão", || {
            pids_in_session(sid).len() >= 3
        });
        // O `$!` sai antes de o perl abrir o grupo.
        until("o job no grupo dele", || {
            (unsafe { libc::getpgid(job) }) != sid as libc::pid_t
        });

        signal_session(sid, true);
        until("todos parados (T)", || {
            pids_in_session(sid)
                .iter()
                .all(|p| stat(*p).starts_with('T'))
        });

        signal_session(sid, false);
        until("todos rodando de novo", || {
            pids_in_session(sid)
                .iter()
                .all(|p| !stat(*p).starts_with('T'))
        });

        kill_session(sid);
        let _ = leader.wait();
        until("a sessão inteira morreu", || {
            pids_in_session(sid).is_empty()
        });
    }

    /// Parado e morto pelo caminho de sempre (`killpg` com SIGKILL): o
    /// prazo que vence não precisa retomar antes.
    #[test]
    fn a_stopped_group_dies_by_killpg() {
        let mut leader = unsafe {
            Command::new("sleep")
                .arg("300")
                .pre_exec(|| {
                    libc::setsid();
                    Ok(())
                })
                .spawn()
                .unwrap()
        };
        let pid = leader.id();
        signal_session(pid, true);
        until("parado (T)", || stat(pid as libc::pid_t).starts_with('T'));
        crate::process_group::kill_process_group(pid).unwrap();
        let status = leader.wait().unwrap();
        assert!(!status.success());
    }
}
