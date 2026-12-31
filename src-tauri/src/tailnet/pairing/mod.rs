//! Tailscale embutido, bloco T4: os aparelhos pareados, a autorização do IK e
//! a revogação. O fluxo do pareamento (janela, XX, SAS, confirmação dos dois
//! lados) fica em [`flow`]. Sem tela (T7) e sem rede (o T5 liga ao `accept`).
//!
//! ## Quem pode chegar ao handshake ([`check_peer`])
//! Antes de qualquer byte do Noise, o WhoIs da conexão: recusa nó com tag
//! (não tem pessoa), nó compartilhado de outro tailnet e usuário que não é o
//! dono deste nó (`user_id` **e** login iguais aos do `status`). Só a decisão
//! do dono de 2026-12-10: aparelhos da conta da própria pessoa.
//!
//! ## O que fica gravado
//! `<base>/tailnet/pairing/devices.json`, `0600`, numa pasta `0700` conferida
//! como a do nó (`statedir`: `openat` com `O_NOFOLLOW` componente a
//! componente, dono e modo). Só metadado: a chave **pública** do aparelho, o
//! `StableNodeID` e o login fixados no pareamento, o nome mostrado (texto não
//! confiável, `clean_label`) e as datas. Escrita atômica (temporário `O_EXCL`,
//! `fsync`, `renameat` e `fsync` da pasta). Um arquivo que não passa na
//! leitura (corrompido, versão desconhecida, modo/dono errado, link) é erro
//! claro e **nunca** é sobrescrito: [`Pairings::open`] falha e nada grava.
//! A saída (a T7 oferece depois de um `pairings_*`) é [`Pairings::reset`]:
//! põe o arquivo de lado como `devices.json.bad-<ts>-<id>` e começa vazio —
//! sem pareamentos é falhar fechado; os aparelhos pareiam de novo.
//! Tetos iguais na leitura e na escrita: [`MAX_FILE`] bytes e
//! [`MAX_DEVICES`] aparelhos; a gravação recusa antes de escrever, e
//! [`Pairings::pair`] recusa o aparelho que a leitura recusaria.
//! Uma instância por pasta: `flock` exclusivo em [`LOCK_FILE`] enquanto o
//! [`Pairings`] vive (a segunda recebe `busy`); uma conexão viva ([`Live`])
//! não segura a trava.
//!
//! ## Mão única ([`Access`], dono, 2026-12-22)
//! O pareamento tem direção: só quem **pediu** (o lado que disca,
//! [`flow::initiate`]) abre sessão em quem **deixou** (o que abriu a janela,
//! [`flow::respond`]). Quem pediu grava o outro com [`Access::Outgoing`];
//! quem deixou, com [`Access::Incoming`]. Um segundo pareamento no outro
//! sentido, com o mesmo aparelho (chave, nó e login iguais, sem
//! `needs_repair`), soma: [`Access::Both`]. A direção sai do papel **deste**
//! lado no pareamento, nunca do que o par diz; cada lado confere só a
//! própria lista: o portão (`In`) só aceita quem tem entrada, o cliente
//! (`Out`) só disca quem tem saída.
//!
//! No arquivo, `access` só aparece fora de `Both`, e só então a versão é a
//! [`FORMAT_VERSION`] (3): uma lista toda `Both` (inclusive a dos pareamentos
//! anteriores à mão única, que se leem como `Both`, para ninguém perder o
//! acesso que já tinha) segue gravada como a versão 2, que a 2.1 lê igual. A
//! 2.1 que lê a versão 3 recusa a lista (`pairings_corrupt`, pelo campo
//! desconhecido): falha fechada, nunca alarga um pareamento de mão única.
//!
//! ## Autorização e uso
//! - [`Pairings::authorize`] é a consulta do `authorize` do IK
//!   (`noise::accept`): pura, sem efeito colateral — roda **antes** da
//!   confirmação do IK, então nada de "último uso", "conectando" ou aviso.
//!   Bate chave do aparelho + `StableNodeID` + login com um pareamento válido
//!   que dá acesso na direção pedida.
//! - [`Pairings::admit`] o T5 chama só depois de `accept` voltar `Ok`: confere
//!   de novo (sob a mesma trava da revogação, então uma revogação entre o
//!   `authorize` e o `admit` não deixa a conexão passar), aplica o teto de
//!   conexões vivas do aparelho, registra a conexão viva com o seu fechador e
//!   anota o "último uso". O "último uso" vai ao disco no máximo a cada
//!   [`LAST_USED_EVERY`] por aparelho: o cliente abre uma conexão por PTY, e
//!   gravar a cada uma, sob a trava da revogação, a seguraria a cada aba.
//!
//! ## Revogação e logout
//! - [`Pairings::revoke`] tira o pareamento e chama, na hora, o fechador de
//!   toda conexão viva daquele aparelho (o T5 passa um `shutdown` do socket).
//!   Grava **antes** de mexer na memória: se a gravação falha, a lista não
//!   muda (o erro vai para a tela, e tentar de novo grava de verdade), mas as
//!   conexões do aparelho caem do mesmo jeito — derrubar é sempre seguro.
//! - [`Pairings::logout`] (decisão 8): o nó saiu do tailnet, e entrar de novo
//!   dá outro `StableNodeID`. Os aparelhos continuam na lista, marcados
//!   `needs_repair` (a tela mostra "parear de novo"), deixam de autorizar, e
//!   toda conexão viva cai. Gravação que falha como na revogação: nada muda
//!   na lista, as conexões caem. **Expiração da chave não chama nada:** o login
//!   renovado mantém o `StableNodeID` e o pareamento.
//! - [`Pairings::bind_node`] (decisão 8): o arquivo guarda o `StableNodeID`
//!   deste nó. Se o nó volta com outro (logout fora do app, nó removido no
//!   console e recriado), é como o logout: todos `needs_repair`, conexões
//!   caem. O portão (T5) só aceita depois de ligar o nó atual.
//!
//! Atrás da flag `[experimental] tailnet`: sem ela, [`Pairings::open`] recusa
//! sem tocar em disco.

