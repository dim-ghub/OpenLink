//! Typed views over the pairing messages (`docs/protocol/04-control-messages.md` §5). Only fields
//! with established offsets are exposed; everything else stays opaque. Each item marks its layout
//! as verified ([V]: confirmed on the wire or in the headset's code) or inferred ([I]).

use sha2::{Digest, Sha256};

use crate::ProtoError;
use crate::capnp::{Builder, Message};
use crate::pairing_code::VALUE_LEN;

fn missing(what: &'static str, detail: &str) -> ProtoError {
    ProtoError::Invalid {
        what,
        detail: detail.into(),
    }
}

/// Quest -> PC `Invite` (root data7/ptr13). [V] fields: sessionType u16 @0, sessionId u64 @48.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invite {
    pub session_type: u16,
    pub session_id: u64,
}

impl Invite {
    pub fn parse(capnp: &[u8]) -> Result<Self, ProtoError> {
        let root = Message::parse(capnp)?.root()?;
        if root.data_words() < 7 {
            return Err(missing("Invite", "data section shorter than 7 words"));
        }
        Ok(Self {
            session_type: root.u16_at(0),
            session_id: root.u64_at(0x30),
        })
    }
}

/// Quest -> PC `InviteAck` (root data2/ptr2). [V]: ptr0 is the 64-byte client pairing value.
#[derive(Clone, PartialEq, Eq)]
pub struct InviteAck {
    pub client_value: [u8; VALUE_LEN],
}

// The pairing value is secret until pairing completes.
impl std::fmt::Debug for InviteAck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InviteAck { client_value: <redacted> }")
    }
}

impl InviteAck {
    pub fn parse(capnp: &[u8]) -> Result<Self, ProtoError> {
        let root = Message::parse(capnp)?.root()?;
        let list = root
            .byte_list_ptr(0)?
            .ok_or_else(|| missing("InviteAck", "missing client value"))?;
        let client_value = list.try_into().map_err(|_| ProtoError::Invalid {
            what: "InviteAck",
            detail: format!("client value is {} bytes, expected {VALUE_LEN}", list.len()),
        })?;
        Ok(Self { client_value })
    }
}

/// Values in `InviteOk` pointer 1 (`List(UInt16)`). Meaning unknown; sent as observed. [I]
pub const INVITE_OK_PROFILE: [u16; 5] = [1, 3, 2, 4, 8];

/// The `u32` in `InviteOk` pointer 2's one-word struct. Meaning unknown; sent as observed. [I]
pub const INVITE_OK_FLAGS: u32 = 0xffff_fffe;

/// Byte offset of `sessionId` in the `InviteOk` data section (data word 10).
const INVITE_OK_SESSION_ID_OFFSET: usize = 80;

/// PC -> Quest `InviteOk`: root data15/ptr4, 224 bytes with the segment table (240 framed).
///
/// Layout: u16 `sessionType` @0 and u64 `sessionId` @80 in the data words (all other data words
/// are zero); ptr0 = 32-byte `Data` holding the SHA-256 commitment to the server value that
/// `CodeGeneration` later reveals ([V], §6.3: the headset rejects a wrong one); ptr1 =
/// `List(UInt16)` [`INVITE_OK_PROFILE`]; ptr2 = one-word struct [`INVITE_OK_FLAGS`]; ptr3 null.
/// Objects are placed in the official order (list, data, struct). Accepted by a Quest 3.
pub fn build_invite_ok(session_type: u16, session_id: u64, commitment: &[u8; 32]) -> Vec<u8> {
    let mut b = Builder::new(15, 4);
    b.set_u16(0, session_type)
        .set_u64(INVITE_OK_SESSION_ID_OFFSET, session_id)
        .set_u16_list(1, &INVITE_OK_PROFILE)
        .set_bytes(0, commitment)
        .set_u32_struct(2, INVITE_OK_FLAGS);
    b.finish()
}

/// PC -> Quest `CodeGeneration` on the TLS pairing channel (root data2/ptr1, 104-byte body).
/// [V]: ptr0 is the 64-byte server value. [I]: sessionType u16 @0 and sessionId u64 @8 in the
/// data words, by analogy with `Bye`.
pub fn build_code_generation(
    session_type: u16,
    session_id: u64,
    server_value: &[u8; VALUE_LEN],
) -> Vec<u8> {
    let mut b = Builder::new(2, 1);
    b.set_u16(0, session_type)
        .set_u64(8, session_id)
        .set_bytes(0, server_value);
    b.finish()
}

/// Parse the server value out of a TLS-channel `CodeGeneration` (used in tests and tooling).
pub fn parse_code_generation_value(capnp: &[u8]) -> Result<[u8; VALUE_LEN], ProtoError> {
    let root = Message::parse(capnp)?.root()?;
    let list = root
        .byte_list_ptr(0)?
        .ok_or_else(|| missing("CodeGeneration", "missing server value"))?;
    list.try_into().map_err(|_| ProtoError::Invalid {
        what: "CodeGeneration",
        detail: format!("server value is {} bytes, expected {VALUE_LEN}", list.len()),
    })
}

