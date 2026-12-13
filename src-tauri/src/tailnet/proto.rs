//! Protocolo v1 com o `tyba-tailnet` (contrato em `src-tauri/tailnet/README.md`):
//! quadros de 4 bytes de tamanho big-endian + JSON de até 16 KiB, nos dois
//! sentidos. Aqui só as formas e o enquadramento, sem E/S: o canal (com os
//! descritores) é o [`super::client`].
//!
//! O que vem do auxiliar é lido estrito (`deny_unknown_fields`): o binário é
//! nosso e conferido por hash, então um campo estranho é sinal de versão
//! errada ou de canal quebrado, e o cliente trata como fatal.
//!
//! O contrato fica amarrado nos dois lados por
//! `src-tauri/tailnet/testdata/proto_v1_golden.json`: o teste do Go prova que
//! o servidor produz exatamente aqueles quadros (e que todo campo dos tipos
//! dele aparece lá); o daqui, que o cliente aceita cada um.

use serde::{Deserialize, Serialize};

/// A versão que o core fala; vai no `hello`.
pub const PROTO_VERSION: u32 = 1;

/// Teto do corpo JSON de um quadro, nos dois sentidos.
pub const MAX_FRAME: usize = 16 << 10;

/// Pedido do core. `id` ≥ 1, sempre.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Request {
    pub id: u32,
    pub op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proto: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// O pedido sem argumentos; os campos opcionais o chamador preenche.
pub fn request(id: u32, op: &'static str) -> Request {
    Request {
        id,
        op,
        proto: None,
        hostname: None,
        host: None,
        port: None,
    }
}

/// Resposta a um pedido, casada pelo `id`. `id` 0 = o auxiliar não conseguiu
/// ler o pedido (erro fatal do lado dele).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub id: u32,
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub proto: Option<u32>,
    /// URL de login **crua**: texto não confiável, validado em
    /// [`super::login_url`] antes de sair do core.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub status: Option<RawStatus>,
    #[serde(default)]
    pub peer: Option<RawPeer>,
    #[serde(default)]
    pub fd: bool,
}

/// Evento sem pedido. Hoje só `incoming`, sempre com descritor.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub event: String,
    pub peer: RawPeer,
    pub fd: bool,
}

/// O que o auxiliar manda, cru (antes do `clean_label`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawPeer {
    pub login: String,
    pub user_id: i64,
    pub stable_node_id: String,
    pub node_name: String,
    pub tags: Vec<String>,
    pub shared: bool,
    pub addr: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawStatus {
    pub state: String,
    #[serde(default, rename = "self")]
    pub self_: Option<RawSelf>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawSelf {
    pub login: String,
    pub user_id: i64,
    pub stable_node_id: String,
    pub dns_name: String,
    pub ips: Vec<String>,
    /// RFC 3339, ou `null` quando a chave não expira.
    pub key_expiry: Option<String>,
}

/// Um quadro vindo do auxiliar.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Response(Response),
    Event(Event),
}