pub mod flow;

use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use rustix::fs::{self as rfs, AtFlags, Mode, OFlags};
use serde::{Deserialize, Serialize};
use tyba_ptyd::protocol::clean_label;

use super::identity::PublicKey;
use super::noise::MAX_NODE_ID;
use super::state::{PeerInfo, SelfInfo};

/// Abaixo da base privada do app.
const DIR: [&str; 2] = ["tailnet", "pairing"];
pub const FILE: &str = "devices.json";
pub const LOCK_FILE: &str = "devices.lock";
/// Teto do arquivo, na leitura e na escrita: muito acima de qualquer lista real.
pub const MAX_FILE: u64 = 1 << 20;
/// Teto de aparelhos pareados, na leitura e na escrita.
pub const MAX_DEVICES: usize = 64;
/// Versão que se grava quando algum aparelho é de mão única. A 3 trouxe o
/// [`Device::access`]; a 2 (T7b) trouxe o [`Device::label`]; a 1 ainda se
/// lê (é a 2 sem nomes). Um app anterior que lê a 3 recusa a lista e não
/// sobrescreve nada.
const FORMAT_VERSION: u32 = 3;
/// Versão que se grava quando todos são [`Access::Both`]: sem `access` no
/// arquivo, a 2.1 lê a lista igual (ver "Mão única" no topo).
const BOTH_WAYS_VERSION: u32 = 2;
/// Versões que se leem.
const READ_VERSIONS: std::ops::RangeInclusive<u32> = 1..=FORMAT_VERSION;
/// Teto do nome de um aparelho, em `char` (o mesmo que a tela conta).
pub const LABEL_MAX: usize = 40;
/// Segundos entre duas gravações do "último uso" de um aparelho.
pub const LAST_USED_EVERY: i64 = 300;

// --- nome do aparelho --------------------------------------------------------

/// O nome que a pessoa dá a este aparelho ("Este aparelho", T7), e que o
/// outro lado recebe no pareamento (T7b): sem espaço nas pontas, até
/// [`LABEL_MAX`] `char`s, sem controle e sem formatação invisível (bidi,
/// largura zero), **menos** o ZWJ e os seletores de variação que montam
/// emoji (`⚙️`, `👩‍💻`, [`tyba_redact::composes`], como a S6a), e sem
/// pilha de marcas combinantes acima de [`tyba_redact::MAX_MARKS`]. Vazio = sem
/// nome. Fora disso → `bad_label` (nada é cortado nem trocado: o texto
/// inteiro passa ou não passa).
pub fn device_label(raw: &str) -> Result<Option<String>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let bad = |c: char| c.is_control() || (tyba_redact::invisible(c) && !tyba_redact::composes(c));
    if t.chars().count() > LABEL_MAX || t.chars().any(bad) || tyba_redact::stacked_marks(t) {
        return Err("bad_label".into());
    }
    Ok(Some(t.to_string()))
}

