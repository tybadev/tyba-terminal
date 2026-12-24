//! Executáveis falsos dos testes, gravados sem abrir o arquivo para escrita
//! NESTE processo.
//!
//! Com `std::fs::write` (ou `fs::copy`) aqui, um `fork` de outro teste em
//! paralelo herda o fd de escrita até o `exec` dele; nessa janela o Linux
//! recusa `execve` do arquivo com `ETXTBSY` ("Text file busy"). No CI isso
//! aparecia como stdout vazio, log que o script devia criar ausente ou erro de
//! `spawn`. Quem escreve aqui é um `sh` filho que já saiu: o fd de escrita
//! nunca existe no processo dos testes, e nenhum `fork` daqui o herda.
//!
//! O corpo vai como argumento, não por pipe: no macOS a `std` cria o pipe e só
//! depois marca `CLOEXEC`, e um fork de outro teste nesse meio levava a ponta
//! de escrita para um processo de fundo — o `cat` nunca via EOF e o `wait`
//! travava.

use std::path::Path;
use std::process::Command;

/// Grava `body` em `path` com o modo `mode` (ex.: `0o755`), por um `sh` filho.
pub(crate) fn write_exec(path: &Path, mode: u32, body: impl AsRef<str>) {
    let status = Command::new("/bin/sh")
        .args([
            "-c",
            "printf '%s' \"$2\" > \"$1\" && chmod \"$3\" \"$1\"",
            "sh",
        ])
        .arg(path)
        .arg(body.as_ref())
        .arg(format!("{mode:o}"))
        .status()
        .unwrap();
    assert!(status.success(), "executável {}", path.display());
}

/// Copia o binário `from` para `to` com o modo `mode`, por um `cp` filho —
/// para executável de verdade, que não cabe num argumento (bytes NUL).
pub(crate) fn copy_exec(from: &Path, to: &Path, mode: u32) {
    let status = Command::new("/bin/sh")
        .args(["-c", "cp \"$1\" \"$2\" && chmod \"$3\" \"$2\"", "sh"])
        .arg(from)
        .arg(to)
        .arg(format!("{mode:o}"))
        .status()
        .unwrap();
    assert!(
        status.success(),
        "cópia {} -> {}",
        from.display(),
        to.display()
    );
}
