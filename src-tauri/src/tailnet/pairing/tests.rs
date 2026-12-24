//! Armazenamento, autorização, revogação e WhoIs. Pastas temporárias; chaves,
//! logins e `StableNodeID`s sintéticos.

use super::*;
use std::io::Read;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

pub(super) fn base() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn file(b: &Path) -> PathBuf {
    b.join("tailnet/pairing").join(FILE)
}

fn mode(p: &Path) -> u32 {
    std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
}

pub(super) fn me(node: &str) -> SelfInfo {
    SelfInfo {
        login: Some("dono@example.com".into()),
        user_id: 42,
        stable_node_id: Some(node.into()),
        dns_name: None,
        ips: vec![],
        key_expiry: None,
    }
}

pub(super) fn peer(node: &str) -> PeerInfo {
    PeerInfo {
        login: Some("dono@example.com".into()),
        user_id: 42,
        stable_node_id: Some(node.into()),
        node_name: Some("tyba-abc123".into()),
        tags: vec![],
        tagged: false,
        shared: false,
        addr: None,
    }
}

fn verified(node: &str) -> VerifiedPeer {
    check_peer(&me("nSELF"), &peer(node)).unwrap()
}

fn key(n: u8) -> PublicKey {
    PublicKey([n; 32])
}

/// Reabrir logo depois de soltar pode dar `busy` por um instante (um
/// `fork` de outro teste herda o fd da trava até o `exec`): o próprio
/// [`Pairings::open`] espera ([`BUSY_WAIT`]).
fn open(b: &Path) -> Pairings {
    Pairings::open(true, b).unwrap()
}

// --- WhoIs -------------------------------------------------------------------

#[test]
fn whois_accepts_only_the_owners_own_untagged_devices() {
    let m = me("nSELF");
    assert!(check_peer(&m, &peer("nPEER")).is_ok());

    let mut p = peer("nPEER");
    p.tagged = true;
    assert_eq!(check_peer(&m, &p), Err(Refusal::Tagged));
    let mut p = peer("nPEER");
    p.tags = vec!["tag:ci".into()];
    assert_eq!(check_peer(&m, &p), Err(Refusal::Tagged));

    let mut p = peer("nPEER");
    p.shared = true;
    assert_eq!(check_peer(&m, &p), Err(Refusal::Shared));

    let mut p = peer("nPEER");
    p.user_id = 7;
    assert_eq!(check_peer(&m, &p), Err(Refusal::OtherUser));
    let mut p = peer("nPEER");
    p.login = Some("outra@example.com".into());
    assert_eq!(check_peer(&m, &p), Err(Refusal::OtherUser));

    let mut p = peer("nPEER");
    p.login = None;
    assert_eq!(check_peer(&m, &p), Err(Refusal::Incomplete));
    let mut p = peer("nPEER");
    p.stable_node_id = Some("n com espaço".into());
    assert_eq!(check_peer(&m, &p), Err(Refusal::Incomplete));

    let mut not_running = me("nSELF");
    not_running.login = None;
    assert_eq!(
        check_peer(&not_running, &peer("nPEER")),
        Err(Refusal::NotRunning)
    );
}

// --- armazenamento -----------------------------------------------------------

#[test]
fn disabled_flag_touches_nothing() {
    let b = base();
    assert_eq!(Pairings::open(false, b.path()).err().unwrap(), "disabled");
    assert!(!b.path().join("tailnet").exists());
}

#[test]
fn pairs_persist_private_and_reread() {
    let b = base();
    let s = open(b.path());
    assert!(s.list().is_empty());
    let d = s.pair(&key(1), &verified("nPEER")).unwrap();
    assert_eq!(d.name.as_deref(), Some("tyba-abc123"));
    assert_eq!(mode(&file(b.path())), 0o600);
    assert_eq!(mode(&b.path().join("tailnet/pairing")), 0o700);
    // Só metadado público no arquivo.
    let text = std::fs::read_to_string(file(b.path())).unwrap();
    assert!(text.contains(&key(1).to_hex()) && text.contains("nPEER"));
    // Sem temporário sobrando.
    let names: Vec<_> = std::fs::read_dir(b.path().join("tailnet/pairing"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(names.is_empty());
    drop(s);
    let again = open(b.path());
    assert_eq!(again.list(), vec![d]);
}

#[test]
fn second_writer_is_busy() {
    let b = base();
    let first = open(b.path());
    let t = std::time::Instant::now();
    assert_eq!(Pairings::open(true, b.path()).err().unwrap(), "busy");
    assert!(t.elapsed() >= BUSY_WAIT, "esperou antes de dar busy");
    drop(first);
    open(b.path());
}

/// A trava solta logo depois (o `fork` de outra thread que herdou o fd
/// chegou ao `exec`): o `open` e o `reset` esperam em vez de dar `busy`.
#[test]
fn a_lock_released_shortly_after_is_waited_for() {
    let b = base();
    for reset in [false, true] {
        let first = open(b.path());
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(first);
        });
        let again = if reset {
            Pairings::reset(true, b.path())
        } else {
            Pairings::open(true, b.path())
        };
        assert!(again.is_ok(), "{:?}", again.err());
        releaser.join().unwrap();
    }
}