fn label_ok(l: &str) -> bool {
    device_label(l).ok().flatten().as_deref() == Some(l)
}

// --- WhoIs -------------------------------------------------------------------

/// Por que o par foi recusado antes do handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Este nó ainda não tem login/`StableNodeID` (não está `Running`).
    NotRunning,
    /// O par tem tag: é máquina de serviço, não aparelho de uma pessoa.
    Tagged,
    /// Nó compartilhado de outro tailnet.
    Shared,
    /// O WhoIs veio sem login ou com `StableNodeID` fora do formato.
    Incomplete,
    /// Outra pessoa (outro `user_id` ou outro login).
    OtherUser,
}

impl Refusal {
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::NotRunning => "not_running",
            Refusal::Tagged => "tagged",
            Refusal::Shared => "shared",
            Refusal::Incomplete => "incomplete",
            Refusal::OtherUser => "other_user",
        }
    }
}

/// O par que passou pela conferência do WhoIs. Só sai de [`check_peer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPeer {
    stable_node_id: String,
    login: String,
    name: Option<String>,
}

impl VerifiedPeer {
    pub fn stable_node_id(&self) -> &str {
        &self.stable_node_id
    }
    pub fn login(&self) -> &str {
        &self.login
    }
    /// O nome do nó, como o coordenador o deu (já limpo; enfeite).
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
}

/// O mesmo formato que o prólogo do Noise aceita.
fn node_id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_NODE_ID && id.bytes().all(|c| c.is_ascii_graphic())
}

/// Só aparelhos da conta dona deste nó: sem tag, não compartilhado, mesmo
/// `user_id` e mesmo login.
pub fn check_peer(me: &SelfInfo, peer: &PeerInfo) -> Result<VerifiedPeer, Refusal> {
    let my_login = me.login.as_deref().ok_or(Refusal::NotRunning)?;
    if me.user_id == 0 || !me.stable_node_id.as_deref().is_some_and(node_id_ok) {
        return Err(Refusal::NotRunning);
    }
    if peer.tagged || !peer.tags.is_empty() {
        return Err(Refusal::Tagged);
    }
    if peer.shared {
        return Err(Refusal::Shared);
    }
    let (Some(login), Some(node)) = (&peer.login, &peer.stable_node_id) else {
        return Err(Refusal::Incomplete);
    };
    if !node_id_ok(node) {
        return Err(Refusal::Incomplete);
    }
    if peer.user_id != me.user_id || login != my_login {
        return Err(Refusal::OtherUser);
    }
    Ok(VerifiedPeer {
        stable_node_id: node.clone(),
        login: login.clone(),
        name: peer.node_name.clone(),
    })
}

// --- registro ----------------------------------------------------------------

/// Para que lado um pareamento dá acesso, do ponto de vista deste aparelho.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// Este aparelho abre sessões nele (este pediu): "este acessa".
    Outgoing,
    /// Ele abre sessões neste (este deixou): "acessa este".
    Incoming,
    /// Pareados nos dois sentidos. É o que vale para os pareamentos de antes
    /// da mão única (sem `access` no arquivo).
    #[default]
    Both,
}

impl Access {
    pub fn is_both(&self) -> bool {
        *self == Access::Both
    }

    /// Se dá acesso a uma conexão nesta direção: `In` (o portão daqui a
    /// recebe) pede entrada; `Out` (o cliente daqui a abre) pede saída.
    pub fn allows(self, direction: Direction) -> bool {
        match direction {
            Direction::In => matches!(self, Access::Incoming | Access::Both),
            Direction::Out => matches!(self, Access::Outgoing | Access::Both),
        }
    }

    /// Os dois pareamentos somados.
    fn union(self, other: Access) -> Access {
        if self == other {
            self
        } else {
            Access::Both
        }
    }
}

