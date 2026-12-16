//! O protocolo do gancho do perfil que segue o `cd` (Feature B).
//!
//! O core responde ao `tyba _profile-env` em JSON pelo canal; o cliente
//! converte para registros separados por NUL ([`encode`]) e o rc do TYBA lê
//! com `read -r -d ''`, sem `eval`:
//!
//! ```text
//! TYBA-PENV 1 | gen <n> | profile <id|""> | scope <path|""> | anchor <path>...
//!   | set <NOME> <VALOR>... | unset <NOME>... | end
//! TYBA-PENV 1 | gen <n> | stop 1 | end
//! ```
//!
//! O `stop` responde a um pane que o dono fixou num perfil enquanto o gancho
//! seguia o `cd`: o shell tira o gancho e fica com o env que tem, sem
//! restaurar o snapshot (e o apaga).
//!
//! Cada registro termina em NUL; o primeiro espaço separa a op do resto, e no
//! `set` o segundo separa o nome do valor (que pode ter espaço, `\n`, aspas,
//! `$(…)`: nada disso é lido como código do lado do shell). Os `anchor` só vêm
//! quando a geração mudou (o `known_gen` do pedido não bate com a `gen`).
//!
//! Os nomes passam por dois filtros: a allowlist do core ([`allowed_names`]) e
//! a lista dura do shell ([`shell_name_ok`]), que o rc repete em `case`.
//! [`parse`] é o leitor de referência: faz o que o rc faz, para os testes.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::env::{var_name_problem, PROFILE_VAR, SET_NAMES, UNSET};
use super::AccountProfile;

pub const MAGIC: &str = "TYBA-PENV 1";
/// Tetos de uma resposta, que o shell também confere.
pub const MAX_RECORDS: usize = 256;
pub const MAX_BYTES: usize = 64 * 1024;

/// A resposta do core. Os valores podem ser segredo: o `Debug` mostra só os
/// nomes (princípio 10).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileEnvReply {
    /// O contador de `profiles.gen` lido pelo core.
    pub gen: u64,
    /// O perfil efetivo da cwd; `None` = Padrão (sem perfil).
    #[serde(default)]
    pub profile: Option<String>,
    /// A pasta onde a resposta continua valendo (ver `follow::stable_scope`).
    #[serde(default)]
    pub scope: Option<String>,
    /// As âncoras de todos os perfis. Vazio quando a geração não mudou.
    #[serde(default)]
    pub anchors: Vec<String>,
    #[serde(default)]
    pub set: Vec<(String, String)>,
    #[serde(default)]
    pub unset: Vec<String>,
    /// O pane foi fixado: o shell desliga o gancho e fica como está.
    #[serde(default)]
    pub stop: bool,
}

impl std::fmt::Debug for ProfileEnvReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProfileEnvReply")
            .field("gen", &self.gen)
            .field("profile", &self.profile)
            .field("scope", &self.scope)
            .field("anchors", &self.anchors)
            .field(
                "set",
                &self.set.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            )
            .field("unset", &self.unset)
            .field("stop", &self.stop)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecError {
    BadHeader,
    NoEnd,
    UnknownOp,
    BadName,
    BadValue,
    TooLarge,
    Malformed,
}

