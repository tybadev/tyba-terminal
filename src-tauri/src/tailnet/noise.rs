//! Tailscale embutido, bloco T3: o canal Noise por cima da conexão do tailnet.
//!
//! Código puro, sem rede: roda sobre qualquer `Read + Write` (o fd que o T2
//! recebe do auxiliar). Quem liga é o T4 (pareamento) e o T5 (portão), atrás
//! da flag `[experimental] tailnet`.
//!
//! ## Padrões
//! - **Pareamento:** `Noise_XX_25519_ChaChaPoly_BLAKE2s` ([`pair_initiate`] /
//!   [`pair_respond`]). Ninguém conhece a chave do outro; os dois saem com a
//!   chave estática do par e o [`Sas`] para a pessoa comparar.
//! - **Reconexão:** `Noise_IK_25519_ChaChaPoly_BLAKE2s` ([`connect`] /
//!   [`accept`]). Quem disca já tem a chave do outro fixada; quem atende
//!   confere a chave de quem discou contra a fixada **antes** de responder, e
//!   só aceita depois da confirmação (a 1ª mensagem do transporte, vazia):
//!   sem ela, a 1ª mensagem repetida por quem a gravou, ou forjada por quem
//!   roubou a chave deste lado (KCI), bastaria.
//!
//! ## Prólogo
//! Os dois lados misturam no hash do handshake ([`Binding`]):
//! `"TYBA-tailnet-noise\0" ‖ versão (1 byte) ‖ len16 ‖ StableNodeID de quem
//! inicia ‖ len16 ‖ StableNodeID de quem responde`. Cada lado preenche com o
//! próprio `StableNodeID` (do `status`) e o do par (do WhoIs da conexão). Se o
//! coordenador entrega a conexão a outro nó, ou se um lado está numa versão
//! diferente do protocolo, os prólogos diferem e o handshake falha. O nome do
//! padrão já entra no hash pelo próprio Noise.
//!
//! ## SAS e o compromisso
//! O XX sozinho deixa um intermediário ativo escolher o que manda depois de ver
//! o do outro e **moer** o código: com 6 dígitos, 10⁶ tentativas offline
//! (segundos) acham uma colisão entre as duas pernas. Por isso o iniciador se
//! compromete na 1ª mensagem com `SHA-256(tag ‖ s_iniciador ‖ n)` (n: 32 bytes
//! aleatórios) e revela `n` na 3ª; o respondedor confere a chave estática
//! recebida e o `n` contra o compromisso. Assim, em cada perna, quem fala por
//! último já está preso ao que vai mandar, e quem fala antes não conhece o
//! aleatório do outro: o código de cada perna é imprevisível para o
//! intermediário até ele já estar preso ao que mandou. É o mesmo argumento da
//! comparação numérica do Bluetooth. 6 dígitos (~20 bits) porque é o que a
//! pessoa compara de verdade; mais que isso ninguém lê.
//!
//! **O limite de 10⁻⁶ vale por janela de pareamento, e só se a janela aceita
//! um único handshake.** O intermediário no papel de iniciador diante do
//! respondedor B já sabe o SAS da perna com B depois da msg 2 (tem tudo o que
//! entra no hash) e pode abortar antes da msg 3: B não chega a mostrar nada.
//! Se a janela de B aceitasse k handshakes, ele repetiria até achar um SAS
//! igual ao da perna com A, com chance k×10⁻⁶, sem que ninguém visse as
//! tentativas. Por isso a regra que o T4 cumpre, imposta pelo tipo
//! [`PairingWindow`]: **a primeira msg 1 recebida fecha a janela, dê certo ou
//! não, e toda falha aparece na tela** (a pessoa abre outra janela à mão, e
//! cada janela é uma tentativa que ela vê). A janela não pode ser só por nó
//! (o intermediário troca de nó) nem só por tempo (cabem milhares de
//! tentativas em segundos): é de uso único.
//!
//! `SAS = SHA-256("TYBA-tailnet-sas/1" ‖ h)` → 8 primeiros bytes como u64
//! big-endian `mod 10⁶` (viés de 2⁻⁴⁴, desprezível).
//!
//! ## Transporte
//! Cada mensagem Noise vai num quadro `len16 big-endian ‖ texto cifrado`, até
//! 65535 bytes (o máximo do Noise; 65519 de texto claro). Os handshakes usam o
//! mesmo quadro com teto de [`MAX_HANDSHAKE`]. Payload de handshake tem tamanho
//! exato: qualquer outro é recusado.
//! - **Nonce:** o contador implícito do Noise, um por direção. Reordenar,
//!   repetir ou adulterar um quadro faz a decifragem falhar.
//! - **Erro é fatal:** qualquer falha (E/S, quadro, decifragem, nonce esgotado)
//!   marca o canal quebrado nas duas metades e solta o stream daquela metade
//!   (fecha o fd). Nada é tentado de novo sobre o mesmo estado.
//! - **Rekey:** `REKEY` do Noise (§11.3) a cada [`REKEY_EVERY`] mensagens em
//!   cada direção, decidido pelo contador (os dois lados contam igual, porque a
//!   ordem é estrita; nenhuma mensagem de controle). O ChaChaPoly com nonce de
//!   64 bits não precisa de rekey por desgaste; o ganho é sigilo para trás
//!   dentro de uma conexão longa: a chave que vazar da memória não abre o que
//!   passou antes do último rekey. Cada conexão nova já tem chaves novas
//!   (efêmeras do IK). Custo: um bloco de ChaCha20 a cada 65536 mensagens.
//! - **Prazo:** o handshake não tem prazo próprio; quem chama põe timeout de
//!   leitura no socket (o T5, com teto de tempo por tentativa).
//!
//! Para uso em duas threads, [`Transport::split`] dá uma metade que lê e uma
//! que escreve; o estado de cifra fica atrás de um `Mutex` segurado só durante
//! a cifra, nunca durante a E/S.

