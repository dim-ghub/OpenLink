//! Audio on the Disco audio stream channel (`AudioChannel`): one `::xrs::XrsAudio` message
//! (version 2) per block.
//!
//! Layout (`docs/protocol/08-disco.md`, "Audio"): `buffer` (a byte vector: varint length, then
//! the samples), `bufferSize` (`u64`, the same length), `timestampSteadyClockNanosecondsSinceEpoch`
//! (`u64`, the sender's steady clock). The headset's microphone sends 10 ms blocks of 48 kHz
//! mono signed 16-bit samples this way (checked on one Quest 3).

use crate::error::ProtoError;
use crate::reflect::{V2Reader, put_v2_struct, put_varint};

/// One audio block received from the headset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioBlock<'a> {
    /// Raw sample bytes.
    pub samples: &'a [u8],
    /// The sender's steady clock, in nanoseconds.
    pub timestamp_ns: u64,
}

/// Decodes one `XrsAudio` message (the channel payload after its prefix).
pub fn parse_audio(body: &[u8]) -> Result<AudioBlock<'_>, ProtoError> {
    let mut top = V2Reader::new(body);
    let mut s = top.struct_body()?;
    let n = s.varint()? as usize;
    let samples = s.bytes(n)?;
    let size = u64::from_le_bytes(s.bytes(8)?.try_into().expect("8 bytes"));
    if size != n as u64 {
        return Err(ProtoError::Invalid {
            what: "XrsAudio",
            detail: format!("bufferSize {size} for {n} bytes"),
        });
    }
    let timestamp_ns = u64::from_le_bytes(s.bytes(8)?.try_into().expect("8 bytes"));
    Ok(AudioBlock {
        samples,
        timestamp_ns,
    })
}

/// Encodes one `XrsAudio` message carrying `samples`.
pub fn audio_message(samples: &[u8], timestamp_ns: u64) -> Vec<u8> {
    let mut f = Vec::with_capacity(samples.len() + 24);
    put_varint(&mut f, samples.len() as u32);
    f.extend_from_slice(samples);
    f.extend((samples.len() as u64).to_le_bytes());
    f.extend(timestamp_ns.to_le_bytes());
    let mut out = Vec::with_capacity(f.len() + 4);
    put_v2_struct(&mut out, &f);
    out
}

/// The peak of a block of signed 16-bit little-endian samples, from 0 to 1.
pub fn peak_i16(samples: &[u8]) -> f32 {
    samples
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
        .max()
        .map_or(0.0, |p| f32::from(p) / 32768.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphone_block_layout() {
        // The shape seen on hardware: a 978-byte struct holding 960 sample bytes.
        let samples = vec![0u8; 960];
        let m = audio_message(&samples, 77);
        assert_eq!(&m[..4], &[0xa4, 0x0f, 0xc0, 0x07]);
        assert_eq!(m.len(), 2 + 978);
        let b = parse_audio(&m).unwrap();
        assert_eq!(b.samples.len(), 960);
        assert_eq!(b.timestamp_ns, 77);
    }

    #[test]
    fn rejects_a_size_mismatch() {
        let mut m = audio_message(&[1, 2, 3, 4], 0);
        let at = m.len() - 16;
        m[at] = 9;
        assert!(parse_audio(&m).is_err());
        assert!(parse_audio(&m[..5]).is_err());
    }

    #[test]
    fn peak() {
        let s: Vec<u8> = [0i16, -16384, 100]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(peak_i16(&s), 0.5);
        assert_eq!(peak_i16(&[]), 0.0);
    }
}
