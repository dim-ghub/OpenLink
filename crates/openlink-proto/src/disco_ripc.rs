//! RUNTIMEIPC carried on Disco commlib topics 0 and 1.
//!
//! Layouts: `docs/protocol/08-disco.md` (Session, steps 5 to 7).
//! Verification: these replies and events were accepted by one Quest 3 (December 2026 firmware)
//! from a scratch test server; tests use hand-built values.
//!
//! Each commlib message on these topics is `u16 0, u32le header size, u32le 0, u64le body size`,
//! then the raw header (8 bytes for the capability handshake, 32 for calls and events), then the
//! body.

use crate::error::ProtoError;
use crate::reflect::{V0Struct, djb2};

/// Marker word in the raw header of every capability handshake, both directions.
pub const MARKER: u32 = 0xff75_3234;

/// The identity block both sides exchange: supported capability ids and an endpoint identity.
#[derive(Clone, PartialEq, Eq)]
pub struct Capabilities {
    pub ids: Vec<u32>,
    pub system_id: u64,
    pub process_id: u32,
    pub transport_name: Vec<u8>,
}

// The system id identifies this installation's session to the peer: keep it out of logs.
impl std::fmt::Debug for Capabilities {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Capabilities")
            .field("ids", &self.ids)
            .field("transport_name_len", &self.transport_name.len())
            .finish_non_exhaustive()
    }
}

impl Capabilities {
    /// The confirmation carries only ids; the endpoint identity stays empty.
    pub fn ids_only(ids: Vec<u32>) -> Self {
        Self {
            ids,
            system_id: 0,
            process_id: 0,
            transport_name: Vec::new(),
        }
    }

    pub fn identity(&self) -> (u64, u32, &[u8]) {
        (self.system_id, self.process_id, &self.transport_name)
    }

    /// Serialise: a doubled one-byte length, the id count and ids, system and process id, and a
    /// length-prefixed name. `None` if a list is too long for its one-byte length.
    pub fn encode(&self) -> Option<Vec<u8>> {
        let mut fields = vec![u8::try_from(self.ids.len()).ok()?];
        for id in &self.ids {
            fields.extend_from_slice(&id.to_le_bytes());
        }
        fields.extend_from_slice(&self.system_id.to_le_bytes());
        fields.extend_from_slice(&self.process_id.to_le_bytes());
        fields.push(u8::try_from(self.transport_name.len()).ok()?);
        fields.extend_from_slice(&self.transport_name);
        let doubled = u8::try_from(fields.len() * 2).ok()?;
        let mut out = vec![doubled];
        out.extend(fields);
        Some(out)
    }

    pub fn decode(body: &[u8]) -> Option<Self> {
        if body.len() < 15 || usize::from(body[0]) != 2 * (body.len() - 1) {
            return None;
        }
        let count = usize::from(body[1]);
        let identity = 2 + count * 4;
        let name_at = identity + 12;
        if name_at >= body.len() || body.len() != name_at + 1 + usize::from(body[name_at]) {
            return None;
        }
        let ids = body[2..identity]
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().expect("4 bytes")))
            .collect();
        Some(Self {
            ids,
            system_id: u64::from_le_bytes(body[identity..identity + 8].try_into().expect("8")),
            process_id: u32::from_le_bytes(
                body[identity + 8..identity + 12].try_into().expect("4"),
            ),
            transport_name: body[name_at + 1..].to_vec(),
        })
    }
}

/// Size of the prefix before the raw header.
pub const PREFIX: usize = 18;
/// Size of a call or event header.
pub const CALL_HEADER: usize = 32;
/// Size of a capability handshake header.
pub const HANDSHAKE_HEADER: usize = 8;
const CALL_LENGTH_BYTE: u8 = 0x3e;

/// Header kinds of 32-byte headers.
pub const KIND_LOOKUP: u32 = 1;
pub const KIND_CALL: u32 = 2;
pub const KIND_EVENT: u32 = 11;
pub const KIND_SETUP_BUFFER_STREAM: u32 = 15;