#[test]
fn symlinked_file_or_dir_is_refused() {
    let b = base();
    open(b.path()).pair(&key(1), &verified("nPEER")).unwrap();
    let elsewhere = base();
    let target = elsewhere.path().join("devices.json");
    std::fs::copy(file(b.path()), &target).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::remove_file(file(b.path())).unwrap();
    symlink(&target, file(b.path())).unwrap();
    assert_eq!(
        Pairings::open(true, b.path()).err().unwrap(),
        "pairings_file"
    );

    let b = base();
    std::fs::create_dir(b.path().join("tailnet")).unwrap();
    std::fs::set_permissions(
        b.path().join("tailnet"),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    symlink(elsewhere.path(), b.path().join("tailnet/pairing")).unwrap();
    assert_eq!(Pairings::open(true, b.path()).err().unwrap(), "state_dir");
}

#[test]
fn loose_mode_is_refused() {
    let b = base();
    open(b.path()).pair(&key(1), &verified("nPEER")).unwrap();
    std::fs::set_permissions(file(b.path()), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        Pairings::open(true, b.path()).err().unwrap(),
        "pairings_file"
    );
}

#[test]
fn corrupt_file_is_a_clear_error_and_is_never_overwritten() {
    let b = base();
    open(b.path()).pair(&key(1), &verified("nPEER")).unwrap();
    let good = std::fs::read_to_string(file(b.path())).unwrap();
    let cases = [
        "{".to_string(),
        good.replace("\"version\": 2", "\"version\": 2, \"extra\": 1"),
        good.replace(&key(1).to_hex(), "zz"),
        good.replace("tyba-abc123", "tyba\\u202eabc"),
        good.replace("\"nPEER\"", "\"n PEER\""),
        // O mesmo aparelho duas vezes.
        {
            let v: serde_json::Value = serde_json::from_str(&good).unwrap();
            let d = v["devices"][0].clone();
            serde_json::json!({"version": 1, "devices": [d.clone(), d]}).to_string()
        },
    ];
    for bad in cases {
        std::fs::write(file(b.path()), &bad).unwrap();
        assert_eq!(
            Pairings::open(true, b.path()).err().unwrap(),
            "pairings_corrupt",
            "{bad}"
        );
        assert_eq!(std::fs::read_to_string(file(b.path())).unwrap(), bad);
    }
    std::fs::write(
        file(b.path()),
        good.replace("\"version\": 2", "\"version\": 9"),
    )
    .unwrap();
    assert_eq!(
        Pairings::open(true, b.path()).err().unwrap(),
        "pairings_version"
    );
}

// --- autorização -------------------------------------------------------------

#[test]
fn authorize_matches_key_node_and_login_and_has_no_side_effect() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    let before = std::fs::read(file(b.path())).unwrap();
    let list = s.list();

    assert!(s.authorize(&key(1), &verified("nPEER"), Direction::In));
    assert!(
        !s.authorize(&key(2), &verified("nPEER"), Direction::In),
        "outra chave"
    );
    assert!(
        !s.authorize(&key(1), &verified("nOTHER"), Direction::In),
        "outro nó"
    );
    let mut other_login = peer("nPEER");
    other_login.login = Some("x@example.com".into());
    let mut other_me = me("nSELF");
    other_me.login = Some("x@example.com".into());
    let v = check_peer(&other_me, &other_login).unwrap();
    assert!(!s.authorize(&key(1), &v, Direction::In), "outro login");

    assert_eq!(std::fs::read(file(b.path())).unwrap(), before);
    assert_eq!(s.list(), list);
    assert_eq!(s.live_count(&key(1)), 0);
}

#[test]
fn admit_records_last_use_and_refuses_unknown() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    assert!(s
        .admit(
            &key(2),
            &verified("nPEER"),
            Direction::In,
            usize::MAX,
            || {}
        )
        .is_err());
    let live = s
        .admit(
            &key(1),
            &verified("nPEER"),
            Direction::In,
            usize::MAX,
            || {},
        )
        .unwrap();
    assert_eq!(s.live_count(&key(1)), 1);
    drop(s);
    let s = {
        drop(live);
        open(b.path())
    };
    assert!(s.list()[0].last_used_at.is_some());
    assert_eq!(s.live_count(&key(1)), 0);
}

// --- revogação ---------------------------------------------------------------

/// Uma "conexão viva": um socket real com uma thread presa na leitura.
fn live_conn(s: &Pairings, k: &PublicKey, node: &str) -> (Live, std::thread::JoinHandle<usize>) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let closer = ours.try_clone().unwrap();
    let live = s
        .admit(k, &verified(node), Direction::In, usize::MAX, move || {
            let _ = closer.shutdown(std::net::Shutdown::Both);
        })
        .unwrap();
    // O outro lado nunca fecha: só a revogação solta a leitura.
    let reader = std::thread::spawn(move || {
        let _keep = theirs;
        let mut ours = ours;
        let mut buf = [0u8; 8];
        ours.read(&mut buf).unwrap_or(0)
    });
    (live, reader)
}

