//! Forma aceita do id nativo de conversa de um agente (`claude --resume <id>`,
//! `codex resume <id>`). Puro: o app (`agent::conversation`) e o `route` do
//! `claude` ([`crate::claude_cli`]) usam o mesmo filtro.

/// Comprimento aceito. O piso corta lixo (`""`, `"1"`); o teto existe porque o
/// valor vira argumento de linha de comando, e id de conversa de CLI nenhuma
/// chega perto disso.
const MIN_LEN: usize = 8;
pub const MAX_LEN: usize = 64;

/// O id serve de argumento para `claude --resume` / `codex resume`. Aceitar só
/// esta forma é o que garante que nada com espaço, aspas ou `-` inicial —
/// sequência que a CLI leria como opção — chegue ao argv.
pub fn is_plausible(id: &str) -> bool {
    let len = id.len();
    if !(MIN_LEN..=MAX_LEN).contains(&len) {
        return false;
    }
    if !id.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return false;
    }
    id.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}
