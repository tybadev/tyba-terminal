//! Id curto estável, como o do Rex (`misty-vale 689b99`): o fim do id.
//!
//! Mesmo algoritmo de `short_ids` da CLI na S0 (PR #628), para que o id
//! curto que `tyba session ls` mostra hoje continue o mesmo quando a CLI
//! passar a ler do registro.

/// Quantos hex do fim do id o id curto mostra, no mínimo.
pub const SHORT_ID_LEN: usize = 6;

/// O id curto de cada id: os últimos [`SHORT_ID_LEN`] hex (sem hífens, em
/// minúsculas), crescendo um a um enquanto outro id da lista terminar igual.
/// Estável: só muda se nascer outro id com o mesmo fim. Por ser o fim do id,
/// digitar o id curto acha o item pelo sufixo.
pub fn short_ids(ids: &[&str]) -> Vec<String> {
    let simple: Vec<Vec<char>> = ids
        .iter()
        .map(|id| {
            id.chars()
                .filter(|c| *c != '-')
                .map(|c| c.to_ascii_lowercase())
                .collect()
        })
        .collect();
    let tail = |s: &[char], n: usize| s[s.len().saturating_sub(n)..].to_vec();
    simple
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut n = SHORT_ID_LEN.min(s.len());
            while n < s.len()
                && simple
                    .iter()
                    .enumerate()
                    .any(|(j, o)| j != i && o.ends_with(&tail(s, n)))
            {
                n += 1;
            }
            tail(s, n).into_iter().collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_id_is_the_end_of_the_id_without_hyphens() {
        let ids = ["0d6c1f2e-1111-4222-8333-ABCDEF689B99"];
        assert_eq!(short_ids(&ids), vec!["689b99"]);
    }

    #[test]
    fn short_id_grows_only_while_another_id_ends_the_same() {
        let ids = [
            "00000000-0000-4000-8000-00000a689b99",
            "00000000-0000-4000-8000-00000b689b99",
            "00000000-0000-4000-8000-000000123456",
        ];
        assert_eq!(short_ids(&ids), vec!["a689b99", "b689b99", "123456"]);
        // Sozinho, cada um volta ao mínimo: o id curto não depende da ordem.
        assert_eq!(short_ids(&ids[..1]), vec!["689b99"]);
    }

    #[test]
    fn short_id_of_a_short_string_is_the_whole_string() {
        assert_eq!(short_ids(&["ab"]), vec!["ab"]);
    }
}