/// SHA-256 commitment to the server value that `InviteOk` carries and the headset
/// checks when `CodeGeneration` arrives (§6.3, [V]).
pub fn server_value_commitment(server_value: &[u8; VALUE_LEN]) -> [u8; 32] {
    Sha256::digest(server_value).into()
}

/// The u16 at `Pairing` data byte 2. Meaning unknown; sent as observed. [I]
pub const PAIRING_MARKER: u16 = 1;

/// PC -> Quest `Pairing` (root data2/ptr0, 48-byte framed). [V]: the u16 at data byte 4 is the
/// launch listener port the headset connects to next (§5.5). Session fields: [I] as above. The
/// u16 at data byte 2 must be [`PAIRING_MARKER`]; the headset answers 0 with `InviteError`.
pub fn build_pairing(session_type: u16, session_id: u64, launch_port: u16) -> Vec<u8> {
    let mut b = Builder::new(2, 0);
    b.set_u16(0, session_type)
        .set_u16(2, PAIRING_MARKER)
        .set_u16(4, launch_port)
        .set_u64(8, session_id);
    b.finish()
}

/// Read the launch port from a `Pairing` message.
pub fn parse_pairing_port(capnp: &[u8]) -> Result<u16, ProtoError> {
    Ok(Message::parse(capnp)?.root()?.u16_at(4))
}

/// `Bye` (either direction, data2/ptr0). [V]: sessionType u16 @0, sessionId u64 @8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bye {
    pub session_type: u16,
    pub session_id: u64,
}

impl Bye {
    pub fn parse(capnp: &[u8]) -> Result<Self, ProtoError> {
        let root = Message::parse(capnp)?.root()?;
        Ok(Self {
            session_type: root.u16_at(0),
            session_id: root.u64_at(8),
        })
    }
}

/// Builds a `Bye` body: sessionType u16 @0, sessionId u64 @8 (data2/ptr0), as the headset sends it.
pub fn build_bye(session_type: u16, session_id: u64) -> Vec<u8> {
    let mut b = Builder::new(2, 0);
    b.set_u16(0, session_type).set_u64(8, session_id);
    b.finish()
}