/// One RUNTIMEIPC message: raw header and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub header: Vec<u8>,
    pub body: Vec<u8>,
}

impl Packet {
    pub fn encode(&self) -> Vec<u8> {
        let mut a = Vec::with_capacity(PREFIX + self.header.len() + self.body.len());
        a.extend_from_slice(&[0, 0]);
        a.extend_from_slice(&(self.header.len() as u32).to_le_bytes());
        a.extend_from_slice(&0u32.to_le_bytes());
        a.extend_from_slice(&(self.body.len() as u64).to_le_bytes());
        a.extend_from_slice(&self.header);
        a.extend_from_slice(&self.body);
        a
    }

    /// Splits a commlib body; the sizes in the prefix must match it exactly.
    pub fn decode(b: &[u8]) -> Result<Self, ProtoError> {
        if b.len() < PREFIX {
            return Err(ProtoError::Truncated {
                what: "RUNTIMEIPC prefix",
                needed: PREFIX,
                have: b.len(),
            });
        }
        let header_len = u32::from_le_bytes(b[2..6].try_into().expect("4 bytes")) as usize;
        let body_len = u64::from_le_bytes(b[10..18].try_into().expect("8 bytes"));
        let total = (PREFIX as u64)
            .checked_add(header_len as u64)
            .and_then(|n| n.checked_add(body_len));
        if total != Some(b.len() as u64) {
            return Err(ProtoError::Invalid {
                what: "RUNTIMEIPC prefix",
                detail: format!(
                    "header {header_len} + body {body_len} does not fill {} bytes",
                    b.len() - PREFIX
                ),
            });
        }
        let h_end = PREFIX + header_len;
        Ok(Self {
            header: b[PREFIX..h_end].to_vec(),
            body: b[h_end..].to_vec(),
        })
    }

    /// The handshake kind (1 offer, 2 answer, 3 confirm) of an 8-byte handshake header.
    pub fn handshake_kind(&self) -> Option<u16> {
        let h = &self.header;
        (h.len() == HANDSHAKE_HEADER
            && h[0..4] == MARKER.to_le_bytes()
            && h[4..6] == 2u16.to_le_bytes())
        .then(|| u16::from_le_bytes([h[6], h[7]]))
    }

    /// The fields of a 32-byte call or event header whose size field matches the body.
    pub fn call(&self) -> Option<CallHeader> {
        let h = &self.header;
        if h.len() != CALL_HEADER || h[0] != CALL_LENGTH_BYTE || h[17] != 0 {
            return None;
        }
        let u32_at = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().expect("4 bytes"));
        if u32_at(5) as usize != self.body.len() {
            return None;
        }
        Some(CallHeader {
            kind: u32_at(1),
            method: u32_at(22),
            from_server: h[27] == 1,
        })
    }
}

/// The fields of a call or event header used here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallHeader {
    pub kind: u32,
    /// `djb2` of the method or event name.
    pub method: u32,
    /// Byte 27: set on messages from the server side (replies and events).
    pub from_server: bool,
}

/// Encodes a capability block with a varint length (Disco transport names are longer than the
/// one-byte length of the older streaming connection allows). Fields as in
/// [`Capabilities::encode`]. `None` if a list does not fit its one-byte count.
pub fn encode_capabilities(caps: &Capabilities) -> Option<Vec<u8>> {
    let mut fields = vec![u8::try_from(caps.ids.len()).ok()?];
    for id in &caps.ids {
        fields.extend_from_slice(&id.to_le_bytes());
    }
    fields.extend_from_slice(&caps.system_id.to_le_bytes());
    fields.extend_from_slice(&caps.process_id.to_le_bytes());
    fields.push(u8::try_from(caps.transport_name.len()).ok()?);
    fields.extend_from_slice(&caps.transport_name);
    let mut out = Vec::with_capacity(fields.len() + 2);
    put_varint(&mut out, (fields.len() as u64) * 2);
    out.extend(fields);
    Some(out)
}