use std::fmt;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use sha2::{Digest, Sha256};
use snow::params::NoiseParams;
use snow::{HandshakeState, TransportState};
use zeroize::Zeroizing;

use super::identity::{DeviceKey, PublicKey, KEY_LEN};

pub const PATTERN_XX: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
pub const PATTERN_IK: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
/// Versão do protocolo TYBA sobre o Noise; entra no prólogo.
pub const PROTOCOL_VERSION: u8 = 1;
/// O maior quadro do Noise (texto cifrado com a etiqueta).
pub const MAX_MESSAGE: usize = 65535;
pub const TAG_LEN: usize = 16;
/// O maior texto claro numa mensagem.
pub const MAX_PLAINTEXT: usize = MAX_MESSAGE - TAG_LEN;
/// Teto dos quadros de handshake (o maior é 96 bytes): um par não pareado não
/// faz o lado que atende alocar 64 KiB.
pub const MAX_HANDSHAKE: usize = 256;
/// Mensagens entre dois rekeys, por direção.
pub const REKEY_EVERY: u64 = 1 << 16;
/// Teto do `StableNodeID` no prólogo.
pub const MAX_NODE_ID: usize = 255;

const PROLOGUE_TAG: &[u8] = b"TYBA-tailnet-noise\0";
const COMMIT_TAG: &[u8] = b"TYBA-tailnet-pair-commit/1\0";
const SAS_TAG: &[u8] = b"TYBA-tailnet-sas/1\0";
const NONCE_LEN: usize = 32;

pub(super) fn params_xx() -> NoiseParams {
    PATTERN_XX.parse().expect("padrão XX válido")
}

fn params_ik() -> NoiseParams {
    PATTERN_IK.parse().expect("padrão IK válido")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Erro de E/S (inclui timeout do socket).
    Io(io::ErrorKind),
    /// EOF limpo, entre quadros.
    Closed,
    /// EOF no meio de um quadro.
    Truncated,
    /// Quadro fora do formato (vazio, curto, grande demais, payload de
    /// handshake com tamanho errado).
    BadFrame,
    /// Texto claro acima de [`MAX_PLAINTEXT`]; nada foi enviado, o canal segue.
    TooLarge,
    /// Etiqueta não confere: adulterado, reordenado, repetido ou chave errada.
    Decrypt,
    /// Falha do Noise no handshake (chave inválida, estado).
    Handshake,
    /// `StableNodeID` vazio, grande ou com caractere fora do ASCII visível.
    BadBinding,
    /// O pareamento não bate com o compromisso da 1ª mensagem.
    Commitment,
    /// A chave de quem discou não é a fixada.
    Unauthorized,
    /// A janela de pareamento já recebeu a sua msg 1 (ver [`PairingWindow`]).
    WindowClosed,
    /// O canal já quebrou antes.
    Broken,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Error::Io(_) => "io",
            Error::Closed => "closed",
            Error::Truncated => "truncated",
            Error::BadFrame => "bad_frame",
            Error::TooLarge => "too_large",
            Error::Decrypt => "decrypt",
            Error::Handshake => "handshake",
            Error::BadBinding => "bad_binding",
            Error::Commitment => "commitment",
            Error::Unauthorized => "unauthorized",
            Error::WindowClosed => "window_closed",
            Error::Broken => "broken",
        };
        f.write_str(s)
    }
}