impl Incoming {
    /// O quadro diz que leva um descritor.
    pub fn has_fd(&self) -> bool {
        match self {
            Incoming::Response(r) => r.fd,
            Incoming::Event(e) => e.fd,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    /// Tamanho 0, acima de [`MAX_FRAME`], ou JSON que não é nenhuma das formas.
    Bad,
}

/// Monta o quadro de um pedido. `None` se o JSON passasse de [`MAX_FRAME`]
/// (nunca acontece com os pedidos que o core faz, mas não sai truncado).
pub fn encode(req: &Request) -> Option<Vec<u8>> {
    let body = serde_json::to_vec(req).ok()?;
    if body.is_empty() || body.len() > MAX_FRAME {
        return None;
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Some(out)
}

/// Tira um quadro inteiro do começo de `buf`. `Ok(None)`: falta byte.
/// `Ok(Some((quadro, consumido)))`. `Err`: o canal não dá mais para ler.
pub fn take_frame(buf: &[u8]) -> Result<Option<(Incoming, usize)>, FrameError> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(FrameError::Bad);
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let body = &buf[4..4 + len];
    Ok(Some((parse(body)?, 4 + len)))
}

/// Resposta tem `id`; evento tem `event`. Os dois, ou nenhum, é inválido.
fn parse(body: &[u8]) -> Result<Incoming, FrameError> {
    let value: serde_json::Value = serde_json::from_slice(body).map_err(|_| FrameError::Bad)?;
    let obj = value.as_object().ok_or(FrameError::Bad)?;
    match (obj.contains_key("id"), obj.contains_key("event")) {
        (true, false) => serde_json::from_value(value)
            .map(Incoming::Response)
            .map_err(|_| FrameError::Bad),
        (false, true) => serde_json::from_value(value)
            .map(Incoming::Event)
            .map_err(|_| FrameError::Bad),
        _ => Err(FrameError::Bad),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(json: &str) -> Vec<u8> {
        let mut out = (json.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(json.as_bytes());
        out
    }

    #[test]
    fn hello_encodes_with_length_prefix_and_only_set_fields() {
        let mut req = request(1, "hello");
        req.proto = Some(PROTO_VERSION);
        let out = encode(&req).unwrap();
        let body = br#"{"id":1,"op":"hello","proto":1}"#;
        assert_eq!(&out[..4], &(body.len() as u32).to_be_bytes());
        assert_eq!(&out[4..], body);
    }

    #[test]
    fn oversized_request_is_not_encoded() {
        let mut req = request(1, "up");
        req.hostname = Some("a".repeat(MAX_FRAME));
        assert_eq!(encode(&req), None);
    }

    #[test]
    fn partial_frames_wait_for_more_bytes() {
        let f = frame(r#"{"id":1,"ok":true,"proto":1}"#);
        for cut in 0..f.len() {
            assert_eq!(take_frame(&f[..cut]), Ok(None), "cut {cut}");
        }
        let (msg, used) = take_frame(&f).unwrap().unwrap();
        assert_eq!(used, f.len());
        let Incoming::Response(r) = msg else { panic!() };
        assert_eq!((r.id, r.ok, r.proto), (1, true, Some(1)));
    }

    #[test]
    fn two_frames_back_to_back() {
        let mut buf = frame(r#"{"id":2,"ok":false,"error":"not_up"}"#);
        buf.extend(frame(
            r#"{"event":"incoming","peer":{"login":"a@b","user_id":1,"stable_node_id":"n1","node_name":"x","tags":[],"shared":false,"addr":"100.64.0.2:1"},"fd":true}"#,
        ));
        let (first, used) = take_frame(&buf).unwrap().unwrap();
        assert!(matches!(first, Incoming::Response(ref r) if r.error.as_deref() == Some("not_up")));
        let (second, rest) = take_frame(&buf[used..]).unwrap().unwrap();
        assert!(second.has_fd());
        assert_eq!(used + rest, buf.len());
    }

    #[test]
    fn bad_frames_are_fatal() {
        let too_big = ((MAX_FRAME + 1) as u32).to_be_bytes();
        for bad in [
            vec![0, 0, 0, 0],
            too_big.to_vec(),
            frame("not json"),
            frame("[]"),
            frame(r#"{"ok":true}"#),
            frame(r#"{"id":1,"event":"incoming","ok":true}"#),
            frame(r#"{"id":1,"ok":true,"extra":1}"#),
            frame(r#"{"id":-1,"ok":true}"#),
            frame(r#"{"event":"incoming","peer":{},"fd":true}"#),
        ] {
            assert_eq!(take_frame(&bad), Err(FrameError::Bad), "{bad:?}");
        }
    }

    /// O contrato com o Go: cada quadro do golden (que o teste do Go prova
    /// ser exatamente o que o servidor produz) é aceito aqui, na forma certa.
    /// Campo que o Rust recusa (`deny_unknown_fields`) quebra este teste.
    #[test]
    fn golden_frames_from_the_go_side_are_accepted() {
        let golden: serde_json::Value =
            serde_json::from_str(include_str!("../../tailnet/testdata/proto_v1_golden.json"))
                .unwrap();
        let obj = golden.as_object().unwrap();
        assert_eq!(obj.len(), 2, "só `responses` e `events`");
        let responses = obj["responses"].as_object().unwrap();
        let events = obj["events"].as_object().unwrap();
        assert!(!responses.is_empty() && !events.is_empty());
        let mut seen_expiry = false;
        for (name, v) in responses {
            let f = frame(&v.to_string());
            let Ok(Some((Incoming::Response(r), used))) = take_frame(&f) else {
                panic!("{name}: o cliente recusou {v}")
            };
            assert_eq!(used, f.len());
            assert_eq!(u64::from(r.id), v["id"].as_u64().unwrap(), "{name}");
            assert_eq!(r.fd, v["fd"] == true, "{name}");
            if let Some(me) = r.status.as_ref().and_then(|s| s.self_.as_ref()) {
                let info = crate::tailnet::SelfInfo::from_raw(me);
                assert_eq!(info.user_id, 7, "{name}");
                if me.key_expiry.is_some() {
                    assert!(info.key_expiry.is_some(), "{name}: key_expiry RFC 3339");
                    seen_expiry = true;
                }
            }
        }
        assert!(seen_expiry, "o golden tem um `self` com `key_expiry`");
        for (name, v) in events {
            let f = frame(&v.to_string());
            let Ok(Some((Incoming::Event(e), _))) = take_frame(&f) else {
                panic!("{name}: o cliente recusou {v}")
            };
            assert!(e.fd, "{name}");
        }
    }

    #[test]
    fn status_with_self_and_null_expiry() {
        let f = frame(
            r#"{"id":3,"ok":true,"status":{"state":"Running","self":{"login":"a@b","user_id":7,"stable_node_id":"nX","dns_name":"tyba-x.t.ts.net.","ips":["100.64.0.1"],"key_expiry":null}}}"#,
        );
        let Incoming::Response(r) = take_frame(&f).unwrap().unwrap().0 else {
            panic!()
        };
        let st = r.status.unwrap();
        assert_eq!(st.state, "Running");
        let me = st.self_.unwrap();
        assert_eq!(me.key_expiry, None);
        assert_eq!(me.ips, vec!["100.64.0.1"]);
    }
}
