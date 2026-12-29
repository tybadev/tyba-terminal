//! Tailscale embutido, bloco T6: o cliente. Cada conexão com o daemon do
//! outro aparelho (a de controle, a de cada PTY e a da reabertura) é um
//! [`Dial`] do `DaemonClient` do R2 pelo conector
//! [`Connector::Tailnet`](crate::daemon::client::Connector::Tailnet), e
//! passa, nesta ordem, por:
//!
//! 1. **O aparelho ainda pareado deste lado:** a chave fixada no pareamento
//!    (T4), sem `needs_repair`. Revogado aqui, nada mais disca.
//! 2. **`dial`** pelo nó (T2), na [`super::GATE_PORT`] do par.
//! 3. **WhoIs do par** ([`check_peer`], a mesma regra do portão: sem tag, não
//!    compartilhado, a mesma pessoa) **e** o `StableNodeID` e o login fixados
//!    no pareamento: o coordenador que entrega a conexão a outro nó é
//!    recusado antes de qualquer byte.
//! 4. **Noise IK** (T3) como iniciador, com a chave do par fixada, prazo
//!    absoluto e o prólogo com os dois `StableNodeID`s.
//! 5. **`admit`** (T4) com um fechador próprio: revogar o aparelho deste lado
//!    ([`Pairings::revoke`]) derruba as conexões vivas na hora, como no
//!    portão.
//! 6. **Ponte em memória:** um `socketpair` local; o `DaemonClient` fala o
//!    protocolo do `tyba-ptyd` em claro na sua ponta (peercred: este
//!    processo), e duas threads cifram e decifram até o fd do tailnet. É o
//!    papel do `ssh` da ponte por stdio do R2 (`remote::bridge`).
//!
//! ## Queda e volta
//! Qualquer fim (rede, par, revogação lá ou aqui, `Closed` limpo do Noise —
//! que não é autenticado) fecha a ponta local: o `DaemonClient` vê EOF, como
//! a queda do `ssh` no R2, e o `RemoteLink` faz o resto (`Down`, a volta do
//! bloco 5c pelo `Links::connect_tailnet`). O pid do daemon que o portão
//! mostra é mascarado com um sal **guardado** lá
//! ([`super::gate::salt`]): o mesmo daemon dá o mesmo pid depois de o app
//! que serve reiniciar, e o `reopen`/`replaced` do R2 vale como está — outro
//! pid é outro daemon de verdade (as sessões de antes não existem mais).

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tyba_ptyd::woken::Woken;

use super::gate::{NoiseRead, NoiseWrite};
use super::identity::{DeviceKey, PublicKey};
use super::noise::{self, Binding};
use super::pairing::flow::Until;
use super::pairing::{check_peer, Direction, Pairings};
use super::state::{PeerInfo, SelfInfo};
use crate::daemon::client::{Dial, Keep};

/// O nó, do jeito que o cliente o usa (o [`super::Node`]; os testes trocam
/// por um falso que entrega um `socketpair` ao portão).
pub trait Dialer: Send + Sync {
    /// Este nó, só em `Running`.
    fn me(&self) -> Option<SelfInfo>;
    fn dial(&self, host: &str, port: u16) -> Result<(PeerInfo, OwnedFd), String>;
}

impl Dialer for super::Node {
    fn me(&self) -> Option<SelfInfo> {
        super::Node::me(self)
    }
    fn dial(&self, host: &str, port: u16) -> Result<(PeerInfo, OwnedFd), String> {
        super::Node::dial(self, host, port)
    }
}

/// Os prazos do cliente.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Do primeiro byte à confirmação do IK, absoluto.
    pub handshake_timeout: Duration,
    /// Escrita para o par: um par que para de ler não segura a ponte.
    pub write_timeout: Duration,
    /// Conexões vivas com este aparelho (controle + uma por PTY), deste lado.
    pub max_live: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            handshake_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(30),
            max_live: 128,
        }
    }
}

/// O conector de um aparelho pareado: cada [`Dial::dial`] é uma conexão
/// nova até o portão dele.
pub struct TailnetDial {
    pub node: Arc<dyn Dialer>,
    pub key: Arc<DeviceKey>,
    pub pairings: Pairings,
    /// A chave do aparelho fixada no pareamento.
    pub device: PublicKey,
    /// Nome ou IP do tailnet (o auxiliar só disca dentro dele).
    pub host: String,
    pub port: u16,
    pub limits: Limits,
}

impl std::fmt::Debug for TailnetDial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Sem o host: nome do aparelho não vai para log.
        f.debug_struct("TailnetDial")
            .field("device", &self.device)
            .finish()
    }
}