impl std::error::Error for Error {}

fn noise_err(e: snow::Error) -> Error {
    match e {
        snow::Error::Decrypt => Error::Decrypt,
        _ => Error::Handshake,
    }
}

/// Os `StableNodeID`s amarrados no prólogo, pelos papéis do handshake.
#[derive(Debug, Clone, Copy)]
pub struct Binding<'a> {
    pub initiator: &'a str,
    pub responder: &'a str,
}

fn prologue(b: &Binding) -> Result<Vec<u8>, Error> {
    let mut out = PROLOGUE_TAG.to_vec();
    out.push(PROTOCOL_VERSION);
    for id in [b.initiator, b.responder] {
        let ok =
            !id.is_empty() && id.len() <= MAX_NODE_ID && id.bytes().all(|c| c.is_ascii_graphic());
        if !ok {
            return Err(Error::BadBinding);
        }
        out.extend_from_slice(&(id.len() as u16).to_be_bytes());
        out.extend_from_slice(id.as_bytes());
    }
    Ok(out)
}

/// O código de comparação do pareamento: 6 dígitos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sas(u32);

impl Sas {
    fn from_handshake_hash(h: &[u8]) -> Sas {
        let d = Sha256::new()
            .chain_update(SAS_TAG)
            .chain_update(h)
            .finalize();
        let n = u64::from_be_bytes(d[..8].try_into().expect("8 bytes"));
        Sas((n % 1_000_000) as u32)
    }

    pub fn value(&self) -> u32 {
        self.0
    }
}

/// `"123 456"`: dois grupos de três, mais fácil de comparar de olho.
impl fmt::Display for Sas {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:03} {:03}", self.0 / 1000, self.0 % 1000)
    }
}

fn commitment(initiator_static: &PublicKey, nonce: &[u8; NONCE_LEN]) -> [u8; 32] {
    Sha256::new()
        .chain_update(COMMIT_TAG)
        .chain_update(initiator_static.as_bytes())
        .chain_update(nonce)
        .finalize()
        .into()
}

fn random_nonce() -> Result<Zeroizing<[u8; NONCE_LEN]>, Error> {
    use snow::resolvers::{CryptoResolver, DefaultResolver};
    let mut rng = DefaultResolver.resolve_rng().ok_or(Error::Handshake)?;
    let mut n = Zeroizing::new([0u8; NONCE_LEN]);
    rng.try_fill_bytes(n.as_mut_slice())
        .map_err(|_| Error::Handshake)?;
    Ok(n)
}

// --- quadros -----------------------------------------------------------------

fn write_frame<W: Write>(w: &mut W, body: &[u8]) -> Result<(), Error> {
    debug_assert!(body.len() <= MAX_MESSAGE);
    let mut buf = Vec::with_capacity(2 + body.len());
    buf.extend_from_slice(&(body.len() as u16).to_be_bytes());
    buf.extend_from_slice(body);
    w.write_all(&buf).map_err(|e| Error::Io(e.kind()))?;
    w.flush().map_err(|e| Error::Io(e.kind()))
}

/// Lê até encher `buf`. `Ok(false)` só se o EOF veio antes do primeiro byte.
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<bool, Error> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) if got == 0 => return Ok(false),
            Ok(0) => return Err(Error::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Error::Io(e.kind())),
        }
    }
    Ok(true)
}

/// Um quadro de até `max` bytes, com pelo menos a etiqueta... ou o que o
/// handshake pede (a 1ª do XX e do IK começa com a efêmera, ≥ 32).
fn read_frame<R: Read>(r: &mut R, min: usize, max: usize) -> Result<Vec<u8>, Error> {
    let mut len = [0u8; 2];
    if !read_full(r, &mut len)? {
        return Err(Error::Closed);
    }
    let len = u16::from_be_bytes(len) as usize;
    if len < min || len > max {
        return Err(Error::BadFrame);
    }
    let mut body = vec![0u8; len];
    if !read_full(r, &mut body)? {
        return Err(Error::Truncated);
    }
    Ok(body)
}

