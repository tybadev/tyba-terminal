//! Matar ou sinalizar o process group do líder de um PTY (`killpg`).

#[cfg(unix)]
pub fn kill_process_group(leader_pid: u32) -> std::io::Result<()> {
    signal_process_group(leader_pid, libc::SIGKILL)
}

#[cfg(unix)]
pub fn signal_process_group(leader_pid: u32, sig: libc::c_int) -> std::io::Result<()> {
    let pgid = unsafe { libc::getpgid(leader_pid as libc::pid_t) };
    if pgid < 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ESRCH) => Ok(()),
            _ => Err(err),
        };
    }
    let rc = unsafe { libc::killpg(pgid, sig) };
    if rc == -1 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ESRCH) {
            return Err(err);
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn kill_process_group(_leader_pid: u32) -> std::io::Result<()> {
    Ok(())
}