#[test]
fn revoke_drops_live_connections_at_once_and_persists() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    s.pair(&key(2), &verified("nOTHER")).unwrap();
    let (live1, reader1) = live_conn(&s, &key(1), "nPEER");
    let (live2, _reader2) = live_conn(&s, &key(2), "nOTHER");
    std::thread::sleep(Duration::from_millis(20));
    assert!(!reader1.is_finished());

    assert_eq!(s.revoke(&key(1)), Ok(true));
    assert_eq!(reader1.join().unwrap(), 0, "a leitura viva acabou");
    assert!(live1.revoked());
    assert!(!live2.revoked(), "o outro aparelho segue");
    assert_eq!(s.live_count(&key(1)), 0);
    assert_eq!(s.live_count(&key(2)), 1);
    assert!(!s.authorize(&key(1), &verified("nPEER"), Direction::In));
    assert!(s
        .admit(
            &key(1),
            &verified("nPEER"),
            Direction::In,
            usize::MAX,
            || {}
        )
        .is_err());
    assert_eq!(s.revoke(&key(1)), Ok(false));

    assert_eq!(s.revoke(&key(2)), Ok(true));
    drop((s, live1, live2));
    assert!(open(b.path()).list().is_empty());
}

#[test]
fn repairing_replaces_the_old_entry_and_drops_its_connections() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    let (live, reader) = live_conn(&s, &key(1), "nPEER");
    // Mesmo nó, TYBA reinstalado (chave nova).
    s.pair(&key(3), &verified("nPEER")).unwrap();
    assert_eq!(reader.join().unwrap(), 0);
    assert!(live.revoked());
    let list = s.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].device_pubkey, key(3));
}

#[test]
fn logout_requires_new_pairing_and_drops_everything() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    let (live, reader) = live_conn(&s, &key(1), "nPEER");
    s.logout().unwrap();
    assert_eq!(reader.join().unwrap(), 0);
    assert!(live.revoked());
    assert!(!s.authorize(&key(1), &verified("nPEER"), Direction::In));
    drop((s, live));
    // Continua na lista (a tela mostra "parear de novo"), marcado.
    let s = open(b.path());
    assert_eq!(s.list().len(), 1);
    assert!(s.list()[0].needs_repair);
    // Parear de novo volta a autorizar.
    s.pair(&key(1), &verified("nPEER")).unwrap();
    assert!(s.authorize(&key(1), &verified("nPEER"), Direction::In));
}

// --- achados do gate do T4 ---------------------------------------------------

fn pairing_dir(b: &Path) -> PathBuf {
    b.join("tailnet/pairing")
}

/// A gravação passa a falhar: a pasta fica sem escrita.
fn break_saves(b: &Path, broken: bool) {
    let m = if broken { 0o500 } else { 0o700 };
    std::fs::set_permissions(pairing_dir(b), std::fs::Permissions::from_mode(m)).unwrap();
}

#[test]
fn failed_revoke_changes_nothing_but_drops_connections_and_retry_works() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    let (live, reader) = live_conn(&s, &key(1), "nPEER");
    let before = std::fs::read(file(b.path())).unwrap();
    let list = s.list();

    break_saves(b.path(), true);
    assert_eq!(s.revoke(&key(1)), Err("pairings_file".into()));
    assert_eq!(reader.join().unwrap(), 0, "a conexão caiu mesmo assim");
    assert!(live.revoked());
    assert_eq!(s.list(), list, "a lista não mudou");
    assert_eq!(std::fs::read(file(b.path())).unwrap(), before);

    break_saves(b.path(), false);
    assert_eq!(s.revoke(&key(1)), Ok(true), "tentar de novo grava");
    assert!(!s.authorize(&key(1), &verified("nPEER"), Direction::In));
    drop((s, live));
    assert!(open(b.path()).list().is_empty());
}

#[test]
fn failed_logout_changes_nothing_but_drops_connections_and_retry_works() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    let (live, reader) = live_conn(&s, &key(1), "nPEER");
    let list = s.list();

    break_saves(b.path(), true);
    assert!(s.logout().is_err());
    assert_eq!(reader.join().unwrap(), 0);
    assert!(live.revoked());
    assert_eq!(s.list(), list);
    assert!(!s.list()[0].needs_repair);

    break_saves(b.path(), false);
    s.logout().unwrap();
    assert!(s.list()[0].needs_repair);
    drop((s, live));
    assert!(open(b.path()).list()[0].needs_repair);
}

#[test]
fn pair_refuses_what_load_would_refuse() {
    let b = base();
    let s = open(b.path());
    let mut p = peer("nPEER");
    p.node_name = Some("tyba\u{202e}abc".into());
    let v = check_peer(&me("nSELF"), &p).unwrap();
    assert_eq!(s.pair(&key(1), &v), Err("pairing_invalid".into()));
    assert!(s.list().is_empty());
    assert!(!file(b.path()).exists());
}

