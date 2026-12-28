//! Disco picture packets and the stream-channel envelope.
//!
//! Layouts: `docs/protocol/08-disco.md` (Session, steps 7 and 8). Verification: packets built
//! this way, carrying `XrsFrameData` metadata (`reflect::frame_data`) and HEVC pictures, were shown
//! by one Quest 3 (December 2026 firmware) at 72 Hz from a scratch test server; tests use
//! hand-built values.

use crate::error::ProtoError;

/// Zero bytes before every payload on a stream channel's topic.
pub const CHANNEL_PREFIX: usize = 22;

const FLAG_METADATA: u16 = 0x01;
const FLAGS_BASE: u16 = 0x04 | 0x08 | 0x10 | 0x80;
const FLAGS_CONFIG: u16 = 0x200 | 0x400;

/// A payload as sent on a stream channel's topic (mesh, tracking and so on): 22 zero bytes first.
pub fn channel_payload(payload: &[u8]) -> Vec<u8> {
    let mut a = vec![0u8; CHANNEL_PREFIX];
    a.extend_from_slice(payload);
    a
}

/// The payload of a message received on a stream channel's topic, if it has the zero prefix.
pub fn channel_body(message: &[u8]) -> Option<&[u8]> {
    let (head, rest) = message.split_at_checked(CHANNEL_PREFIX)?;
    head.iter().all(|&b| b == 0).then_some(rest)
}

/// Whether a message on a stream channel's topic is its 30-byte opening handshake, which the PC
/// echoes unchanged.
pub fn is_channel_handshake(message: &[u8]) -> bool {
    message.len() == 30 && message[..18].iter().all(|&b| b == 0) && message[18..20] == [3, 0]
}

fn put_leb(out: &mut Vec<u8>, mut v: u64) {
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

/// The picture configuration sent with each packet: six Thrift-compact `i32` fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureConfig {
    pub width: i32,
    pub height: i32,
}

impl PictureConfig {
    /// `0, width, height, 2, 2, 1`, as shown on hardware. The meaning of the fixed fields is
    /// unknown.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for v in [0, self.width, self.height, 2, 2, 1] {
            out.push((1 << 4) | 5);
            put_leb(&mut out, u64::from(((v << 1) ^ (v >> 31)) as u32));
        }
        out.push(0);
        out
    }
}

/// One picture packet for the picture channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture<'a> {
    pub frame_id: u64,
    /// The packet's number within the picture (0 for an unsplit picture). The headset discards
    /// a packet numbered over 2048 (seen in its code and on hardware).
    pub packet: u64,
    /// Presentation time in nanoseconds.
    pub timestamp_ns: u64,
    /// The metadata section (`u32 0` and an `XrsFrameData` message), or empty for none.
    pub metadata: &'a [u8],
    pub config: Option<PictureConfig>,
    /// One HEVC access unit, Annex B, bottom-up picture.
    pub access_unit: &'a [u8],
}

impl Picture<'_> {
    /// `u8 0, u8 0, u8 header length, u16le flags`, the LEB128 header fields, metadata and the
    /// access unit. Unfragmented (fragment count 0).
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        let mut flags = FLAGS_BASE;
        let mut fields = Vec::new();
        put_leb(&mut fields, self.frame_id);
        put_leb(&mut fields, self.packet);
        put_leb(&mut fields, self.timestamp_ns);
        put_leb(&mut fields, 0);
        if !self.metadata.is_empty() {
            flags |= FLAG_METADATA;
            put_leb(&mut fields, self.metadata.len() as u64);
        }
        if let Some(c) = self.config {
            flags |= FLAGS_CONFIG;
            let cfg = c.encode();
            put_leb(&mut fields, 1);
            put_leb(&mut fields, cfg.len() as u64);
            fields.extend(cfg);
        }
        let header_len = u8::try_from(fields.len() + 3).map_err(|_| ProtoError::Invalid {
            what: "picture header",
            detail: format!("{} header bytes do not fit the length byte", fields.len()),
        })?;
        let mut out =
            Vec::with_capacity(5 + fields.len() + self.metadata.len() + self.access_unit.len());
        out.extend_from_slice(&[0, 0, header_len]);
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend(fields);
        out.extend_from_slice(self.metadata);
        out.extend_from_slice(self.access_unit);
        Ok(out)
    }
}