/// Decodes a capability block with a varint length.
pub fn decode_capabilities(body: &[u8]) -> Option<Capabilities> {
    let mut i = 0;
    let len = varint(body, &mut i).ok()?;
    if len % 2 != 0 || body.len().checked_sub(i)? as u64 != len / 2 {
        return None;
    }
    let f = &body[i..];
    let count = usize::from(*f.first()?);
    let identity = 1 + count * 4;
    let name_at = identity + 12;
    if f.len() != name_at.checked_add(1)? + usize::from(*f.get(name_at)?) {
        return None;
    }
    Some(Capabilities {
        ids: f[1..identity]
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().expect("4 bytes")))
            .collect(),
        system_id: u64::from_le_bytes(f[identity..identity + 8].try_into().ok()?),
        process_id: u32::from_le_bytes(f[identity + 8..identity + 12].try_into().ok()?),
        transport_name: f[name_at + 1..].to_vec(),
    })
}

/// A capability handshake message (offer, answer or confirmation).
pub fn handshake(kind: u16, caps: &Capabilities) -> Option<Packet> {
    let mut header = MARKER.to_le_bytes().to_vec();
    header.extend_from_slice(&2u16.to_le_bytes());
    header.extend_from_slice(&kind.to_le_bytes());
    Some(Packet {
        header,
        body: encode_capabilities(caps)?,
    })
}

/// A header for an answer to `request` (or an event on its handle): the request's header with
/// the body size, optionally a new kind and method, and the server-side flag set.
fn answer_header(request: &Packet, kind: Option<u32>, method: Option<u32>, body: &[u8]) -> Vec<u8> {
    let mut h = request.header.clone();
    if let Some(k) = kind {
        h[1..5].copy_from_slice(&k.to_le_bytes());
    }
    h[5..9].copy_from_slice(&(body.len() as u32).to_le_bytes());
    if let Some(m) = method {
        h[22..26].copy_from_slice(&m.to_le_bytes());
    }
    h[27] = 1;
    h
}

fn require_call(request: &Packet, kind: u32) -> Result<CallHeader, ProtoError> {
    match request.call() {
        Some(c) if c.kind == kind => Ok(c),
        _ => Err(ProtoError::Invalid {
            what: "RUNTIMEIPC request",
            detail: format!("expected a kind {kind} call header"),
        }),
    }
}

/// Answer to a lookup (kind 1): `ConnectToRemoteServerResponse { bool Success = 1 }`.
pub fn lookup_reply(request: &Packet) -> Result<Packet, ProtoError> {
    require_call(request, KIND_LOOKUP)?;
    let mut s = V0Struct::new();
    s.raw("bool", "Success", &[1]);
    let body = s.body();
    Ok(Packet {
        header: answer_header(request, None, None, &body),
        body,
    })
}

/// A call's body: version, method and request type, and the version-0 records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call<'a> {
    pub version: u16,
    pub method: u32,
    pub request_type: u32,
    pub records: &'a [u8],
}

fn call_body_offset(version: u16) -> usize {
    // A flags byte follows the version from version 5 on.
    if version > 4 { 3 } else { 2 }
}

/// Parses a call body (kind 2).
pub fn parse_call(body: &[u8]) -> Result<Call<'_>, ProtoError> {
    let version = u16::from_le_bytes(
        body.get(0..2)
            .ok_or(ProtoError::Truncated {
                what: "call body",
                needed: 2,
                have: body.len(),
            })?
            .try_into()
            .expect("2 bytes"),
    );
    let at = call_body_offset(version);
    let need = at + 8;
    if body.len() < need {
        return Err(ProtoError::Truncated {
            what: "call body",
            needed: need,
            have: body.len(),
        });
    }
    let u32_at = |i: usize| u32::from_le_bytes(body[i..i + 4].try_into().expect("4 bytes"));
    Ok(Call {
        version,
        method: u32_at(at),
        request_type: u32_at(at + 4),
        records: &body[need..],
    })
}