// --- handshake ---------------------------------------------------------------

fn hs_send<S: Write>(hs: &mut HandshakeState, io: &mut S, payload: &[u8]) -> Result<(), Error> {
    let mut buf = [0u8; MAX_HANDSHAKE];
    let n = hs.write_message(payload, &mut buf).map_err(noise_err)?;
    write_frame(io, &buf[..n])
}

/// Lê uma mensagem do handshake cujo payload tem exatamente `payload_len`.
fn hs_recv<S: Read>(
    hs: &mut HandshakeState,
    io: &mut S,
    payload_len: usize,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let msg = read_frame(io, KEY_LEN, MAX_HANDSHAKE)?;
    hs_read(hs, &msg, payload_len)
}

/// Processa uma mensagem do handshake já lida.
fn hs_read(
    hs: &mut HandshakeState,
    msg: &[u8],
    payload_len: usize,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut out = Zeroizing::new(vec![0u8; MAX_HANDSHAKE]);
    let n = hs.read_message(msg, &mut out).map_err(noise_err)?;
    if n != payload_len {
        return Err(Error::BadFrame);
    }
    out.truncate(n);
    Ok(out)
}

fn remote_static(hs: &HandshakeState) -> Result<PublicKey, Error> {
    hs.get_remote_static()
        .and_then(PublicKey::from_slice)
        .ok_or(Error::Handshake)
}

fn build(
    params: NoiseParams,
    key: &DeviceKey,
    remote: Option<&PublicKey>,
    b: &Binding,
    initiator: bool,
) -> Result<HandshakeState, Error> {
    let prologue = prologue(b)?;
    let mut builder = snow::Builder::new(params)
        .local_private_key(key.secret())
        .and_then(|bl| bl.prologue(&prologue))
        .map_err(noise_err)?;
    if let Some(r) = remote {
        builder = builder.remote_public_key(r.as_bytes()).map_err(noise_err)?;
    }
    if initiator {
        builder.build_initiator()
    } else {
        builder.build_responder()
    }
    .map_err(noise_err)
}

/// Resultado do pareamento: o canal, a chave do par (a fixar só depois de a
/// pessoa confirmar o SAS dos dois lados — T4) e o SAS.
#[derive(Debug)]
pub struct Paired {
    pub transport: Transport,
    pub remote: PublicKey,
    pub sas: Sas,
}

/// Pareamento, lado que disca. `-> e, C` / `<- e, ee, s, es` / `-> s, se, n`.
pub fn pair_initiate<S: Read + Write>(
    key: &DeviceKey,
    b: &Binding,
    io: &mut S,
) -> Result<Paired, Error> {
    let mut hs = build(params_xx(), key, None, b, true)?;
    let nonce = random_nonce()?;
    hs_send(&mut hs, io, &commitment(&key.public(), &nonce))?;
    hs_recv(&mut hs, io, 0)?;
    hs_send(&mut hs, io, nonce.as_slice())?;
    finish_pair(hs)
}

/// Uma janela de pareamento aberta à mão (T4): vale para **um** handshake.
///
/// A primeira msg 1 que chega inteira a fecha, dê o pareamento certo ou não
/// (ver "SAS e o compromisso" no topo do módulo). Conexão que cai antes de
/// mandar uma msg 1 inteira não fecha: sem msg 1 não há msg 2, e o
/// intermediário não aprende nada. Quem chama abre uma por ação da pessoa,
/// mostra na tela toda falha (inclusive [`Error::WindowClosed`]) e, para tentar
/// de novo, pede que ela abra outra. Várias conexões podem esperar na mesma
/// janela; só a primeira msg 1 passa.
///
/// Com prazo ([`PairingWindow::open_until`]), uma msg 1 que chega depois dele
/// é recusada como a de uma janela já usada (e a fecha).
#[derive(Debug, Default)]
pub struct PairingWindow {
    closed: AtomicBool,
    deadline: Option<Instant>,
}

impl PairingWindow {
    pub fn open() -> PairingWindow {
        PairingWindow::default()
    }

    pub fn open_until(deadline: Instant) -> PairingWindow {
        PairingWindow {
            closed: AtomicBool::new(false),
            deadline: Some(deadline),
        }
    }

    pub fn is_open(&self) -> bool {
        !self.closed.load(Ordering::SeqCst) && !self.expired()
    }

