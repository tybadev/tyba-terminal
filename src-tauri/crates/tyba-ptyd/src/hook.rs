//! `tyba-ptyd _hook --observe`: o hook do claude no servidor remoto. Por
//! enquanto só o guarda-corpo fixo ([`guard_rail_output`], o mesmo do
//! `tyba _hook --observe` do app); mandar o evento ao daemon vem depois.
//!
//! Sai sempre com 0 e nunca decide por falha: stdin ilegível, vazio, JSON
//! inválido ou payload acima de [`MAX_PAYLOAD_BYTES`] dão stdout vazio, que
//! para o Claude é "sem decisão". O hook nunca trava nem derruba o claude.

use std::io::{Read, Write};

use crate::guard_rail::guard_rail_output;

/// Teto do payload lido do stdin. Bem acima de um `PreToolUse` de verdade;
/// acima dele o hook não lê mais e sai sem decisão.
pub const MAX_PAYLOAD_BYTES: u64 = 4 * 1024 * 1024;

/// O payload cru do hook → o JSON de `deny` do guarda-corpo, ou `None`.
pub fn observe(payload: &[u8]) -> Option<String> {
    let event: serde_json::Value = serde_json::from_slice(payload).ok()?;
    guard_rail_output(&event)
}

/// Lê o payload (com teto), aplica [`observe`] e escreve o `deny`, se houver.
/// Devolve sempre 0.
pub fn run_observe<R: Read, W: Write>(stdin: R, mut stdout: W) -> i32 {
    let mut buf = Vec::new();
    if stdin
        .take(MAX_PAYLOAD_BYTES + 1)
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() as u64 > MAX_PAYLOAD_BYTES
    {
        return 0;
    }
    if let Some(out) = observe(&buf) {
        let _ = stdout.write_all(out.as_bytes());
        let _ = stdout.write_all(b"\n");
        let _ = stdout.flush();
    }
    0
}
