//! Disco transport: commlib framing and the state and pairing topic messages.
//!
//! Layouts: `docs/protocol/08-disco.md` (Session). Verification: each reply here was accepted by
//! one Quest 3 (December 2026 firmware) from a scratch test server; tests use hand-built values.
//!
//! Inside the TLS stream, every message is `u32be body length, u32be topic`, then the body. The
//! control topics' bodies start `u32le version, u32le type`.

use crate::error::ProtoError;

/// State topic: connect, clock sync, topic creation, disconnect.
pub const STATE_TOPIC: u32 = 0xcd;
/// Pairing topic (`0xce`).
pub const PAIRING_TOPIC: u32 = 206;
/// Largest body accepted from the headset.
pub const MAX_BODY: usize = 16 << 20;

/// One commlib message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub topic: u32,
    pub body: Vec<u8>,
}

impl Message {
    /// The 8-byte header followed by the body.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + self.body.len());
        out.extend_from_slice(&(self.body.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.topic.to_be_bytes());
        out.extend_from_slice(&self.body);
        out
    }

    /// `(version, type)` of a control-topic body, if it is long enough.
    pub fn kind(&self) -> Option<(u32, u32)> {
        Some((le32(&self.body, 0)?, le32(&self.body, 4)?))
    }
}

fn le64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Incremental decoder for the commlib stream (feed decrypted TLS data in any pieces).
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// The next complete message, if any.
    pub fn next_message(&mut self) -> Result<Option<Message>, ProtoError> {
        if self.buf.len() < 8 {
            return Ok(None);
        }
        let len = u32::from_be_bytes(self.buf[0..4].try_into().expect("4 bytes")) as usize;
        if len > MAX_BODY {
            return Err(ProtoError::PayloadTooLarge { len, max: MAX_BODY });
        }
        if self.buf.len() < 8 + len {
            return Ok(None);
        }
        let topic = u32::from_be_bytes(self.buf[4..8].try_into().expect("4 bytes"));
        let body = self.buf[8..8 + len].to_vec();
        self.buf.drain(..8 + len);
        Ok(Some(Message { topic, body }))
    }
}

fn header(version: u32, ty: u32, len: usize) -> Vec<u8> {
    let mut a = vec![0u8; len];
    a[0..4].copy_from_slice(&version.to_le_bytes());
    a[4..8].copy_from_slice(&ty.to_le_bytes());
    a
}

fn need(body: &[u8], what: &'static str, n: usize) -> Result<(), ProtoError> {
    if body.len() < n {
        return Err(ProtoError::Truncated {
            what,
            needed: n,
            have: body.len(),
        });
    }
    Ok(())
}

/// `ConnectAck` (v2 type `0x11`, 176 bytes) for a `ConnectReq` (v2 type `0x10`, 208 bytes).
/// `uuid` must be the UUID the PC advertised (`eiu`); `host` is the display name (at most 64 bytes,
/// truncated).
pub fn connect_ack(req: &[u8], uuid: &[u8; 16], host: &str) -> Result<Vec<u8>, ProtoError> {
    need(req, "ConnectReq", 208)?;
    let mut a = header(2, 0x11, 176);
    a[16..32].copy_from_slice(uuid);
    let h = host.as_bytes();
    let n = h.len().min(64);
    a[32..32 + n].copy_from_slice(&h[..n]);
    a[96..111].copy_from_slice(b"HighwindService");
    a[160..176].copy_from_slice(&req[184..200]);
    Ok(a)
}

/// Clock-sync reply (v1 type `0x31`) to a request (v1 type `0x30`, 16 bytes): the request's
/// timestamp, then the PC's receive and send times in nanoseconds.
pub fn clock_sync_reply(req: &[u8], received_ns: u64, sent_ns: u64) -> Result<Vec<u8>, ProtoError> {
    need(req, "clock sync request", 16)?;
    let mut a = header(1, 0x31, 32);
    a[8..16].copy_from_slice(&req[8..16]);
    a[16..24].copy_from_slice(&received_ns.to_le_bytes());
    a[24..32].copy_from_slice(&sent_ns.to_le_bytes());
    Ok(a)
}

/// The topic index a topic-create request (v2 type `0x50`, 56 bytes) asks for.
pub fn topic_create_index(req: &[u8]) -> Result<u32, ProtoError> {
    need(req, "topic create request", 56)?;
    Ok(le32(req, 44).expect("length checked"))
}