    /// Fecha à mão: nenhuma msg 1 passa depois.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    fn expired(&self) -> bool {
        self.deadline.is_some_and(|d| Instant::now() >= d)
    }

    /// Fecha; `Err` se já estava fechada ou se o prazo venceu.
    fn claim(&self) -> Result<(), Error> {
        if self.closed.swap(true, Ordering::SeqCst) || self.expired() {
            return Err(Error::WindowClosed);
        }
        Ok(())
    }
}

/// Pareamento, lado que atende, dentro de uma [`PairingWindow`]. Se a janela
/// já recebeu a sua msg 1, a desta conexão é recusada sem resposta.
pub fn pair_respond<S: Read + Write>(
    window: &PairingWindow,
    key: &DeviceKey,
    b: &Binding,
    io: &mut S,
) -> Result<Paired, Error> {
    let mut hs = build(params_xx(), key, None, b, false)?;
    let msg1 = read_frame(io, KEY_LEN, MAX_HANDSHAKE)?;
    window.claim()?;
    let commit = hs_read(&mut hs, &msg1, 32)?;
    hs_send(&mut hs, io, &[])?;
    let nonce = hs_recv(&mut hs, io, NONCE_LEN)?;
    let nonce: &[u8; NONCE_LEN] = nonce.as_slice().try_into().map_err(|_| Error::BadFrame)?;
    if commitment(&remote_static(&hs)?, nonce)[..] != commit[..] {
        return Err(Error::Commitment);
    }
    finish_pair(hs)
}

fn finish_pair(hs: HandshakeState) -> Result<Paired, Error> {
    if !hs.is_handshake_finished() {
        return Err(Error::Handshake);
    }
    let remote = remote_static(&hs)?;
    let sas = Sas::from_handshake_hash(hs.get_handshake_hash());
    let state = hs.into_transport_mode().map_err(noise_err)?;
    Ok(Paired {
        transport: Transport::new(state),
        remote,
        sas,
    })
}

/// Reconexão, lado que disca, com a chave do par fixada no pareamento.
/// `-> e, es, s, ss` / `<- e, ee, se`. Se a chave fixada não é a do par, ele
/// não decifra a 1ª mensagem e não há 2ª.
pub fn connect<S: Read + Write>(
    key: &DeviceKey,
    pinned: &PublicKey,
    b: &Binding,
    io: &mut S,
) -> Result<Transport, Error> {
    let mut hs = build(params_ik(), key, Some(pinned), b, true)?;
    hs_send(&mut hs, io, &[])?;
    hs_recv(&mut hs, io, 0)?;
    if remote_static(&hs)? != *pinned || !hs.is_handshake_finished() {
        return Err(Error::Handshake);
    }
    let mut state = hs.into_transport_mode().map_err(noise_err)?;
    // Confirmação: a 1ª mensagem do transporte, vazia (ver [`accept`]).
    let mut buf = [0u8; TAG_LEN];
    let n = state.write_message(&[], &mut buf).map_err(noise_err)?;
    write_frame(io, &buf[..n])?;
    Ok(Transport::new(state))
}

/// Reconexão, lado que atende. `authorize` recebe a chave estática de quem
/// discou e diz se é a fixada para aquele aparelho; recusada, nada é
/// respondido.
///
/// Só volta `Ok` depois da **confirmação**: a 1ª mensagem do transporte de
/// quem discou (vazia), cifrada com chaves que dependem da efêmera nova deste
/// lado (`ee`, `se`). Sem ela, a 1ª mensagem do IK, que pode ser repetida por
/// quem a gravou, bastaria para "conectar", e quem tivesse roubado a chave
/// estática **deste** lado conseguiria se passar por qualquer par (o `ss` sai
/// da privada de um lado só: KCI). O par vivo e dono da própria chave é o
/// único que produz a confirmação.
pub fn accept<S: Read + Write>(
    key: &DeviceKey,
    b: &Binding,
    io: &mut S,
    authorize: impl FnOnce(&PublicKey) -> bool,
) -> Result<(Transport, PublicKey), Error> {
    let mut hs = build(params_ik(), key, None, b, false)?;
    hs_recv(&mut hs, io, 0)?;
    let remote = remote_static(&hs)?;
    if !authorize(&remote) {
        return Err(Error::Unauthorized);
    }
    hs_send(&mut hs, io, &[])?;
    if !hs.is_handshake_finished() {
        return Err(Error::Handshake);
    }
    let mut state = hs.into_transport_mode().map_err(noise_err)?;
    let frame = read_frame(io, TAG_LEN, TAG_LEN)?;
    let mut out = [0u8; 0];
    state.read_message(&frame, &mut out).map_err(noise_err)?;
    Ok((Transport::new(state), remote))
}