#[test]
fn save_has_the_same_caps_as_load() {
    let b = base();
    let s = open(b.path());
    for i in 0..MAX_DEVICES {
        s.pair(&key(i as u8), &verified(&format!("n{i}"))).unwrap();
    }
    let before = std::fs::read(file(b.path())).unwrap();
    assert_eq!(
        s.pair(&key(200), &verified("nMORE")),
        Err("pairings_full".into())
    );
    assert_eq!(s.list().len(), MAX_DEVICES);
    assert_eq!(std::fs::read(file(b.path())).unwrap(), before);
    // Refazer um que já está não conta como a mais.
    s.pair(&key(201), &verified("n0")).unwrap();
    drop(s);
    assert_eq!(open(b.path()).list().len(), MAX_DEVICES);

    // Bytes: recusa antes de escrever.
    let mut big = open(b.path()).list()[0].clone();
    big.name = Some("x".repeat(MAX_FILE as usize));
    let dir = super::super::statedir::private_dir(b.path(), &DIR).unwrap();
    let before = std::fs::read(file(b.path())).unwrap();
    assert_eq!(save(&dir, None, &[big]), Err("pairings_full".into()));
    assert_eq!(std::fs::read(file(b.path())).unwrap(), before);
}

#[test]
fn reset_sets_an_unusable_file_aside_and_starts_empty() {
    for bad in [
        "{".to_string(),
        r#"{"version": 9, "devices": []}"#.to_string(),
    ] {
        let b = base();
        open(b.path()).pair(&key(1), &verified("nPEER")).unwrap();
        std::fs::write(file(b.path()), &bad).unwrap();
        assert!(Pairings::open(true, b.path()).is_err());

        let s = Pairings::reset(true, b.path()).unwrap();
        assert!(s.list().is_empty(), "sem pareamentos: falha fechado");
        assert!(!s.authorize(&key(1), &verified("nPEER"), Direction::In));
        let aside: Vec<_> = std::fs::read_dir(pairing_dir(b.path()))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("devices.json.bad-")
            })
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&aside[0]).unwrap(),
            bad,
            "nada se perde"
        );
        s.pair(&key(2), &verified("nPEER")).unwrap();
        drop(s);
        assert_eq!(open(b.path()).list().len(), 1);
    }
    assert_eq!(
        Pairings::reset(false, base().path()).err().unwrap(),
        "disabled"
    );
}

#[test]
fn a_live_connection_does_not_hold_the_lock() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    let live = s
        .admit(
            &key(1),
            &verified("nPEER"),
            Direction::In,
            usize::MAX,
            || {},
        )
        .unwrap();
    drop(s);
    let again = open(b.path());
    assert_eq!(again.live_count(&key(1)), 0);
    drop(live);
}

// --- T5: teto por aparelho, "último uso" e o nó deste lado -------------------

#[test]
fn admit_refuses_above_the_per_device_cap_and_frees_the_slot_on_drop() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    s.pair(&key(2), &verified("nOTHER")).unwrap();
    let a = s
        .admit(&key(1), &verified("nPEER"), Direction::In, 2, || {})
        .unwrap();
    let _b = s
        .admit(&key(1), &verified("nPEER"), Direction::In, 2, || {})
        .unwrap();
    assert_eq!(
        s.admit(&key(1), &verified("nPEER"), Direction::In, 2, || {})
            .err(),
        Some("too_many".into())
    );
    // O teto é por aparelho.
    let _c = s
        .admit(&key(2), &verified("nOTHER"), Direction::In, 2, || {})
        .unwrap();
    drop(a);
    assert!(s
        .admit(&key(1), &verified("nPEER"), Direction::In, 2, || {})
        .is_ok());
}

/// Entrada e saída com o mesmo aparelho (ele serve e disca este, que
/// também serve): tetos separados, e o "quem está aqui" só conta entrada.
#[test]
fn incoming_and_outgoing_connections_are_counted_apart() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    let admit = |d| s.admit(&key(1), &verified("nPEER"), d, 2, || {});
    let out: Vec<_> = (0..2).map(|_| admit(Direction::Out).unwrap()).collect();
    assert_eq!(admit(Direction::Out).err(), Some("too_many".into()));
    assert_eq!(s.live_count(&key(1)), 0, "as que abro não estão aqui");
    // As de saída não ocupam as vagas de entrada.
    let inc = admit(Direction::In).unwrap();
    let _inc2 = admit(Direction::In).unwrap();
    assert_eq!(admit(Direction::In).err(), Some("too_many".into()));
    assert_eq!(s.live_count(&key(1)), 2);
    drop(inc);
    assert_eq!(s.live_count(&key(1)), 1);
    // A revogação derruba as duas direções.
    assert_eq!(s.revoke(&key(1)), Ok(true));
    assert!(out.iter().all(|l| l.revoked()));
}