/// Topic-create reply (v2 type `0x51`, 48 bytes): the request's first 40 bytes, then
/// `maxFragmentSize` (must be more than 7; the headset aborts otherwise), then the topic index.
pub fn topic_create_ack(req: &[u8], max_fragment_size: u32) -> Result<Vec<u8>, ProtoError> {
    need(req, "topic create request", 56)?;
    if max_fragment_size <= 7 {
        return Err(ProtoError::Invalid {
            what: "maxFragmentSize",
            detail: format!("{max_fragment_size} must be more than 7"),
        });
    }
    let mut a = req[..48].to_vec();
    a[4..8].copy_from_slice(&0x51u32.to_le_bytes());
    a[40..44].copy_from_slice(&max_fragment_size.to_le_bytes());
    Ok(a)
}

/// The plain 8-byte acknowledgement (`version 1, type`) several requests take:
/// `PairingAck 0x11`, `AwaitingUserAck 0x31`, `DisconnectAck 0x21`.
pub fn ack(ty: u32) -> Vec<u8> {
    header(1, ty, 8)
}

/// `ExchangingCertAck` (v1 type `0x21`): account metadata and signature (both may be empty, which
/// makes the headset ask for manual code confirmation), then the 32-byte server random.
pub fn exchanging_cert_ack(meta: &[u8], signature: &[u8], server_random: &[u8; 32]) -> Vec<u8> {
    let mut a = header(1, 0x21, 8);
    a.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    a.extend_from_slice(&(signature.len() as u32).to_le_bytes());
    a.extend_from_slice(meta);
    a.extend_from_slice(signature);
    a.extend_from_slice(server_random);
    a
}

/// What the PC does with one state or pairing topic message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlRequest {
    Connect,
    ClockSync,
    /// The headset's answer to a clock-sync reply (v1 type `0x32`, 32 bytes): the PC's send time
    /// from that reply, then the headset's receive and send times. It needs no answer.
    ClockSyncResult {
        pc_sent_ns: u64,
        headset_received_ns: u64,
        headset_sent_ns: u64,
    },
    TopicCreate {
        index: u32,
    },
    Disconnect,
    /// `PairingReq` (version 3): `auto_confirm` is the u32 at byte 12, set when the headset
    /// already trusts this PC and will not ask the user (checked against the headset's own log). The request ends with a 16-byte pairing-attempt id.
    PairingRequest {
        auto_confirm: bool,
    },
    ExchangingCert,
    AwaitingUser,
    /// `ConcludePairing`: 2 = success, 10 = timeout (other values as observed).
    ConcludePairing {
        result: Option<u32>,
    },
    Other {
        version: u32,
        ty: u32,
    },
}