// --- transporte --------------------------------------------------------------

struct Shared {
    state: TransportState,
    broken: bool,
    rekey_every: u64,
}

/// O canal estabelecido, ainda sem stream: [`Transport::split`] liga.
pub struct Transport {
    state: TransportState,
    rekey_every: u64,
}

impl fmt::Debug for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Transport { .. }")
    }
}

impl Transport {
    fn new(state: TransportState) -> Transport {
        Transport {
            state,
            rekey_every: REKEY_EVERY,
        }
    }

    /// Metade que lê (de `r`) e metade que escreve (em `w`). Para um socket,
    /// `r` e `w` são o mesmo fd clonado (`try_clone`).
    pub fn split<R: Read, W: Write>(self, r: R, w: W) -> (Receiver<R>, Sender<W>) {
        let shared = Arc::new(Mutex::new(Shared {
            state: self.state,
            broken: false,
            rekey_every: self.rekey_every,
        }));
        (
            Receiver {
                shared: shared.clone(),
                io: Some(r),
            },
            Sender {
                shared,
                io: Some(w),
            },
        )
    }
}

fn lock(m: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn due(nonce: u64, every: u64) -> bool {
    every > 0 && nonce > 0 && nonce.is_multiple_of(every)
}

pub struct Sender<W> {
    shared: Arc<Mutex<Shared>>,
    io: Option<W>,
}

impl<W: Write> Sender<W> {
    /// Cifra e manda uma mensagem. Acima de [`MAX_PLAINTEXT`] → `TooLarge`
    /// sem mandar nada (quem chama fatia); qualquer outro erro quebra o canal.
    pub fn send(&mut self, msg: &[u8]) -> Result<(), Error> {
        if msg.len() > MAX_PLAINTEXT {
            return Err(Error::TooLarge);
        }
        let r = self.try_send(msg);
        if r.is_err() {
            self.fail();
        }
        r
    }

    fn try_send(&mut self, msg: &[u8]) -> Result<(), Error> {
        let io = self.io.as_mut().ok_or(Error::Broken)?;
        let mut buf = vec![0u8; msg.len() + TAG_LEN];
        {
            let mut s = lock(&self.shared);
            if s.broken {
                return Err(Error::Broken);
            }
            if due(s.state.sending_nonce(), s.rekey_every) {
                s.state.rekey_outgoing();
            }
            let n = s.state.write_message(msg, &mut buf).map_err(noise_err)?;
            buf.truncate(n);
        }
        write_frame(io, &buf)
    }

    fn fail(&mut self) {
        lock(&self.shared).broken = true;
        self.io = None;
    }

    pub fn is_broken(&self) -> bool {
        self.io.is_none() || lock(&self.shared).broken
    }
}

pub struct Receiver<R> {
    shared: Arc<Mutex<Shared>>,
    io: Option<R>,
}

impl<R: Read> Receiver<R> {
    /// A próxima mensagem. EOF limpo → `Closed`; qualquer erro quebra o canal.
    pub fn recv(&mut self) -> Result<Vec<u8>, Error> {
        let r = self.try_recv();
        if r.is_err() {
            lock(&self.shared).broken = true;
            self.io = None;
        }
        r
    }

    fn try_recv(&mut self) -> Result<Vec<u8>, Error> {
        let io = self.io.as_mut().ok_or(Error::Broken)?;
        if lock(&self.shared).broken {
            return Err(Error::Broken);
        }
        let frame = read_frame(io, TAG_LEN, MAX_MESSAGE)?;
        let mut out = vec![0u8; frame.len() - TAG_LEN];
        let mut s = lock(&self.shared);
        if s.broken {
            return Err(Error::Broken);
        }
        if due(s.state.receiving_nonce(), s.rekey_every) {
            s.state.rekey_incoming();
        }
        let n = s.state.read_message(&frame, &mut out).map_err(noise_err)?;
        out.truncate(n);
        Ok(out)
    }

    pub fn is_broken(&self) -> bool {
        self.io.is_none() || lock(&self.shared).broken
    }
}

#[cfg(test)]
mod tests;