#[test]
fn last_use_is_written_at_most_once_per_interval() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    let _first = s
        .admit(
            &key(1),
            &verified("nPEER"),
            Direction::In,
            usize::MAX,
            || {},
        )
        .unwrap();
    use std::os::unix::fs::MetadataExt;
    let ino = || std::fs::metadata(file(b.path())).unwrap().ino();
    let written = ino();
    let text = std::fs::read_to_string(file(b.path())).unwrap();
    assert!(!text.contains("\"last_used_at\": null"), "{text}");
    // A escrita é atômica (arquivo novo a cada gravação): o mesmo inode
    // prova que nada foi gravado.
    for _ in 0..5 {
        let _l = s
            .admit(
                &key(1),
                &verified("nPEER"),
                Direction::In,
                usize::MAX,
                || {},
            )
            .unwrap();
    }
    assert_eq!(ino(), written);
}

#[test]
fn bind_node_keeps_the_first_and_a_new_node_requires_repairing() {
    let b = base();
    let s = open(b.path());
    s.pair(&key(1), &verified("nPEER")).unwrap();
    assert_eq!(s.bind_node("nSELF"), Ok(false));
    assert_eq!(s.bind_node("nSELF"), Ok(false));
    assert!(s.authorize(&key(1), &verified("nPEER"), Direction::In));
    drop(s);
    let s = open(b.path());
    // Gravado: reaberto, o mesmo nó não muda nada.
    assert_eq!(s.bind_node("nSELF"), Ok(false));
    assert!(s.authorize(&key(1), &verified("nPEER"), Direction::In));

    let (live, reader) = live_conn(&s, &key(1), "nPEER");
    assert_eq!(s.bind_node("nNEW"), Ok(true));
    assert!(live.revoked());
    reader.join().unwrap();
    assert!(!s.authorize(&key(1), &verified("nPEER"), Direction::In));
    assert!(s.list()[0].needs_repair);
    drop(s);
    let s = open(b.path());
    assert!(s.list()[0].needs_repair);
    assert_eq!(s.bind_node("nNEW"), Ok(false));
    assert_eq!(s.bind_node(""), Err("node_invalid".into()));
}

// --- T7: o logout solta a lista do nó ------------------------------------------

/// Depois do logout a lista não está presa a nó nenhum (a tela diz "entrar",
/// não "login expirado"); o nó novo se prende sem "troca", e todos seguem em
/// `needs_repair`. Logout que não grava deixa a lista presa ao nó antigo, e
/// o nó novo marca todos pela troca.
#[test]
fn logout_unbinds_the_node_and_the_next_node_still_needs_repair() {
    let b = base();
    let s = open(b.path());
    assert_eq!(s.bound_node(), None);
    s.bind_node("nSELF1").unwrap();
    assert_eq!(s.bound_node().as_deref(), Some("nSELF1"));
    s.pair(&key(1), &verified("nPEER")).unwrap();

    break_saves(b.path(), true);
    assert!(s.logout().is_err());
    assert_eq!(s.bound_node().as_deref(), Some("nSELF1"), "não gravou");
    break_saves(b.path(), false);

    s.logout().unwrap();
    assert_eq!(s.bound_node(), None);
    drop(s);
    let s = open(b.path());
    assert_eq!(s.bound_node(), None, "gravado");
    assert_eq!(s.bind_node("nSELF2"), Ok(false));
    assert!(s.list()[0].needs_repair);
    assert!(!s.authorize(&key(1), &verified("nPEER"), Direction::In));
}

/// Só erro de conteúdo autoriza "Recomeçar lista" (gate do T7a, D).
#[test]
fn only_a_content_error_can_reset_the_list() {
    assert!(content_error("pairings_corrupt"));
    assert!(content_error("pairings_version"));
    assert!(!content_error("pairings_file"));
    assert!(!content_error("pairings_full"));
}

// --- nome do aparelho (T7b) --------------------------------------------------

/// O nome conta em `char` (o mesmo que a tela) e aceita emoji composto
/// (ZWJ e seletor de variação), mas não bidi nem largura zero solta.
#[test]
fn device_label_counts_chars_and_keeps_composed_emoji() {
    assert_eq!(device_label("  studio-mac "), Ok(Some("studio-mac".into())));
    assert_eq!(device_label("   "), Ok(None));
    assert_eq!(device_label("⚙️ infra"), Ok(Some("⚙️ infra".into())));
    assert_eq!(device_label("👩‍💻 api"), Ok(Some("👩‍💻 api".into())));
    // 40 `char`s passam mesmo com mais de 40 unidades UTF-16 ou bytes.
    let forty = "é".repeat(39) + "😀";
    assert_eq!(forty.chars().count(), 40);
    assert!(forty.encode_utf16().count() > 40);
    assert_eq!(device_label(&forty), Ok(Some(forty.clone())));
    assert!(device_label(&"x".repeat(41)).is_err());
    for bad in [
        "a\u{7}b",
        "a\nb",
        "\u{202e}evil",
        "a\u{200b}b",
        "a\u{2066}b",
        "\u{feff}x",
    ] {
        assert_eq!(device_label(bad), Err("bad_label".into()), "{bad:?}");
    }
}