/// Um aparelho pareado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    #[serde(with = "hex_key")]
    pub device_pubkey: PublicKey,
    pub stable_node_id: String,
    pub login: String,
    /// Texto não confiável (do coordenador), já limpo. É o nome do nó no
    /// tailnet: o cliente disca por ele.
    pub name: Option<String>,
    /// O nome que o dono deu ao aparelho lá, recebido no pareamento (T7b,
    /// escolha 4). Texto do par: passa por [`device_label`]. Só para mostrar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Segundos Unix.
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    /// Depois do logout deste nó: fica na lista, mas não autoriza.
    pub needs_repair: bool,
    /// Para que lado vale ([`Access`]). Fora do arquivo quando `Both`: o
    /// pareamento de antes da mão única se lê assim.
    #[serde(default, skip_serializing_if = "Access::is_both")]
    pub access: Access,
}

impl Device {
    fn valid(&self) -> bool {
        node_id_ok(&self.stable_node_id)
            && clean_label(Some(self.login.clone())).as_deref() == Some(self.login.as_str())
            && self
                .name
                .as_ref()
                .is_none_or(|n| clean_label(Some(n.clone())).as_deref() == Some(n.as_str()))
            && self.label.as_deref().is_none_or(label_ok)
            && self.created_at >= 0
            && self.last_used_at.is_none_or(|t| t >= 0)
    }

    /// O mesmo aparelho, ainda valendo (sem olhar a direção).
    fn same(&self, key: &PublicKey, peer: &VerifiedPeer) -> bool {
        !self.needs_repair
            && self.device_pubkey == *key
            && self.stable_node_id == peer.stable_node_id
            && self.login == peer.login
    }

    fn matches(&self, key: &PublicKey, peer: &VerifiedPeer, direction: Direction) -> bool {
        self.same(key, peer) && self.access.allows(direction)
    }
}

pub(crate) mod hex_key {
    use super::PublicKey;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(k: &PublicKey, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&k.to_hex())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<PublicKey, D::Error> {
        let s = String::deserialize(d)?;
        let bad = || serde::de::Error::custom("device_pubkey");
        if s.len() != 64 || !s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(bad());
        }
        let mut out = [0u8; 32];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| bad())?;
        }
        Ok(PublicKey(out))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileFormat {
    version: u32,
    /// O `StableNodeID` deste nó quando os pareamentos valiam (decisão 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    node: Option<String>,
    devices: Vec<Device>,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn me() -> u32 {
    // SAFETY: geteuid não tem pré-condição nem falha.
    unsafe { libc::geteuid() }
}

// --- armazenamento -----------------------------------------------------------

type Closer = Box<dyn Fn() + Send + Sync>;

/// De que lado uma conexão viva está: o portão deste aparelho a recebeu
/// (`In`) ou o cliente deste aparelho a abriu (`Out`). Os tetos e o "quem
/// está aqui" da T7 são por direção.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    In,
    Out,
}

struct LiveConn {
    id: u64,
    key: PublicKey,
    direction: Direction,
    revoked: Arc<AtomicBool>,
    close: Closer,
}

struct Inner {
    node: Option<String>,
    /// O "último uso" que está no disco, por aparelho (para [`LAST_USED_EVERY`]).
    saved_use: std::collections::HashMap<PublicKey, i64>,
    devices: Vec<Device>,
    live: Vec<LiveConn>,
    next_id: u64,
}

struct Shared {
    dir: OwnedFd,
    _lock: OwnedFd,
    inner: Mutex<Inner>,
}

impl Shared {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A lista de aparelhos pareados e o registro das conexões vivas.
#[derive(Clone)]
pub struct Pairings {
    shared: Arc<Shared>,
}

/// Uma conexão viva admitida. Solta (drop) ao fim da conexão. Não segura o
/// [`Shared`] (nem a trava): sem o [`Pairings`], não há de onde sair.
pub struct Live {
    id: u64,
    revoked: Arc<AtomicBool>,
    shared: Weak<Shared>,
}

impl Live {
    /// Se caiu por revogação ou logout (e não por rede).
    pub fn revoked(&self) -> bool {
        self.revoked.load(Ordering::SeqCst)
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            shared.inner().live.retain(|c| c.id != self.id);
        }
    }
}

/// Fecha fora da trava (o fechador pode fazer qualquer coisa).
fn close_all(conns: Vec<LiveConn>) {
    for c in conns {
        c.revoked.store(true, Ordering::SeqCst);
        (c.close)();
    }
}