/// Classifies a message on the state or pairing topic.
pub fn classify(m: &Message) -> Option<ControlRequest> {
    let (version, ty) = m.kind()?;
    let len = m.body.len();
    Some(match (m.topic, version, ty) {
        (STATE_TOPIC, 2, 0x10) if len == 208 => ControlRequest::Connect,
        (STATE_TOPIC, 1, 0x30) if len == 16 => ControlRequest::ClockSync,
        (STATE_TOPIC, 1, 0x32) if len == 32 => ControlRequest::ClockSyncResult {
            pc_sent_ns: le64(&m.body, 8)?,
            headset_received_ns: le64(&m.body, 16)?,
            headset_sent_ns: le64(&m.body, 24)?,
        },
        (STATE_TOPIC, 2, 0x50) if len == 56 => ControlRequest::TopicCreate {
            index: le32(&m.body, 44)?,
        },
        (STATE_TOPIC, 1, 0x20) => ControlRequest::Disconnect,
        (PAIRING_TOPIC, 3, 0x10) => ControlRequest::PairingRequest {
            auto_confirm: le32(&m.body, 12).is_some_and(|v| v != 0),
        },
        (PAIRING_TOPIC, 1, 0x20) => ControlRequest::ExchangingCert,
        (PAIRING_TOPIC, 1, 0x30) => ControlRequest::AwaitingUser,
        (PAIRING_TOPIC, 1, 0x41) => ControlRequest::ConcludePairing {
            result: le32(&m.body, 8),
        },
        _ => ControlRequest::Other { version, ty },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_round_trips_across_pieces() {
        let a = Message {
            topic: STATE_TOPIC,
            body: vec![1, 2, 3],
        };
        let b = Message {
            topic: 15,
            body: vec![],
        };
        let mut wire = a.encode();
        wire.extend(b.encode());
        assert_eq!(&wire[..8], &[0, 0, 0, 3, 0, 0, 0, 0xcd]);
        let mut d = Decoder::new();
        for chunk in wire.chunks(3) {
            d.push(chunk);
        }
        assert_eq!(d.next_message().unwrap(), Some(a));
        assert_eq!(d.next_message().unwrap(), Some(b));
        assert_eq!(d.next_message().unwrap(), None);
    }

    #[test]
    fn oversized_body_is_refused() {
        let mut d = Decoder::new();
        d.push(&[0x7f, 0xff, 0xff, 0xff, 0, 0, 0, 1]);
        assert!(matches!(
            d.next_message(),
            Err(ProtoError::PayloadTooLarge { .. })
        ));
    }

    fn req(version: u32, ty: u32, len: usize) -> Vec<u8> {
        let mut r = header(version, ty, len);
        for (i, b) in r.iter_mut().enumerate().skip(8) {
            *b = i as u8;
        }
        r
    }

    #[test]
    fn connect_ack_layout() {
        let r = req(2, 0x10, 208);
        let uuid = [7u8; 16];
        let a = connect_ack(&r, &uuid, "Desk PC").unwrap();
        assert_eq!(a.len(), 176);
        assert_eq!(&a[..8], &[2, 0, 0, 0, 0x11, 0, 0, 0]);
        assert_eq!(&a[16..32], &uuid);
        assert_eq!(&a[32..39], b"Desk PC");
        assert_eq!(a[39], 0);
        assert_eq!(&a[96..111], b"HighwindService");
        assert_eq!(&a[160..176], &r[184..200]);
        assert!(connect_ack(&r[..100], &uuid, "x").is_err());
    }

    #[test]
    fn clock_sync_layout() {
        let r = req(1, 0x30, 16);
        let a = clock_sync_reply(&r, 5, 6).unwrap();
        assert_eq!(&a[..8], &[1, 0, 0, 0, 0x31, 0, 0, 0]);
        assert_eq!(&a[8..16], &r[8..16]);
        assert_eq!(&a[16..24], &5u64.to_le_bytes());
        assert_eq!(&a[24..32], &6u64.to_le_bytes());
    }

    #[test]
    fn topic_create_layout() {
        let mut r = req(2, 0x50, 56);
        r[44..48].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(topic_create_index(&r).unwrap(), 3);
        let a = topic_create_ack(&r, 32768).unwrap();
        assert_eq!(a.len(), 48);
        assert_eq!(&a[4..8], &0x51u32.to_le_bytes());
        assert_eq!(&a[8..40], &r[8..40]);
        assert_eq!(&a[40..44], &32768u32.to_le_bytes());
        assert_eq!(&a[44..48], &3u32.to_le_bytes());
        assert!(topic_create_ack(&r, 7).is_err());
    }

    #[test]
    fn pairing_messages() {
        assert_eq!(ack(0x11), [1, 0, 0, 0, 0x11, 0, 0, 0]);
        let random = [9u8; 32];
        let a = exchanging_cert_ack(&[], &[], &random);
        assert_eq!(a.len(), 16 + 32);
        assert_eq!(&a[8..16], &[0u8; 8]);
        assert_eq!(&a[16..], &random);
        let b = exchanging_cert_ack(&[1, 2], &[3], &random);
        assert_eq!(&b[8..12], &2u32.to_le_bytes());
        assert_eq!(&b[16..19], &[1, 2, 3]);
    }

    #[test]
    fn classification() {
        let m = |topic, body| Message { topic, body };
        assert_eq!(
            classify(&m(STATE_TOPIC, req(2, 0x10, 208))),
            Some(ControlRequest::Connect)
        );
        assert_eq!(
            classify(&m(STATE_TOPIC, req(1, 0x30, 16))),
            Some(ControlRequest::ClockSync)
        );
        let mut r = req(1, 0x32, 32);
        for (i, v) in [5u64, 7, 9].iter().enumerate() {
            r[8 + 8 * i..16 + 8 * i].copy_from_slice(&v.to_le_bytes());
        }
        assert_eq!(
            classify(&m(STATE_TOPIC, r)),
            Some(ControlRequest::ClockSyncResult {
                pc_sent_ns: 5,
                headset_received_ns: 7,
                headset_sent_ns: 9
            })
        );
        let mut tc = req(2, 0x50, 56);
        tc[44..48].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(
            classify(&m(STATE_TOPIC, tc)),
            Some(ControlRequest::TopicCreate { index: 1 })
        );
        let mut pair = header(3, 0x10, 48);
        assert_eq!(
            classify(&m(PAIRING_TOPIC, pair.clone())),
            Some(ControlRequest::PairingRequest {
                auto_confirm: false
            })
        );
        pair[12] = 1;
        assert_eq!(
            classify(&m(PAIRING_TOPIC, pair)),
            Some(ControlRequest::PairingRequest { auto_confirm: true })
        );
        let mut done = header(1, 0x41, 12);
        done[8..12].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(
            classify(&m(PAIRING_TOPIC, done)),
            Some(ControlRequest::ConcludePairing { result: Some(2) })
        );
        assert_eq!(
            classify(&m(PAIRING_TOPIC, req(9, 9, 8))),
            Some(ControlRequest::Other { version: 9, ty: 9 })
        );
        assert_eq!(classify(&m(STATE_TOPIC, vec![1, 2])), None);
    }
}