/// T8: tags (texto escondido), braille em branco, formatação musical e
/// pilha de marcas combinantes não passam no nome; o acento real passa.
#[test]
fn device_label_refuses_tag_chars_and_stacked_marks() {
    let zalgo = format!("mac{}", "\u{0301}".repeat(tyba_redact::MAX_MARKS + 1));
    // Gate do T8b, S2: o ZWJ no meio da pilha não zera a conta.
    let joined = format!("a{}", "\u{0301}\u{0301}\u{0301}\u{0301}\u{200D}".repeat(7));
    for bad in [
        joined.as_str(),
        "mac\u{E0072}\u{E006D}",
        "\u{E0001}mac",
        "mac\u{2800}",
        "a\u{1D173}b",
        zalgo.as_str(),
    ] {
        assert_eq!(device_label(bad), Err("bad_label".into()), "{bad:?}");
    }
    assert_eq!(
        device_label("Mac do estu\u{0301}dio"),
        Ok(Some("Mac do estu\u{0301}dio".into()))
    );
    // Gate do T8b, C1: birmanês real (5 marcas numa sílaba) passa.
    let burmese = "Mac \u{101C}\u{103B}\u{103E}\u{1031}\u{102C}\u{1037}";
    assert_eq!(device_label(burmese), Ok(Some(burmese.into())));
}

/// O nome do par vai ao arquivo (versão 2) e volta; a versão 1 (sem nomes)
/// ainda se lê; um nome que a regra de agora recusa sai na leitura, sem
/// derrubar a lista (gate do T8b, S3).
#[test]
fn label_is_saved_and_version_one_still_reads() {
    let b = base();
    let p = open(b.path());
    let d = p
        .pair_labeled(
            &key(1),
            &verified("nPEER"),
            Some("⚙️ studio".into()),
            Access::Both,
        )
        .unwrap();
    assert_eq!(d.label.as_deref(), Some("⚙️ studio"));
    drop(p);
    let good = std::fs::read_to_string(file(b.path())).unwrap();
    assert!(good.contains("\"version\": 2"), "{good}");
    let p = Pairings::open(true, b.path()).unwrap();
    assert_eq!(p.list()[0].label.as_deref(), Some("⚙️ studio"));
    drop(p);

    // Um arquivo da versão 1 (antes do T7b): sem `label`.
    let v1 = good
        .replace("\"version\": 2", "\"version\": 1")
        .replace(",\n      \"label\": \"⚙️ studio\"", "");
    assert!(!v1.contains("label"), "{v1}");
    std::fs::write(file(b.path()), &v1).unwrap();
    let p = Pairings::open(true, b.path()).unwrap();
    assert_eq!(p.list()[0].label, None);
    drop(p);

    let tags: String = "rm"
        .chars()
        .map(|c| format!("\\u{:04x}\\u{:04x}", 0xdb40, 0xdc00 + c as u32))
        .collect();
    let zalgo = format!("studio{}", "\\u0301".repeat(tyba_redact::MAX_MARKS + 1));
    for bad_label in ["studio\\u202e".to_string(), format!("studio{tags}"), zalgo] {
        let bad = good.replace("⚙️ studio", &bad_label);
        assert_ne!(bad, good);
        std::fs::write(file(b.path()), &bad).unwrap();
        let p = Pairings::open(true, b.path()).expect(&bad_label);
        let list = p.list();
        assert_eq!(list.len(), 1, "{bad_label}");
        assert_eq!(list[0].label, None, "{bad_label}");
        assert_eq!(list[0].stable_node_id, "nPEER");
    }
}

/// `pair_labeled` recusa o nome que a leitura recusaria.
#[test]
fn pair_refuses_a_label_the_reader_would_refuse() {
    let b = base();
    let p = open(b.path());
    assert_eq!(
        p.pair_labeled(
            &key(1),
            &verified("nPEER"),
            Some("a\u{202e}b".into()),
            Access::Both
        )
        .err(),
        Some("pairing_invalid".into())
    );
    assert!(p.list().is_empty());
}

// --- mão única -----------------------------------------------------------------

fn admit_in(s: &Pairings, k: &PublicKey, node: &str, d: Direction) -> Result<Live, String> {
    s.admit(k, &verified(node), d, usize::MAX, || {})
}