/// Se o `pairings_*` diz que o **conteúdo** da lista é ruim (JSON
/// estragado, versão desconhecida): só aí "Recomeçar lista" vale. Erro de
/// I/O ou de dono/permissão (`pairings_file`) pode ser passageiro (EMFILE,
/// EIO) e não põe a lista de lado.
pub fn content_error(code: &str) -> bool {
    matches!(code, "pairings_corrupt" | "pairings_version")
}

impl Pairings {
    /// Abre (cria a pasta, se faltar) e lê a lista. Flag desligada →
    /// `disabled`, sem tocar em disco.
    pub fn open(enabled: bool, base: &Path) -> Result<Pairings, String> {
        if !enabled {
            return Err("disabled".into());
        }
        let dir = super::statedir::private_dir(base, &DIR)?;
        let lock = lock_waiting(&dir)?;
        let (node, devices) = load(&dir)?;
        Ok(Pairings::with(dir, lock, node, devices))
    }

    /// A saída de um arquivo que [`Pairings::open`] recusa (`pairings_*`):
    /// põe o arquivo de lado como `devices.json.bad-<ts>-<id>` (nada se
    /// apaga) e abre vazio. Sem pareamentos é falhar fechado: os aparelhos
    /// pareiam de novo. A T7 só oferece isto depois da falha, à mão.
    pub fn reset(enabled: bool, base: &Path) -> Result<Pairings, String> {
        if !enabled {
            return Err("disabled".into());
        }
        let dir = super::statedir::private_dir(base, &DIR)?;
        let lock = lock_waiting(&dir)?;
        let aside = format!(
            "{FILE}.bad-{}-{}",
            now(),
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        match rfs::renameat(&dir, FILE, &dir, aside.as_str()) {
            Ok(()) | Err(rustix::io::Errno::NOENT) => {}
            Err(_) => return Err("pairings_file".into()),
        }
        let _ = rfs::fsync(&dir);
        Ok(Pairings::with(dir, lock, None, Vec::new()))
    }

    fn with(dir: OwnedFd, lock: OwnedFd, node: Option<String>, devices: Vec<Device>) -> Pairings {
        let saved_use = devices
            .iter()
            .filter_map(|d| d.last_used_at.map(|t| (d.device_pubkey, t)))
            .collect();
        Pairings {
            shared: Arc::new(Shared {
                dir,
                _lock: lock,
                inner: Mutex::new(Inner {
                    node,
                    saved_use,
                    devices,
                    live: Vec::new(),
                    next_id: 0,
                }),
            }),
        }
    }

    pub fn list(&self) -> Vec<Device> {
        self.shared.inner().devices.clone()
    }

    /// O `StableNodeID` a que a lista está presa (o deste nó desde a
    /// primeira subida, até um logout). A tela usa para dizer "login
    /// expirado" (já houve nó) em vez de "entrar" (nunca houve).
    pub fn bound_node(&self) -> Option<String> {
        self.shared.inner().node.clone()
    }

    /// Para o `authorize` do IK: só consulta, sem efeito colateral. O
    /// portão pergunta com `In`, o cliente com `Out` ([`Access::allows`]).
    pub fn authorize(&self, key: &PublicKey, peer: &VerifiedPeer, direction: Direction) -> bool {
        self.shared
            .inner()
            .devices
            .iter()
            .any(|d| d.matches(key, peer, direction))
    }

    /// Depois de `accept` `Ok`: confere de novo (direção inclusive), recusa acima de `max_live`
    /// conexões vivas do aparelho **na mesma direção** (`too_many`: as que
    /// este aparelho abriu para ele não ocupam as vagas das que ele abre
    /// aqui, e vice-versa), registra a conexão viva com o
    /// fechador (chamado na revogação) e anota o "último uso". O "último uso"
    /// é metadado: vai ao disco no máximo a cada [`LAST_USED_EVERY`]; se a
    /// gravação falha, a conexão segue e a data fica só na memória até a
    /// próxima gravação.
    pub fn admit(
        &self,
        key: &PublicKey,
        peer: &VerifiedPeer,
        direction: Direction,
        max_live: usize,
        close: impl Fn() + Send + Sync + 'static,
    ) -> Result<Live, String> {
        let mut inner = self.shared.inner();
        let Some(i) = inner
            .devices
            .iter()
            .position(|d| d.matches(key, peer, direction))
        else {
            return Err("unauthorized".into());
        };
        let same = |c: &&LiveConn| c.key == *key && c.direction == direction;
        if inner.live.iter().filter(same).count() >= max_live {
            return Err("too_many".into());
        }
        let t = now();
        inner.devices[i].last_used_at = Some(t);
        let stale = inner
            .saved_use
            .get(key)
            .is_none_or(|s| t.saturating_sub(*s) >= LAST_USED_EVERY);
        if stale && save(&self.shared.dir, inner.node.as_deref(), &inner.devices).is_ok() {
            inner.saved_use.insert(*key, t);
        }
        let id = inner.next_id;
        inner.next_id += 1;
        let revoked = Arc::new(AtomicBool::new(false));
        inner.live.push(LiveConn {
            id,
            key: *key,
            direction,
            revoked: revoked.clone(),
            close: Box::new(close),
        });
        Ok(Live {
            id,
            revoked,
            shared: Arc::downgrade(&self.shared),
        })
    }

    /// Liga a lista ao `StableNodeID` deste nó (decisão 8). O primeiro fica
    /// gravado; outro depois dele é um nó novo: todos passam a
    /// `needs_repair`, toda conexão viva cai e `Ok(true)` diz que houve troca.
    /// Gravação que falha: a lista não muda (e o portão não aceita), mas na
    /// troca as conexões caem do mesmo jeito.
    pub fn bind_node(&self, node: &str) -> Result<bool, String> {
        if !node_id_ok(node) {
            return Err("node_invalid".into());
        }
        let mut inner = self.shared.inner();
        match inner.node.as_deref() {
            Some(n) if n == node => return Ok(false),
            None => {
                save(&self.shared.dir, Some(node), &inner.devices)?;
                inner.node = Some(node.to_string());
                return Ok(false);
            }
            Some(_) => {}
        }
        let mut next = inner.devices.clone();
        for d in &mut next {
            d.needs_repair = true;
        }
        let saved = save(&self.shared.dir, Some(node), &next);
        if saved.is_ok() {
            inner.devices = next;
            inner.node = Some(node.to_string());
        }
        let conns = take_live(&mut inner, |_| true);
        drop(inner);
        close_all(conns);
        saved.map(|()| true)
    }

    /// Atalho dos testes: um pareamento nos dois sentidos, sem nome.
    #[cfg(test)]
    pub fn pair(&self, key: &PublicKey, peer: &VerifiedPeer) -> Result<Device, String> {
        self.pair_labeled(key, peer, None, Access::Both)
    }

    /// Grava o pareamento confirmado dos dois lados, com o nome que o par
    /// mandou (T7b) e a direção que o papel **deste** lado dá (`Outgoing` em
    /// quem pediu, `Incoming` em quem deixou). Se o mesmo aparelho (chave,
    /// nó e login, sem `needs_repair`) já estava pareado, soma as direções
    /// e mantém as conexões vivas e as datas (o acesso só cresce). Senão,
    /// substitui o que houver com a mesma chave ou o mesmo `StableNodeID`
    /// (pareamento refeito: vale só a direção nova) e derruba as conexões
    /// vivas do que foi substituído. Aparelho que a leitura recusaria →
    /// `pairing_invalid`. Falha ao gravar → nada muda.
    pub fn pair_labeled(
        &self,
        key: &PublicKey,
        peer: &VerifiedPeer,
        label: Option<String>,
        access: Access,
    ) -> Result<Device, String> {
        let mut device = Device {
            device_pubkey: *key,
            stable_node_id: peer.stable_node_id.clone(),
            login: peer.login.clone(),
            name: peer.name.clone(),
            label,
            created_at: now(),
            last_used_at: None,
            needs_repair: false,
            access,
        };
        if !device.valid() {
            return Err("pairing_invalid".into());
        }
        let mut inner = self.shared.inner();
        let replaced =
            |d: &Device| d.device_pubkey == *key || d.stable_node_id == device.stable_node_id;
        // O mesmo aparelho, pareado de novo (no outro sentido, ou no mesmo):
        // a direção soma, e nada do que já estava de pé cai.
        if let Some(prev) = inner.devices.iter().find(|d| d.same(key, peer)) {
            device.access = prev.access.union(access);
            device.created_at = prev.created_at;
            device.last_used_at = prev.last_used_at;
        }
        // As conexões vivas do mesmo aparelho seguem: cada uma já passou na
        // direção dela, e a soma não tira nenhuma.
        let old: Vec<PublicKey> = inner
            .devices
            .iter()
            .filter(|d| replaced(d) && !d.same(key, peer))
            .map(|d| d.device_pubkey)
            .collect();
        let mut next: Vec<Device> = inner
            .devices
            .iter()
            .filter(|d| !replaced(d))
            .cloned()
            .collect();
        next.push(device.clone());
        save(&self.shared.dir, inner.node.as_deref(), &next)?;
        inner.devices = next;
        let drop_conns = take_live(&mut inner, |c| old.contains(&c.key));
        drop(inner);
        close_all(drop_conns);
        Ok(device)
    }

    /// Tira o pareamento e derruba na hora as conexões vivas daquele aparelho.
    /// `Ok(false)` se não havia. Grava antes de mexer na memória: se a
    /// gravação falha, a lista fica como estava e o erro volta para a tela
    /// (tentar de novo grava de verdade), mas as conexões caem mesmo assim.
    pub fn revoke(&self, key: &PublicKey) -> Result<bool, String> {
        let mut inner = self.shared.inner();
        let next: Vec<Device> = inner
            .devices
            .iter()
            .filter(|d| d.device_pubkey != *key)
            .cloned()
            .collect();
        let found = next.len() != inner.devices.len();
        let saved = if found {
            save(&self.shared.dir, inner.node.as_deref(), &next)
        } else {
            Ok(())
        };
        if saved.is_ok() {
            inner.devices = next;
        }
        let conns = take_live(&mut inner, |c| c.key == *key);
        drop(inner);
        close_all(conns);
        saved.map(|()| found)
    }

    /// Logout do nó (decisão 8): todos passam a `needs_repair` e toda conexão
    /// viva cai. A lista se solta do `StableNodeID` (T7): o nó saiu, e o
    /// próximo é outro — que já encontra todos em `needs_repair`. Gravação
    /// que falha como em [`Pairings::revoke`]: a lista não muda (segue presa
    /// ao nó, e o nó novo a marca no [`Pairings::bind_node`]), as conexões
    /// caem.
    pub fn logout(&self) -> Result<(), String> {
        let mut inner = self.shared.inner();
        let mut next = inner.devices.clone();
        for d in &mut next {
            d.needs_repair = true;
        }
        let saved = save(&self.shared.dir, None, &next);
        if saved.is_ok() {
            inner.devices = next;
            inner.node = None;
        }
        let conns = take_live(&mut inner, |_| true);
        drop(inner);
        close_all(conns);
        saved
    }

    /// Derruba as conexões vivas daquele aparelho numa direção, sem mexer
    /// no pareamento ("Derrubar" da T7, pelo portão).
    pub fn disconnect(&self, key: &PublicKey, direction: Direction) {
        let conns = take_live(&mut self.shared.inner(), |c| {
            c.key == *key && c.direction == direction
        });
        close_all(conns);
    }

    /// Marca as conexões vivas daquele aparelho como revogadas sem chamar o
    /// fechador: o que a ponte faz só com a marca, sem contar com o socket.
    #[cfg(test)]
    pub(crate) fn mark_live_revoked(&self, key: &PublicKey) {
        for c in self.shared.inner().live.iter().filter(|c| c.key == *key) {
            c.revoked.store(true, Ordering::SeqCst);
        }
    }

    /// Quantas conexões vivas daquele aparelho **neste portão** (`In`: o
    /// "quem está aqui" da T7). As que este aparelho abriu para ele não
    /// contam.
    pub fn live_count(&self, key: &PublicKey) -> usize {
        self.shared
            .inner()
            .live
            .iter()
            .filter(|c| c.key == *key && c.direction == Direction::In)
            .count()
    }
}

/// Quanto [`Pairings::open`]/[`Pairings::reset`] esperam a trava ocupada
/// ([`super::statedir::lock_file_waiting`]).
pub const BUSY_WAIT: std::time::Duration = super::statedir::BUSY_WAIT;

fn lock_waiting(dir: &OwnedFd) -> Result<OwnedFd, String> {
    super::statedir::lock_file_waiting(dir, LOCK_FILE)
}

fn take_live(inner: &mut Inner, pick: impl Fn(&LiveConn) -> bool) -> Vec<LiveConn> {
    let (out, keep) = std::mem::take(&mut inner.live).into_iter().partition(pick);
    inner.live = keep;
    out
}

/// Lê a lista. Sem arquivo → vazia. Qualquer outra coisa fora do esperado é
/// erro, e o arquivo fica como está.
fn load(dir: &OwnedFd) -> Result<(Option<String>, Vec<Device>), String> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match rfs::openat(dir, FILE, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok((None, Vec::new())),
        // ELOOP: o arquivo é um link.
        Err(_) => return Err("pairings_file".into()),
    };
    let st = rfs::fstat(&fd).map_err(|_| "pairings_file".to_string())?;
    #[allow(clippy::unnecessary_cast)]
    let regular = (st.st_mode as u32) & (libc::S_IFMT as u32) == libc::S_IFREG as u32;
    if !regular || st.st_uid != me() || (st.st_mode as u32) & 0o7777 != 0o600 {
        return Err("pairings_file".into());
    }
    if st.st_size as u64 > MAX_FILE {
        return Err("pairings_corrupt".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::from(fd)
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "pairings_file".to_string())?;
    let mut parsed: FileFormat =
        serde_json::from_slice(&bytes).map_err(|_| "pairings_corrupt".to_string())?;
    // O nome que o dono de lá deu é só para mostrar, e a regra dele aperta
    // entre versões (gate do T8b: tags, marcas empilhadas): o que não passa
    // mais sai na leitura (a tela cai para o nome do nó) em vez de derrubar
    // a lista inteira. O `name` e o `login` seguem conferidos: o cliente
    // disca pelo `name` e o `authorize` confere o `login`.
    for d in &mut parsed.devices {
        if d.label.as_deref().is_some_and(|l| !label_ok(l)) {
            d.label = None;
        }
    }
    if !READ_VERSIONS.contains(&parsed.version) {
        return Err("pairings_version".into());
    }
    if parsed.devices.len() > MAX_DEVICES {
        return Err("pairings_corrupt".into());
    }
    let mut keys = std::collections::HashSet::new();
    let mut nodes = std::collections::HashSet::new();
    for d in &parsed.devices {
        if !d.valid() || !keys.insert(d.device_pubkey) || !nodes.insert(d.stable_node_id.clone()) {
            return Err("pairings_corrupt".into());
        }
    }
    if parsed.node.as_deref().is_some_and(|n| !node_id_ok(n)) {
        return Err("pairings_corrupt".into());
    }
    Ok((parsed.node, parsed.devices))
}

/// Escrita atômica: temporário único (`O_EXCL`, `0600`, `fsync`) e
/// `renameat` por cima do final, depois `fsync` da pasta. Recusa, antes de
/// escrever, o que a leitura recusaria por tamanho (`pairings_full`).
fn save(dir: &OwnedFd, node: Option<&str>, devices: &[Device]) -> Result<(), String> {
    if devices.len() > MAX_DEVICES {
        return Err("pairings_full".into());
    }
    // Toda `Both`: sem `access` no arquivo, e na versão que a 2.1 lê.
    let version = if devices.iter().all(|d| d.access.is_both()) {
        BOTH_WAYS_VERSION
    } else {
        FORMAT_VERSION
    };
    let body = serde_json::to_vec_pretty(&FileFormat {
        version,
        node: node.map(str::to_string),
        devices: devices.to_vec(),
    })
    .map_err(|_| "pairings_file".to_string())?;
    if body.len() as u64 > MAX_FILE {
        return Err("pairings_full".into());
    }
    let tmp = format!(
        ".{FILE}.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rfs::openat(dir, tmp.as_str(), flags, Mode::from_raw_mode(0o600))
        .map_err(|_| "pairings_file".to_string())?;
    let result = (|| {
        // O umask pode tirar bits; o modo final é exatamente 0600.
        rfs::fchmod(&fd, Mode::from_raw_mode(0o600)).map_err(|_| ())?;
        let mut f = std::fs::File::from(fd);
        f.write_all(&body).map_err(|_| ())?;
        f.sync_all().map_err(|_| ())?;
        rfs::renameat(dir, tmp.as_str(), dir, FILE).map_err(|_| ())
    })();
    if result.is_err() {
        let _ = rfs::unlinkat(dir, tmp.as_str(), AtFlags::empty());
        return Err("pairings_file".into());
    }
    let _ = rfs::fsync(dir);
    Ok(())
}

#[cfg(test)]
mod tests;