/// The response type name for a method: the name with its first letter capitalised, then
/// `Response`. `sessionInviteOkAck` is the observed exception (kept lower case).
pub fn response_type(method_name: &str) -> String {
    let mut t = String::with_capacity(method_name.len() + 8);
    if method_name == "sessionInviteOkAck" {
        t.push_str(method_name);
    } else {
        let mut chars = method_name.chars();
        if let Some(c) = chars.next() {
            t.extend(c.to_uppercase());
        }
        t.push_str(chars.as_str());
    }
    t.push_str("Response");
    t
}

/// Successful reply to a call (kind 2): `<Method>Response { bool success = 1 }`, with the
/// version (and flags byte) of the request.
pub fn call_success_reply(request: &Packet, method_name: &str) -> Result<Packet, ProtoError> {
    require_call(request, KIND_CALL)?;
    let call = parse_call(&request.body)?;
    let at = call_body_offset(call.version);
    let mut body = request.body[..2].to_vec();
    if at == 3 {
        body.push(0);
    }
    body.extend_from_slice(&djb2(&response_type(method_name)).to_le_bytes());
    let mut s = V0Struct::new();
    s.raw("bool", "success", &[1]);
    body.extend(s.body());
    Ok(Packet {
        header: answer_header(request, None, None, &body),
        body,
    })
}

/// An event (kind 11) on the handle of the client's call `on`: `u16 1, djb2(event),
/// djb2(payload type)`, then the payload's records.
pub fn event(
    on: &Packet,
    event: &str,
    payload_type: &str,
    payload: &V0Struct,
) -> Result<Packet, ProtoError> {
    if on.call().is_none() {
        return Err(ProtoError::Invalid {
            what: "RUNTIMEIPC event",
            detail: "needs a 32-byte call header to take the handle from".into(),
        });
    }
    let mut body = 1u16.to_le_bytes().to_vec();
    body.extend_from_slice(&djb2(event).to_le_bytes());
    body.extend_from_slice(&djb2(payload_type).to_le_bytes());
    body.extend(payload.body());
    Ok(Packet {
        header: answer_header(on, Some(KIND_EVENT), Some(djb2(event)), &body),
        body,
    })
}

/// A `SetupBufferStream` request (kind 15), in the compact encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupBufferStream {
    pub client: String,
    pub server: String,
    pub stream: String,
    /// The `createParms` struct, header included, as sent.
    pub create_parms: Vec<u8>,
}

fn varint(b: &[u8], i: &mut usize) -> Result<u64, ProtoError> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let c = *b.get(*i).ok_or(ProtoError::Truncated {
            what: "varint",
            needed: *i + 1,
            have: b.len(),
        })?;
        *i += 1;
        v |= u64::from(c & 0x7f) << shift;
        if c & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err(ProtoError::Invalid {
        what: "varint",
        detail: "longer than 10 bytes".into(),
    })
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let c = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(c);
            return;
        }
        out.push(c | 0x80);
    }
}

fn take<'a>(
    b: &'a [u8],
    i: &mut usize,
    n: usize,
    what: &'static str,
) -> Result<&'a [u8], ProtoError> {
    let end = i
        .checked_add(n)
        .filter(|&e| e <= b.len())
        .ok_or(ProtoError::Truncated {
            what,
            needed: i.saturating_add(n),
            have: b.len(),
        })?;
    let s = &b[*i..end];
    *i = end;
    Ok(s)
}

/// Parses a `SetupBufferStream` request body: a struct header, three strings and `createParms`.
pub fn parse_setup_buffer_stream(body: &[u8]) -> Result<SetupBufferStream, ProtoError> {
    let mut i = 0;
    varint(body, &mut i)?;
    let mut strs = Vec::with_capacity(3);
    for _ in 0..3 {
        let n = varint(body, &mut i)? as usize;
        let s = take(body, &mut i, n, "SetupBufferStream name")?;
        strs.push(String::from_utf8_lossy(s).into_owned());
    }
    let start = i;
    let len = (varint(body, &mut i)? >> 1) as usize;
    take(body, &mut i, len, "SetupBufferStream createParms")?;
    let mut strs = strs.into_iter();
    Ok(SetupBufferStream {
        client: strs.next().expect("3 names"),
        server: strs.next().expect("3 names"),
        stream: strs.next().expect("3 names"),
        create_parms: body[start..i].to_vec(),
    })
}