/// `ProcessRecovered` (data1/ptr0). [V]: sessionId u64 @0. The headset expects this after
/// `PairingAck` or it disconnects (§5).
pub fn build_process_recovered(session_id: u64) -> Vec<u8> {
    let mut b = Builder::new(1, 0);
    b.set_u64(0, session_id);
    b.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::ControlMessage;
    use crate::control::MessageType;

    fn value(seed: u8) -> [u8; VALUE_LEN] {
        std::array::from_fn(|i| seed.wrapping_add(i as u8))
    }

    #[test]
    fn invite_ok_has_the_official_shape() {
        let commitment: [u8; 32] = std::array::from_fn(|i| i as u8);
        let bytes = build_invite_ok(1, 0x1122_3344_5566_7788, &commitment);
        assert_eq!(bytes.len(), 224, "240 bytes once framed");
        let w = |i: usize| u64::from_le_bytes(bytes[8 + i * 8..16 + i * 8].try_into().unwrap());
        assert_eq!(&bytes[..8], &[0, 0, 0, 0, 27, 0, 0, 0]);
        assert_eq!(w(0), 0x0004_000f_0000_0000, "root: data 15, ptrs 4");
        assert_eq!(w(1), 1, "sessionType");
        assert_eq!(w(11), 0x1122_3344_5566_7788, "sessionId, segment word 11");
        assert_eq!(
            w(16),
            0x0000_0102_0000_0015,
            "ptr0: 32-byte list, 5 words on"
        );
        assert_eq!(w(17), 0x0000_002b_0000_0009, "ptr1: 5 x u16, 2 words on");
        assert_eq!(
            w(18),
            0x0000_0001_0000_001c,
            "ptr2: 1-word struct, 7 words on"
        );
        assert_eq!(w(19), 0, "ptr3 null");
        assert_eq!(w(20), 0x0004_0002_0003_0001);
        assert_eq!(w(21), 8);
        assert_eq!(&bytes[8 + 22 * 8..8 + 26 * 8], &commitment);
        assert_eq!(w(26), 0xffff_fffe);
    }

    #[test]
    fn invite_ok_round_trips_through_the_reader() {
        let commitment = server_value_commitment(&value(9));
        let bytes = build_invite_ok(1, 77, &commitment);
        let root = Message::parse(&bytes).unwrap().root().unwrap();
        assert_eq!((root.data_words(), root.pointer_count()), (15, 4));
        assert_eq!((root.u16_at(0), root.u64_at(80)), (1, 77));
        assert_eq!(root.byte_list_ptr(0).unwrap().unwrap(), &commitment);
        assert_eq!(
            root.struct_ptr(2).unwrap().unwrap().u32_at(0),
            INVITE_OK_FLAGS
        );
        assert!(root.struct_ptr(3).unwrap().is_none());
    }

    #[test]
    fn code_generation_has_documented_size_and_round_trips() {
        let v = value(3);
        let body = build_code_generation(1, 0xdead_beef_0102, &v);
        assert_eq!(
            body.len(),
            104,
            "104-byte body documented in note 11 section 24"
        );
        assert_eq!(parse_code_generation_value(&body).unwrap(), v);
    }

    #[test]
    fn pairing_and_process_recovered_have_documented_sizes() {
        assert_eq!(build_pairing(1, 7, 52161).len(), 32); // 48 framed, note 19
        let w = |i: usize| {
            u64::from_le_bytes(
                build_pairing(1, 7, 52161)[8 + i * 8..16 + i * 8]
                    .try_into()
                    .unwrap(),
            )
        };
        assert_eq!(w(0), 0x0000_0002_0000_0000, "root: data 2, ptrs 0");
        assert_eq!(w(1), 0x0000_cbc1_0001_0001, "type 1, marker 1, port 52161");
        assert_eq!(w(2), 7, "sessionId");
        assert_eq!(build_process_recovered(7).len(), 24);
        assert_eq!(
            parse_pairing_port(&build_pairing(1, 7, 52161)).unwrap(),
            52161
        );
        let framed = ControlMessage {
            field0: 0x0110,
            field1: crate::control::frame_words(build_pairing(1, 7, 52161).len()),
            seq: 2,
            message_type: MessageType::Pairing,
            capnp: build_pairing(1, 7, 52161),
        }
        .encode()
        .unwrap();
        assert_eq!(framed.len(), 48);
    }

    #[test]
    fn built_bye_reads_back() {
        assert_eq!(
            Bye::parse(&build_bye(1, 0x0102_0304_0506_0708)).unwrap(),
            Bye {
                session_type: 1,
                session_id: 0x0102_0304_0506_0708
            }
        );
    }

    #[test]
    fn bye_and_invite_read_documented_offsets() {
        let mut b = Builder::new(2, 0);
        b.set_u16(0, 5).set_u64(8, 99);
        assert_eq!(
            Bye::parse(&b.finish()).unwrap(),
            Bye {
                session_type: 5,
                session_id: 99
            }
        );
        let mut b = Builder::new(7, 13);
        b.set_u16(0, 1).set_u64(0x30, 0xabcdef);
        assert_eq!(
            Invite::parse(&b.finish()).unwrap(),
            Invite {
                session_type: 1,
                session_id: 0xabcdef
            }
        );
        assert!(Invite::parse(&Builder::new(2, 0).finish()).is_err());
    }

    #[test]
    fn invite_ack_requires_exactly_64_byte_value_and_hides_it() {
        let v = value(9);
        let mut b = Builder::new(2, 2);
        b.set_bytes(0, &v);
        let ack = InviteAck::parse(&b.finish()).unwrap();
        assert_eq!(ack.client_value, v);
        assert!(!format!("{ack:?}").contains('9') || format!("{ack:?}").contains("redacted"));
        let mut b = Builder::new(2, 2);
        b.set_bytes(0, &v[..63]);
        assert!(InviteAck::parse(&b.finish()).is_err());
        assert!(InviteAck::parse(&Builder::new(2, 2).finish()).is_err()); // null pointer
    }

    #[test]
    fn commitment_is_sha256_and_pins_channel_ids() {
        // SHA-256 of 64 zero bytes (well-known value).
        let hex: String = server_value_commitment(&[0; 64])
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            hex,
            "f5a5fd42d16a20302798ef6ed309979b43003d2320d9f0e8ea9831a92759fb4b"
        );
        // The header word count equals the frame length in words (0x3b for InviteOk, 0x0b for Pairing).
        assert_eq!(crate::control::frame_words(224), 0x3b);
        assert_eq!(crate::control::frame_words(32), 0x0b);
        assert_eq!(crate::control::frame_words(1096), 0x115);
    }

    #[test]
    fn end_to_end_code_derivation_from_parsed_messages() {
        let client = value(1);
        let server = value(2);
        let mut b = Builder::new(2, 2);
        b.set_bytes(0, &client);
        let ack = InviteAck::parse(&b.finish()).unwrap();
        let from_wire = parse_code_generation_value(&build_code_generation(1, 1, &server)).unwrap();
        let a = crate::pairing_code::ConfirmationCode::compute(
            &[1; 32],
            &[2; 32],
            &ack.client_value,
            &from_wire,
        )
        .unwrap();
        let b2 =
            crate::pairing_code::ConfirmationCode::compute(&[1; 32], &[2; 32], &client, &server)
                .unwrap();
        assert_eq!(a, b2);
    }
}
