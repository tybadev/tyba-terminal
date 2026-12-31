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
//!
//! Script que o código de PRODUÇÃO grava dentro deste processo (o que o teste
//! exercita é justamente essa gravação) não tem como passar por um filho: aí
//! quem executa repete o `exec` — [`output_past_etxtbsy`].

use std::path::Path;
use std::process::{Command, Output};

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

/// Roda `cmd` e repete enquanto o `exec` falhar com `ETXTBSY`, para o
/// executável gravado pelo código de produção neste processo. A janela é a
/// do `fork` até o `exec` do filho de outro teste: as tentativas são poucas e
/// curtas, e qualquer outro erro volta na hora.
pub(crate) fn output_past_etxtbsy(cmd: &mut Command) -> std::io::Result<Output> {
    let mut tries = 0;
    loop {
        match cmd.output() {
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && tries < 10 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(10 * tries));
            }
            other => return other,
        }
    }
}