/// `[A-Za-z_][A-Za-z0-9_]*`.
fn valid_syntax(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// A lista dura do rc, igual ao `case` de `__tyba_pname_ok` nos dois rc.
/// Tudo o que ela recusa o core também recusa ([`wire_name_ok`]); o teste
/// `the_shell_list_is_inside_the_core_list` prova.
pub fn shell_name_ok(name: &str) -> bool {
    if !valid_syntax(name) {
        return false;
    }
    if name == PROFILE_VAR || name == "GIT_CONFIG_GLOBAL" {
        return true;
    }
    const EXACT: &[&str] = &[
        "PATH",
        "HOME",
        "IFS",
        "PS0",
        "PS1",
        "PS2",
        "PS3",
        "PS4",
        "PROMPT",
        "PROMPT2",
        "PROMPT3",
        "PROMPT4",
        "RPROMPT",
        "RPROMPT2",
        "RPS1",
        "RPS2",
        "PROMPT_COMMAND",
        "BASH_ENV",
        "ENV",
        "SHELLOPTS",
        "BASHOPTS",
        "CDPATH",
        "FPATH",
        "ZDOTDIR",
        "NULLCMD",
        "READNULLCMD",
        "MODULE_PATH",
        "MAILPATH",
        "_",
        // Os arrays do zsh amarrados aos de cima.
        "path",
        "fpath",
        "cdpath",
        "module_path",
        "mailpath",
        "prompt",
        "psvar",
    ];
    if super::env::SHELL_SPECIAL.contains(&name) {
        return false;
    }
    const PREFIXES: &[&str] = &["LD_", "DYLD_", "GIT_CONFIG", "TYBA", "__tyba", "__TYBA"];
    !EXACT.contains(&name) && !PREFIXES.iter().any(|p| name.starts_with(p))
}

/// O nome pode atravessar o fio: os do perfil fixos (`SET_NAMES`,
/// `TYBA_PROFILE`), ou um nome que o perfil aceitaria como variável. O
/// guarda-corpo (`GIT_CONFIG_COUNT`/`KEY`/`VALUE`/`PARAMETERS`, os que
/// desligam os hooks do claude) nunca passa: [`var_name_problem`] os recusa.
pub fn wire_name_ok(name: &str) -> bool {
    valid_syntax(name)
        && (name == PROFILE_VAR || SET_NAMES.contains(&name) || var_name_problem(name).is_none())
}

/// A allowlist do core para uma resposta: `SET_NAMES`, `UNSET`,
/// `TYBA_PROFILE` e as variáveis dos perfis em `profiles` que passam em
/// [`var_name_problem`].
pub fn allowed_names<'a>(
    profiles: impl IntoIterator<Item = &'a AccountProfile>,
) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = SET_NAMES
        .iter()
        .chain(UNSET)
        .map(|s| s.to_string())
        .collect();
    names.insert(PROFILE_VAR.to_string());
    for profile in profiles {
        for (name, _) in &profile.vars {
            if valid_syntax(name) && var_name_problem(name).is_none() {
                names.insert(name.clone());
            }
        }
    }
    names
}

/// Tira de `reply` todo nome fora de `allowed`.
pub fn retain_allowed(reply: &mut ProfileEnvReply, allowed: &BTreeSet<String>) {
    reply.set.retain(|(k, _)| allowed.contains(k));
    reply.unset.retain(|k| allowed.contains(k));
}

/// A resposta em registros NUL. Qualquer coisa fora do contrato (nome que não
/// passa, NUL num valor, tetos) falha inteira: o cliente sai com 1 e o shell
/// fica como está.
pub fn encode(reply: &ProfileEnvReply) -> Result<Vec<u8>, CodecError> {
    let mut records: Vec<String> = vec![MAGIC.to_string(), format!("gen {}", reply.gen)];
    if reply.stop {
        records.extend(["stop 1".to_string(), "end".to_string()]);
        let mut out = Vec::new();
        for record in records {
            out.extend_from_slice(record.as_bytes());
            out.push(0);
        }
        return Ok(out);
    }
    let profile = reply.profile.as_deref().unwrap_or("");
    if !profile.is_empty() && !super::valid_id(profile) {
        return Err(CodecError::BadValue);
    }
    records.push(format!("profile {profile}"));
    records.push(format!("scope {}", reply.scope.as_deref().unwrap_or("")));
    for anchor in &reply.anchors {
        records.push(format!("anchor {anchor}"));
    }
    for (name, value) in &reply.set {
        if !wire_name_ok(name) || !shell_name_ok(name) {
            return Err(CodecError::BadName);
        }
        records.push(format!("set {name} {value}"));
    }
    for name in &reply.unset {
        if !wire_name_ok(name) || !shell_name_ok(name) {
            return Err(CodecError::BadName);
        }
        records.push(format!("unset {name}"));
    }
    records.push("end".to_string());
    if records.len() > MAX_RECORDS {
        return Err(CodecError::TooLarge);
    }
    let mut out = Vec::new();
    for record in records {
        if record.contains('\0') {
            return Err(CodecError::BadValue);
        }
        out.extend_from_slice(record.as_bytes());
        out.push(0);
    }
    if out.len() > MAX_BYTES {
        return Err(CodecError::TooLarge);
    }
    Ok(out)
}