/// Quem pede grava `Outgoing` e só disca; quem deixa grava `Incoming` e só
/// recebe. O `admit` confere a direção de novo (e falha fechado).
#[test]
fn one_way_pairing_authorizes_only_its_direction() {
    let b = base();
    let s = open(b.path());
    s.pair_labeled(&key(1), &verified("nOUT"), None, Access::Outgoing)
        .unwrap();
    s.pair_labeled(&key(2), &verified("nIN"), None, Access::Incoming)
        .unwrap();

    // Este pediu acesso a 1: o cliente disca, o portão recusa.
    assert!(s.authorize(&key(1), &verified("nOUT"), Direction::Out));
    assert!(!s.authorize(&key(1), &verified("nOUT"), Direction::In));
    assert_eq!(
        admit_in(&s, &key(1), "nOUT", Direction::In).err(),
        Some("unauthorized".into())
    );
    assert!(admit_in(&s, &key(1), "nOUT", Direction::Out).is_ok());

    // Este deixou 2 acessar: o portão recebe, o cliente não disca.
    assert!(s.authorize(&key(2), &verified("nIN"), Direction::In));
    assert!(!s.authorize(&key(2), &verified("nIN"), Direction::Out));
    assert_eq!(
        admit_in(&s, &key(2), "nIN", Direction::Out).err(),
        Some("unauthorized".into())
    );
    assert!(admit_in(&s, &key(2), "nIN", Direction::In).is_ok());

    // `needs_repair` vence a direção.
    s.logout().unwrap();
    for d in [Direction::In, Direction::Out] {
        assert!(!s.authorize(&key(1), &verified("nOUT"), d));
        assert!(!s.authorize(&key(2), &verified("nIN"), d));
    }
}

#[test]
fn access_allows_exactly_its_directions() {
    use Direction::{In, Out};
    assert!(Access::Outgoing.allows(Out) && !Access::Outgoing.allows(In));
    assert!(Access::Incoming.allows(In) && !Access::Incoming.allows(Out));
    assert!(Access::Both.allows(In) && Access::Both.allows(Out));
}

/// O mesmo aparelho pareado no outro sentido soma para `Both`, sem derrubar
/// a conexão viva nem perder a data do pareamento; no mesmo sentido, fica
/// como estava.
#[test]
fn pairing_the_other_way_upgrades_to_both_and_keeps_live_connections() {
    let b = base();
    let s = open(b.path());
    let first = s
        .pair_labeled(&key(1), &verified("nPEER"), None, Access::Outgoing)
        .unwrap();
    let live = admit_in(&s, &key(1), "nPEER", Direction::Out).unwrap();

    let again = s
        .pair_labeled(&key(1), &verified("nPEER"), None, Access::Outgoing)
        .unwrap();
    assert_eq!(again.access, Access::Outgoing);

    let d = s
        .pair_labeled(
            &key(1),
            &verified("nPEER"),
            Some("studio".into()),
            Access::Incoming,
        )
        .unwrap();
    assert_eq!(d.access, Access::Both);
    assert_eq!(d.created_at, first.created_at);
    assert_eq!(d.label.as_deref(), Some("studio"), "o nome novo vale");
    assert!(!live.revoked(), "a conexão de saída segue");
    assert_eq!(s.list(), vec![d.clone()]);
    for dir in [Direction::In, Direction::Out] {
        assert!(s.authorize(&key(1), &verified("nPEER"), dir));
    }
    // E fica no disco.
    drop(live);
    drop(s);
    assert_eq!(open(b.path()).list()[0].access, Access::Both);
}

/// Outro aparelho no mesmo nó (chave nova) ou o mesmo depois do logout
/// (`needs_repair`) não soma: vale só a direção do pareamento novo.
#[test]
fn a_replaced_or_stale_pairing_does_not_carry_its_access() {
    let b = base();
    let s = open(b.path());
    s.pair_labeled(&key(1), &verified("nPEER"), None, Access::Incoming)
        .unwrap();
    let (live, reader) = live_conn(&s, &key(1), "nPEER");
    let d = s
        .pair_labeled(&key(3), &verified("nPEER"), None, Access::Outgoing)
        .unwrap();
    assert_eq!(d.access, Access::Outgoing);
    assert_eq!(reader.join().unwrap(), 0);
    assert!(live.revoked(), "a conexão do substituído cai");
    assert_eq!(s.list().len(), 1);
    assert!(!s.authorize(&key(3), &verified("nPEER"), Direction::In));

    s.logout().unwrap();
    let d = s
        .pair_labeled(&key(3), &verified("nPEER"), None, Access::Incoming)
        .unwrap();
    assert_eq!(d.access, Access::Incoming, "o de antes do logout não soma");
    assert!(!s.authorize(&key(3), &verified("nPEER"), Direction::Out));
}

/// Pareamentos de antes da mão única (versão 2, sem `access`) se leem como
/// `Both`: ninguém perde o acesso que tinha ao atualizar. E a lista segue
/// gravada como a versão 2, igual, enquanto ninguém for de mão única.
#[test]
fn old_pairings_migrate_as_both_ways_and_stay_in_the_old_format() {
    let b = base();
    let p = open(b.path());
    p.pair(&key(1), &verified("nPEER")).unwrap();
    drop(p);
    let v2 = std::fs::read_to_string(file(b.path())).unwrap();
    assert!(v2.contains("\"version\": 2"), "{v2}");
    assert!(!v2.contains("access"), "{v2}");

    // O arquivo da 2.1, tal como ela grava (sintético).
    let legacy = format!(
        r#"{{
  "version": 2,
  "node": "nSELF",
  "devices": [
    {{
      "device_pubkey": "{}",
      "stable_node_id": "nPEER",
      "login": "dono@example.com",
      "name": "tyba-abc123",
      "created_at": 1700000000,
      "last_used_at": null,
      "needs_repair": false
    }}
  ]
}}"#,
        key(7).to_hex()
    );
    std::fs::write(file(b.path()), &legacy).unwrap();
    let p = open(b.path());
    assert_eq!(p.list()[0].access, Access::Both);
    for dir in [Direction::In, Direction::Out] {
        assert!(p.authorize(&key(7), &verified("nPEER"), dir));
    }
    // Uma gravação qualquer (o "último uso") não muda o formato.
    drop(admit_in(&p, &key(7), "nPEER", Direction::In).unwrap());
    drop(p);
    let after = std::fs::read_to_string(file(b.path())).unwrap();
    assert!(after.contains("\"version\": 2"), "{after}");
    assert!(!after.contains("access"), "{after}");
}