/// The metadata section for a packet: the 4-byte zero chunk header, then the message.
pub fn metadata_section(frame_data_message: &[u8]) -> Vec<u8> {
    let mut m = 0u32.to_le_bytes().to_vec();
    m.extend_from_slice(frame_data_message);
    m
}

/// Splits an Annex B HEVC stream into access units: at each access unit delimiter (NAL type 35)
/// if the stream has them, else at each video parameter set (type 32, which starts every
/// keyframe). A stream with neither is one unit.
pub fn split_access_units(stream: &[u8]) -> Vec<&[u8]> {
    let starts_of = |nal: u8| -> Vec<usize> {
        (0..stream.len().saturating_sub(4))
            .filter(|&i| stream[i..i + 4] == [0, 0, 0, 1] && (stream[i + 4] >> 1) & 0x3f == nal)
            .collect()
    };
    let mut starts = starts_of(35);
    if starts.is_empty() {
        starts = starts_of(32);
    }
    if starts.is_empty() {
        return if stream.is_empty() {
            Vec::new()
        } else {
            vec![stream]
        };
    }
    starts[0] = 0;
    starts
        .iter()
        .enumerate()
        .map(|(k, &a)| &stream[a..*starts.get(k + 1).unwrap_or(&stream.len())])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_envelope() {
        let p = channel_payload(&[5, 6]);
        assert_eq!(p.len(), 24);
        assert_eq!(channel_body(&p), Some(&[5u8, 6][..]));
        let mut bad = p.clone();
        bad[3] = 1;
        assert_eq!(channel_body(&bad), None);
        assert_eq!(channel_body(&[0; 5]), None);
        let mut hs = vec![0u8; 30];
        hs[18] = 3;
        assert!(is_channel_handshake(&hs));
        hs[18] = 4;
        assert!(!is_channel_handshake(&hs));
    }

    #[test]
    fn access_units() {
        let vps = [0u8, 0, 0, 1, 0x40, 1];
        let slice = [0u8, 0, 0, 1, 0x26, 1, 9];
        let aud = [0u8, 0, 0, 1, 0x46, 1, 0x50];
        let s = [&vps[..], &slice, &vps, &slice].concat();
        let u = split_access_units(&s);
        assert_eq!(u.len(), 2);
        assert_eq!(u[0], &s[..13]);
        let p = [&aud[..], &vps, &slice, &aud, &slice, &aud, &slice].concat();
        assert_eq!(split_access_units(&p).len(), 3);
        assert_eq!(split_access_units(&slice).len(), 1);
        assert!(split_access_units(&[]).is_empty());
    }

    #[test]
    fn config_is_thrift_compact() {
        let c = PictureConfig {
            width: 3840,
            height: 1920,
        }
        .encode();
        // field header 0x15, zigzag(0) = 0; zigzag(3840) = 7680 = 0x80 0x3c; zigzag(1) = 2 last.
        assert_eq!(&c[..5], &[0x15, 0, 0x15, 0x80, 0x3c]);
        assert_eq!(&c[c.len() - 3..], &[0x15, 2, 0]);
        assert_eq!(c.last(), Some(&0));
    }

    #[test]
    fn picture_layout() {
        let meta = metadata_section(&[1, 0, 9, 9, 9, 9]);
        let pic = Picture {
            frame_id: 200,
            packet: 3,
            timestamp_ns: 1,
            metadata: &meta,
            config: Some(PictureConfig {
                width: 64,
                height: 32,
            }),
            access_unit: &[0, 0, 0, 1, 0x40],
        };
        let b = pic.encode().unwrap();
        let flags = u16::from_le_bytes([b[3], b[4]]);
        assert_eq!(flags, 0x04 | 0x08 | 0x10 | 0x80 | 0x01 | 0x600);
        // frame id 200 = c8 01, then 3, 1, 0, metadata length 10, config count 1.
        assert_eq!(&b[5..12], &[0xc8, 1, 3, 1, 0, 10, 1]);
        let hl = usize::from(b[2]);
        assert_eq!(&b[hl + 2..hl + 12], &meta[..]);
        assert!(b.ends_with(&[0, 0, 0, 1, 0x40]));

        let bare = Picture {
            metadata: &[],
            config: None,
            ..pic
        }
        .encode()
        .unwrap();
        assert_eq!(bare[2], 3 + 5);
        assert_eq!(u16::from_le_bytes([bare[3], bare[4]]), 0x9c);
    }
}