/// Reply to a `SetupBufferStream` request: the stream name, its handle (`djb2` of the name),
/// `createParms` echoed and a local unique id, as one compact struct.
pub fn setup_buffer_stream_reply(
    request: &Packet,
    setup: &SetupBufferStream,
    local_unique_id: u32,
) -> Result<Packet, ProtoError> {
    require_call(request, KIND_SETUP_BUFFER_STREAM)?;
    let name = setup.stream.as_bytes();
    let mut inner = Vec::new();
    put_varint(&mut inner, name.len() as u64);
    inner.extend_from_slice(name);
    inner.extend_from_slice(&djb2(&setup.stream).to_le_bytes());
    inner.extend_from_slice(&setup.create_parms);
    inner.extend_from_slice(&local_unique_id.to_le_bytes());
    let mut body = Vec::new();
    put_varint(&mut body, (inner.len() as u64) << 1);
    body.extend(inner);
    Ok(Packet {
        header: answer_header(request, None, None, &body),
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reflect::{v0_find, v0_records};

    fn call_packet(kind: u32, method: u32, body: Vec<u8>) -> Packet {
        let mut h = vec![0u8; CALL_HEADER];
        h[0] = CALL_LENGTH_BYTE;
        h[1..5].copy_from_slice(&kind.to_le_bytes());
        h[5..9].copy_from_slice(&(body.len() as u32).to_le_bytes());
        h[9..17].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        h[18..22].copy_from_slice(&7u32.to_le_bytes());
        h[22..26].copy_from_slice(&method.to_le_bytes());
        Packet { header: h, body }
    }

    #[test]
    fn packet_round_trips_and_checks_sizes() {
        let p = call_packet(KIND_CALL, 5, vec![1, 2, 3]);
        let wire = p.encode();
        assert_eq!(&wire[..2], &[0, 0]);
        assert_eq!(&wire[2..6], &32u32.to_le_bytes());
        assert_eq!(&wire[10..18], &3u64.to_le_bytes());
        assert_eq!(Packet::decode(&wire).unwrap(), p);
        assert!(Packet::decode(&wire[..wire.len() - 1]).is_err());
        assert!(Packet::decode(&wire[..10]).is_err());
        let c = p.call().unwrap();
        assert_eq!((c.kind, c.method, c.from_server), (KIND_CALL, 5, false));
    }

    #[test]
    fn handshake_header() {
        let caps = Capabilities::ids_only(vec![1, 2]);
        let p = handshake(2, &caps).unwrap();
        assert_eq!(p.header.len(), 8);
        assert_eq!(p.handshake_kind(), Some(2));
        assert_eq!(decode_capabilities(&p.body).unwrap().ids, vec![1, 2]);
        // A long transport name needs a two-byte length.
        let long = Capabilities {
            ids: vec![2, 5, 4, 3, 6, 1],
            system_id: 9,
            process_id: 8,
            transport_name: vec![b'x'; 54],
        };
        let b = encode_capabilities(&long).unwrap();
        assert_eq!(&b[..2], &[0xb8, 0x01]);
        assert_eq!(decode_capabilities(&b), Some(long));
        assert_eq!(decode_capabilities(&b[..b.len() - 1]), None);
        assert_eq!(call_packet(1, 0, vec![]).handshake_kind(), None);
    }

    #[test]
    fn response_type_names() {
        assert_eq!(
            response_type("notifyClientIsReady"),
            "NotifyClientIsReadyResponse"
        );
        assert_eq!(
            response_type("sessionInviteOkAck"),
            "sessionInviteOkAckResponse"
        );
    }

    #[test]
    fn call_reply_keeps_handle_and_version() {
        for (version, at) in [(1u16, 2usize), (5, 3)] {
            let mut body = version.to_le_bytes().to_vec();
            if at == 3 {
                body.push(0);
            }
            body.extend(djb2("notifyClientIsReady").to_le_bytes());
            body.extend(0xabcdu32.to_le_bytes());
            body.extend(0u32.to_le_bytes());
            let req = call_packet(KIND_CALL, djb2("notifyClientIsReady"), body);
            let call = parse_call(&req.body).unwrap();
            assert_eq!(call.version, version);
            assert_eq!(call.method, djb2("notifyClientIsReady"));
            assert_eq!(call.request_type, 0xabcd);
            let r = call_success_reply(&req, "notifyClientIsReady").unwrap();
            assert_eq!(&r.header[9..22], &req.header[9..22]);
            assert!(r.call().unwrap().from_server);
            let ty = u32::from_le_bytes(r.body[at..at + 4].try_into().unwrap());
            assert_eq!(ty, djb2("NotifyClientIsReadyResponse"));
            let recs = v0_records(&r.body[at + 4..]).unwrap();
            assert_eq!(v0_find(&recs, "bool", "success"), Some(&[1u8][..]));
        }
        assert!(
            call_success_reply(
                &call_packet(KIND_LOOKUP, 0, vec![1, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
                "x"
            )
            .is_err()
        );
    }

    #[test]
    fn lookup_and_event() {
        let req = call_packet(KIND_LOOKUP, 9, vec![]);
        let r = lookup_reply(&req).unwrap();
        assert_eq!(r.call().unwrap().kind, KIND_LOOKUP);
        assert_eq!(
            v0_find(&v0_records(&r.body).unwrap(), "bool", "Success"),
            Some(&[1u8][..])
        );

        let mut payload = V0Struct::new();
        payload.raw("uint32_t", "width", &3840u32.to_le_bytes());
        let e = event(
            &req,
            "gpuStreamChannelDidCreate",
            "GpuStreamChannelConfig",
            &payload,
        )
        .unwrap();
        let c = e.call().unwrap();
        assert_eq!(c.kind, KIND_EVENT);
        assert_eq!(c.method, djb2("gpuStreamChannelDidCreate"));
        assert!(c.from_server);
        assert_eq!(&e.body[..2], &[1, 0]);
        assert_eq!(
            &e.body[6..10],
            &djb2("GpuStreamChannelConfig").to_le_bytes()
        );
    }

    #[test]
    fn setup_buffer_stream() {
        let mut body = Vec::new();
        let mut inner = Vec::new();
        for s in ["client", "server", "mesh_buffer_stream_channel"] {
            inner.push(s.len() as u8);
            inner.extend(s.as_bytes());
        }
        let parms = [6u8, 1, 2, 3];
        inner.extend(parms);
        inner.extend(9u64.to_le_bytes());
        put_varint(&mut body, (inner.len() as u64) << 1);
        body.extend(inner);
        let setup = parse_setup_buffer_stream(&body).unwrap();
        assert_eq!(setup.stream, "mesh_buffer_stream_channel");
        assert_eq!(setup.create_parms, parms);
        let req = call_packet(KIND_SETUP_BUFFER_STREAM, 0, body);
        let r = setup_buffer_stream_reply(&req, &setup, 1).unwrap();
        let n = setup.stream.len();
        assert_eq!(r.body[0] as usize, (1 + n + 4 + 4 + 4) * 2);
        assert_eq!(&r.body[2..2 + n], setup.stream.as_bytes());
        assert_eq!(&r.body[2 + n..6 + n], &djb2(&setup.stream).to_le_bytes());
        assert_eq!(&r.body[6 + n..10 + n], &parms);
        assert!(parse_setup_buffer_stream(&[4, 9]).is_err());
    }
}