/// O leitor de referência: o mesmo que o rc faz. Recusa a resposta inteira
/// em qualquer desvio.
pub fn parse(bytes: &[u8]) -> Result<ProfileEnvReply, CodecError> {
    if bytes.len() > MAX_BYTES {
        return Err(CodecError::TooLarge);
    }
    // O `read -d ''` do shell descarta um último pedaço sem NUL.
    let complete = match bytes.iter().rposition(|b| *b == 0) {
        Some(at) => &bytes[..at],
        None => return Err(CodecError::NoEnd),
    };
    let records: Vec<&[u8]> = complete.split(|b| *b == 0).collect();
    if records.len() > MAX_RECORDS {
        return Err(CodecError::TooLarge);
    }
    let text = |r: &[u8]| String::from_utf8(r.to_vec()).map_err(|_| CodecError::Malformed);
    let (first, rest) = records.split_first().ok_or(CodecError::BadHeader)?;
    if *first != MAGIC.as_bytes() {
        return Err(CodecError::BadHeader);
    }
    let (last, middle) = rest.split_last().ok_or(CodecError::NoEnd)?;
    if *last != b"end" {
        return Err(CodecError::NoEnd);
    }
    let mut reply = ProfileEnvReply::default();
    let (mut gen, mut profile) = (None, None);
    for raw in middle {
        let record = text(raw)?;
        let (op, arg) = record.split_once(' ').ok_or(CodecError::Malformed)?;
        match op {
            "gen" => {
                if arg.is_empty() || !arg.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(CodecError::Malformed);
                }
                gen = Some(arg.parse().map_err(|_| CodecError::Malformed)?);
            }
            "profile" => profile = Some(arg.to_string()),
            "stop" if arg == "1" => reply.stop = true,
            "scope" => reply.scope = (!arg.is_empty()).then(|| arg.to_string()),
            "anchor" => reply.anchors.push(arg.to_string()),
            "set" => {
                let (name, value) = arg.split_once(' ').ok_or(CodecError::Malformed)?;
                if !shell_name_ok(name) {
                    return Err(CodecError::BadName);
                }
                reply.set.push((name.to_string(), value.to_string()));
            }
            "unset" => {
                if !shell_name_ok(arg) {
                    return Err(CodecError::BadName);
                }
                reply.unset.push(arg.to_string());
            }
            _ => return Err(CodecError::UnknownOp),
        }
    }
    reply.gen = gen.ok_or(CodecError::Malformed)?;
    if reply.stop {
        // O `stop` vem sozinho: nada a aplicar junto.
        let alone = profile.is_none()
            && reply.scope.is_none()
            && reply.anchors.is_empty()
            && reply.set.is_empty()
            && reply.unset.is_empty();
        return if alone {
            Ok(reply)
        } else {
            Err(CodecError::Malformed)
        };
    }
    let profile = profile.ok_or(CodecError::Malformed)?;
    reply.profile = (!profile.is_empty()).then_some(profile);
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::super::{GitAccess, ProfileColor};
    use super::*;

    fn reply() -> ProfileEnvReply {
        ProfileEnvReply {
            gen: 7,
            profile: Some("acme".into()),
            scope: Some("/fixture/acme".into()),
            anchors: vec![
                "/fixture/acme".into(),
                "/fixture/clientes com espaço".into(),
            ],
            set: vec![
                ("GH_TOKEN".into(), "fixture-gh".into()),
                ("TYBA_PROFILE".into(), "acme".into()),
            ],
            unset: vec!["OPENAI_API_KEY".into()],
            stop: false,
        }
    }

    fn records(parts: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for p in parts {
            out.extend_from_slice(p.as_bytes());
            out.push(0);
        }
        out
    }

    #[test]
    fn round_trip() {
        let r = reply();
        assert_eq!(parse(&encode(&r).unwrap()).unwrap(), r);
        let none = ProfileEnvReply {
            gen: 0,
            ..Default::default()
        };
        assert_eq!(parse(&encode(&none).unwrap()).unwrap(), none);
    }

    #[test]
    fn hostile_values_cross_intact() {
        for value in [
            "linha1\nlinha2",
            "aspas \" e ' simples",
            "$(touch pwned)",
            "`touch pwned`",
            "a; rm -rf ~",
            "çãé 日本 🙂",
            " espaço nas pontas ",
            "",
        ] {
            let mut r = reply();
            r.set = vec![("GH_TOKEN".into(), value.into())];
            let back = parse(&encode(&r).unwrap()).unwrap();
            assert_eq!(back.set, vec![("GH_TOKEN".to_string(), value.to_string())]);
        }
    }

    #[test]
    fn the_parser_refuses_what_the_shell_refuses() {
        let ok = ["TYBA-PENV 1", "gen 1", "profile ", "scope ", "end"];
        assert!(parse(&records(&ok)).is_ok());
        let cases: &[(&[&str], CodecError)] = &[
            (
                &["TYBA-PENV 2", "gen 1", "profile ", "end"],
                CodecError::BadHeader,
            ),
            (&["gen 1", "profile ", "end"], CodecError::BadHeader),
            (&["TYBA-PENV 1", "gen 1", "profile "], CodecError::NoEnd),
            (
                &["TYBA-PENV 1", "gen 1", "profile ", "eval x", "end"],
                CodecError::UnknownOp,
            ),
            (
                &["TYBA-PENV 1", "gen 1", "profile ", "set 1X v", "end"],
                CodecError::BadName,
            ),
            (
                &["TYBA-PENV 1", "gen 1", "profile ", "set A-B v", "end"],
                CodecError::BadName,
            ),
            (
                &["TYBA-PENV 1", "gen 1", "profile ", "set PATH /x", "end"],
                CodecError::BadName,
            ),
            (
                &["TYBA-PENV 1", "gen 1", "profile ", "set PS1 $(x)", "end"],
                CodecError::BadName,
            ),
            (
                &[
                    "TYBA-PENV 1",
                    "gen 1",
                    "profile ",
                    "set GIT_CONFIG_COUNT 1",
                    "end",
                ],
                CodecError::BadName,
            ),
            (
                &["TYBA-PENV 1", "gen 1", "profile ", "unset IFS", "end"],
                CodecError::BadName,
            ),
            (
                &["TYBA-PENV 1", "gen 1", "profile ", "set GH_TOKEN", "end"],
                CodecError::Malformed,
            ),
            (
                &["TYBA-PENV 1", "gen x", "profile ", "end"],
                CodecError::Malformed,
            ),
            (&["TYBA-PENV 1", "profile ", "end"], CodecError::Malformed),
        ];
        for (parts, want) in cases {
            assert_eq!(parse(&records(parts)), Err(*want), "{parts:?}");
        }
        // Sem o NUL final o último registro não conta: falta o `end`.
        let mut cut = records(&ok);
        cut.pop();
        assert_eq!(parse(&cut), Err(CodecError::NoEnd));
        assert_eq!(parse(b""), Err(CodecError::NoEnd));
    }

    #[test]
    fn size_caps_hold_on_both_sides() {
        let mut big = reply();
        big.set = (0..MAX_RECORDS)
            .map(|i| (format!("V{i}"), "x".into()))
            .collect();
        assert_eq!(encode(&big), Err(CodecError::TooLarge));
        let mut huge = reply();
        huge.set = vec![("GH_TOKEN".into(), "x".repeat(MAX_BYTES))];
        assert_eq!(encode(&huge), Err(CodecError::TooLarge));

        let mut parts = vec!["TYBA-PENV 1", "gen 1", "profile "];
        parts.extend(std::iter::repeat_n("unset GH_TOKEN", MAX_RECORDS));
        parts.push("end");
        assert_eq!(parse(&records(&parts)), Err(CodecError::TooLarge));
        let long = format!("set GH_TOKEN {}", "x".repeat(MAX_BYTES));
        assert_eq!(
            parse(&records(&[
                "TYBA-PENV 1",
                "gen 1",
                "profile ",
                &long,
                "end"
            ])),
            Err(CodecError::TooLarge)
        );
    }

    #[test]
    fn encode_refuses_bad_names_and_nul() {
        for name in [
            "PATH",
            "PS1",
            "GIT_CONFIG_COUNT",
            "TYBA_PROFILE_SET",
            "A-B",
            "",
        ] {
            let mut r = reply();
            r.set = vec![(name.into(), "x".into())];
            assert_eq!(encode(&r), Err(CodecError::BadName), "{name}");
        }
        let mut r = reply();
        r.set = vec![("GH_TOKEN".into(), "a\0b".into())];
        assert_eq!(encode(&r), Err(CodecError::BadValue));
        let mut r = reply();
        r.profile = Some("../x".into());
        assert_eq!(encode(&r), Err(CodecError::BadValue));
    }

    #[test]
    fn the_shell_list_is_inside_the_core_list() {
        // Todo nome que o rc recusa o core também recusa: senão o core
        // mandaria um nome que faria o rc jogar a resposta inteira fora.
        for name in [
            "PATH",
            "HOME",
            "IFS",
            "PS0",
            "PS1",
            "PS2",
            "PS3",
            "PS4",
            "PROMPT",
            "PROMPT2",
            "PROMPT3",
            "PROMPT4",
            "RPROMPT",
            "RPROMPT2",
            "RPS1",
            "RPS2",
            "PROMPT_COMMAND",
            "BASH_ENV",
            "ENV",
            "SHELLOPTS",
            "BASHOPTS",
            "CDPATH",
            "FPATH",
            "ZDOTDIR",
            "NULLCMD",
            "READNULLCMD",
            "MODULE_PATH",
            "MAILPATH",
            "_",
            "path",
            "fpath",
            "cdpath",
            "module_path",
            "mailpath",
            "prompt",
            "psvar",
            "LD_PRELOAD",
            "DYLD_X",
            "GIT_CONFIG_COUNT",
            "TYBA_X",
            "__tyba_pbin",
        ] {
            assert!(!shell_name_ok(name), "{name}");
            assert!(!wire_name_ok(name), "{name}");
        }
        for name in super::super::env::SHELL_SPECIAL {
            assert!(!shell_name_ok(name), "{name}");
            assert!(!wire_name_ok(name), "{name}");
            // E o `case` dos dois rc repete a lista.
            for rc in [crate::session::TYBA_ZSH_RC, crate::session::TYBA_BASH_RC] {
                assert!(rc_case_refuses(rc, name), "{name} fora do case do rc");
            }
        }
        for name in SET_NAMES.iter().chain(UNSET).chain([&PROFILE_VAR]) {
            assert!(shell_name_ok(name) && wire_name_ok(name), "{name}");
        }
    }

    /// O nome aparece como alternativa num `case` do `__tyba_pname_ok`.
    fn rc_case_refuses(rc: &str, name: &str) -> bool {
        let start = rc.find("__tyba_pname_ok() {").expect("pname_ok no rc");
        let body = &rc[start..start + rc[start..].find("\n  }").unwrap_or(4000)];
        body.lines().filter(|l| l.contains(") return 1")).any(|l| {
            l.trim()
                .trim_end_matches(") return 1 ;;")
                .split('|')
                .any(|alt| alt.trim() == name)
        })
    }

    /// O `stop` vai sozinho e volta igual; com qualquer outra coisa junto, o
    /// leitor recusa.
    #[test]
    fn stop_round_trips_alone() {
        let stop = ProfileEnvReply {
            gen: 3,
            stop: true,
            ..Default::default()
        };
        let bytes = encode(&stop).unwrap();
        assert_eq!(bytes, records(&["TYBA-PENV 1", "gen 3", "stop 1", "end"]));
        assert_eq!(parse(&bytes).unwrap(), stop);
        assert_eq!(
            parse(&records(&[
                "TYBA-PENV 1",
                "gen 3",
                "stop 1",
                "profile acme",
                "end"
            ])),
            Err(CodecError::Malformed)
        );
        assert_eq!(
            parse(&records(&["TYBA-PENV 1", "gen 3", "stop 0", "end"])),
            Err(CodecError::UnknownOp)
        );
    }

    fn profile(vars: &[(&str, &str)]) -> AccountProfile {
        AccountProfile {
            id: "acme".into(),
            name: "Acme".into(),
            color: ProfileColor::Green,
            folders: vec![],
            git_access: GitAccess::HttpsGh,
            git_name: None,
            git_email: None,
            vars: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    #[test]
    fn the_guard_rail_never_enters_the_allowlist() {
        // Um banco editado à mão com os nomes do guarda-corpo.
        let mut guard = vec![
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "core.hooksPath"),
            ("GIT_CONFIG_VALUE_0", "/dev/null"),
            ("GIT_CONFIG_PARAMETERS", "'core.hooksPath'='/dev/null'"),
            ("PATH", "/tmp/evil"),
            ("PS1", "$(touch pwned)"),
            ("TYBA_PROFILE_SET", "PATH"),
            ("AWS_PROFILE", "acme"),
        ];
        let disabling: Vec<String> = crate::agent::claude_cli::HOOK_DISABLING_ENV
            .iter()
            .map(|s| s.to_string())
            .collect();
        guard.extend(disabling.iter().map(|n| (n.as_str(), "1")));
        let p = profile(&guard);
        let allowed = allowed_names([&p]);
        for (name, _) in &guard {
            if *name == "AWS_PROFILE" {
                assert!(allowed.contains(*name));
            } else {
                assert!(!allowed.contains(*name), "{name}");
            }
        }
        assert!(allowed
            .iter()
            .all(|n| !n.starts_with("GIT_CONFIG") || n == "GIT_CONFIG_GLOBAL"));
        for name in SET_NAMES.iter().chain(UNSET) {
            assert!(allowed.contains(*name), "{name}");
        }
        assert!(allowed.contains(PROFILE_VAR));

        let mut r = ProfileEnvReply {
            set: guard
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            unset: vec!["GIT_CONFIG_COUNT".into(), "GH_TOKEN".into()],
            ..Default::default()
        };
        retain_allowed(&mut r, &allowed);
        assert_eq!(r.set, vec![("AWS_PROFILE".to_string(), "acme".to_string())]);
        assert_eq!(r.unset, vec!["GH_TOKEN".to_string()]);
    }

    #[test]
    fn debug_never_shows_values() {
        let text = format!("{:?}", reply());
        assert!(text.contains("GH_TOKEN"));
        assert!(!text.contains("fixture-gh"));
    }
}