impl Dial for TailnetDial {
    fn dial(&self) -> Result<(UnixStream, Keep), String> {
        let me = self.node.me().ok_or("not_running")?;
        let my_id = me.stable_node_id.clone().ok_or("not_running")?;
        let paired = self.pairings.list().into_iter().any(|d| {
            d.device_pubkey == self.device && !d.needs_repair && d.access.allows(Direction::Out)
        });
        if !paired {
            return Err("not_paired".into());
        }
        let (peer, fd) = self.node.dial(&self.host, self.port)?;
        let verified = check_peer(&me, &peer).map_err(|r| r.code().to_string())?;
        // O nó e o login fixados no pareamento: outro nó (o coordenador
        // desviou, ou o nome agora é de outro aparelho) não chega ao Noise.
        if !self
            .pairings
            .authorize(&self.device, &verified, Direction::Out)
        {
            return Err("other_device".into());
        }
        let mut stream = UnixStream::from(fd);
        let lim = &self.limits;
        stream
            .set_write_timeout(Some(lim.write_timeout))
            .map_err(|e| e.to_string())?;
        let b = Binding {
            initiator: &my_id,
            responder: verified.stable_node_id(),
        };
        let transport = {
            let mut io = Until {
                conn: &mut stream,
                deadline: Instant::now() + lim.handshake_timeout,
            };
            noise::connect(&self.key, &self.device, &b, &mut io)
        }
        .map_err(|e| format!("handshake:{e}"))?;
        stream.set_read_timeout(None).map_err(|e| e.to_string())?;
        let closer = stream.try_clone().map_err(|e| e.to_string())?;
        let live = self.pairings.admit(
            &self.device,
            &verified,
            Direction::Out,
            lim.max_live,
            move || {
                let _ = closer.shutdown(Shutdown::Both);
            },
        )?;
        let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
        let pump = Pump::start(stream, ours, transport, live).map_err(|e| e.to_string())?;
        Ok((theirs, Arc::new(pump)))
    }
}

/// As duas threads da ponte. Solta (o `DaemonClient` largou a conexão), as
/// duas pontas fecham e as threads acabam.
struct Pump {
    net: UnixStream,
    local: UnixStream,
}

impl Pump {
    fn start(
        net: UnixStream,
        local: UnixStream,
        transport: noise::Transport,
        live: super::pairing::Live,
    ) -> io::Result<Pump> {
        // As duas leituras da ponte esperam no `poll` antes do `recv`
        // (`Woken`): cada thread acaba pelo `shutdown` que a outra, o `Drop`
        // ou o par fazem, e no macOS o que coincide com a entrada no `recv`
        // puro deixa a leitura dormindo enquanto o par não fechar o fd
        // (ver `woken`). A rede já está sem prazo de leitura aqui.
        let (rx, tx) = transport.split(Woken(net.try_clone()?), net.try_clone()?);
        let (net_up, local_up) = (net.try_clone()?, local.try_clone()?);
        let (net_down, local_down) = (net.try_clone()?, local.try_clone()?);
        // Daqui para o par: o que o `DaemonClient` escreve, cifrado.
        std::thread::Builder::new()
            .name("tailnet-client-up".into())
            .spawn(move || {
                let mut from = Woken(local_up);
                let mut to = NoiseWrite(tx);
                let _ = copy(&mut from, &mut to);
                let _ = net_up.shutdown(Shutdown::Both);
                let _ = from.0.shutdown(Shutdown::Both);
            })?;
        // Do par para cá: decifrado, na ponta do `DaemonClient`. A conexão
        // viva (`live`) sai do registro quando esta acaba.
        std::thread::Builder::new()
            .name("tailnet-client-down".into())
            .spawn(move || {
                let _live = live;
                let mut from = NoiseRead::new(rx);
                let mut to = local_down;
                let _ = copy(&mut from, &mut to);
                let _ = to.shutdown(Shutdown::Both);
                let _ = net_down.shutdown(Shutdown::Both);
            })?;
        Ok(Pump { net, local })
    }
}

impl Drop for Pump {
    fn drop(&mut self) {
        let _ = self.net.shutdown(Shutdown::Both);
        let _ = self.local.shutdown(Shutdown::Both);
    }
}

/// Copia até o EOF ou o primeiro erro, escrevendo cada pedaço inteiro.
fn copy(from: &mut impl Read, to: &mut impl Write) -> io::Result<()> {
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        to.write_all(&buf[..n])?;
    }
}

#[cfg(test)]
mod tests;