/// Ida e volta pelo disco das três direções, e o formato: `access` só fora
/// de `Both`, versão 3 só com alguém de mão única, e volta à 2 quando o
/// último de mão única sai.
#[test]
fn access_round_trips_and_the_version_follows_it() {
    let b = base();
    let s = open(b.path());
    s.pair_labeled(&key(1), &verified("nOUT"), None, Access::Outgoing)
        .unwrap();
    s.pair_labeled(&key(2), &verified("nIN"), None, Access::Incoming)
        .unwrap();
    s.pair_labeled(&key(3), &verified("nBOTH"), None, Access::Both)
        .unwrap();
    let list = s.list();
    drop(s);
    let text = std::fs::read_to_string(file(b.path())).unwrap();
    assert!(text.contains("\"version\": 3"), "{text}");
    assert!(text.contains("\"access\": \"outgoing\""), "{text}");
    assert!(text.contains("\"access\": \"incoming\""), "{text}");
    assert!(
        !text.contains("\"both\""),
        "Both não vai ao arquivo: {text}"
    );
    let s = open(b.path());
    assert_eq!(s.list(), list);
    let got: Vec<Access> = s.list().iter().map(|d| d.access).collect();
    assert_eq!(got, vec![Access::Outgoing, Access::Incoming, Access::Both]);

    s.revoke(&key(1)).unwrap();
    s.revoke(&key(2)).unwrap();
    let text = std::fs::read_to_string(file(b.path())).unwrap();
    assert!(text.contains("\"version\": 2"), "{text}");
    assert!(!text.contains("access"), "{text}");
}

/// Uma direção desconhecida não se lê (nem vira `Both`): a lista falha
/// fechada como qualquer arquivo estragado.
#[test]
fn an_unknown_access_value_is_refused() {
    let b = base();
    let s = open(b.path());
    s.pair_labeled(&key(1), &verified("nPEER"), None, Access::Outgoing)
        .unwrap();
    drop(s);
    let text = std::fs::read_to_string(file(b.path())).unwrap();
    for bad in ["\"everyone\"", "null", "1", "\"Both\""] {
        let broken = text.replace("\"outgoing\"", bad);
        std::fs::write(file(b.path()), &broken).unwrap();
        assert_eq!(
            Pairings::open(true, b.path()).err(),
            Some("pairings_corrupt".into()),
            "{bad}"
        );
    }
}

/// O que a 2.1 faz com o arquivo de agora: o `Device` e o `FileFormat` dela
/// (cópia fiel do formato: `deny_unknown_fields`, versões 1 e 2). Toda
/// `Both` → lê igual; com alguém de mão única → recusa a lista inteira
/// (falha fechada), nunca a lê como "os dois sentidos".
#[test]
fn the_previous_release_reads_both_ways_and_refuses_one_way() {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct OldDevice {
        device_pubkey: String,
        stable_node_id: String,
        login: String,
        name: Option<String>,
        #[serde(default)]
        label: Option<String>,
        created_at: i64,
        last_used_at: Option<i64>,
        needs_repair: bool,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct OldFormat {
        version: u32,
        #[serde(default)]
        node: Option<String>,
        devices: Vec<OldDevice>,
    }
    let old_reads = |bytes: &[u8]| -> bool {
        serde_json::from_slice::<OldFormat>(bytes).is_ok_and(|f| (1..=2).contains(&f.version))
    };

    let b = base();
    let s = open(b.path());
    s.bind_node("nSELF").unwrap();
    s.pair(&key(1), &verified("nPEER")).unwrap();
    s.pair_labeled(
        &key(2),
        &verified("nOTHER"),
        Some("studio".into()),
        Access::Both,
    )
    .unwrap();
    assert!(old_reads(&std::fs::read(file(b.path())).unwrap()));

    s.pair_labeled(&key(3), &verified("nONE"), None, Access::Incoming)
        .unwrap();
    assert!(!old_reads(&std::fs::read(file(b.path())).unwrap()));

    // Somado para `Both`, a 2.1 volta a ler.
    s.pair_labeled(&key(3), &verified("nONE"), None, Access::Outgoing)
        .unwrap();
    assert!(old_reads(&std::fs::read(file(b.path())).unwrap()));
}
