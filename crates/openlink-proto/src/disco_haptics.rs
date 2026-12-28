//! Controller vibration for the Disco haptics stream channel (`HapticChannel`): one
//! `::xrs::XrsHapticData` message (version 2) per command.
//!
//! Layout, from the headset's type tables (`docs/protocol/08-disco.md`, "Haptics"):
//!
//! - `XrsHapticData`: `haptic` (`XrsHaptic`), then `pSamples` (`XrsHapticBuffer`, at offset 0x30).
//! - `XrsHaptic`: `type` (`XrsHapticType`, 4 bytes; 1 = simple, 2 = buffered), 4 bytes of padding,
//!   `commandTimeSec` (double), `deviceType` (`XrsInputType`, 4 bytes; 0 = left controller,
//!   1 = right, 2 = gamepad, which the headset refuses), 4 bytes of padding, then `hapticData`, a
//!   `std::variant<XrsSimpleHaptic, XrsBufferedHaptic>`.
//! - A variant is a raw `u32` size (of what follows), a raw `u32` type hash naming the
//!   alternative, and the alternative's own encoding.
//! - `XrsSimpleHaptic`: `float frequency`, `float amplitude` (0 to 1; the headset clamps it and
//!   passes it to VrApi's simple vibration, which lasts until the next command).
//!
//! The type hash is assumed to be djb2 of the type name, as elsewhere in Reflect, and
//! `pSamples` is sent empty; see the protocol note for what was checked on hardware.

use crate::reflect::{djb2, put_v2_padding, put_v2_struct, put_varint};

/// `XrsHapticType::Simple`.
const SIMPLE: u32 = 1;

/// Which controller vibrates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hand {
    Left = 0,
    Right = 1,
}

/// One simple vibration command: `amplitude` (0 to 1, 0 stops) from `command_time_s` on the
/// headset's clock until the next command for that hand.
pub fn simple_haptic(
    hand: Hand,
    amplitude: f32,
    frequency_hz: f32,
    command_time_s: f64,
) -> Vec<u8> {
    let mut simple = Vec::new();
    simple.extend(frequency_hz.to_le_bytes());
    simple.extend(amplitude.clamp(0.0, 1.0).to_le_bytes());
    let mut alternative = djb2("::xrs::XrsSimpleHaptic").to_le_bytes().to_vec();
    put_v2_struct(&mut alternative, &simple);

    let mut haptic = Vec::new();
    haptic.extend(SIMPLE.to_le_bytes());
    put_v2_padding(&mut haptic, 4);
    haptic.extend(command_time_s.to_le_bytes());
    haptic.extend((hand as u32).to_le_bytes());
    put_v2_padding(&mut haptic, 4);
    haptic.extend((alternative.len() as u32).to_le_bytes());
    haptic.extend(alternative);

    // `pSamples`: no samples.
    let mut samples = Vec::new();
    samples.extend(0u32.to_le_bytes());
    put_varint(&mut samples, 0);

    let mut data = Vec::new();
    put_v2_struct(&mut data, &haptic);
    put_v2_struct(&mut data, &samples);
    let mut out = Vec::new();
    put_v2_struct(&mut out, &data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reflect::V2Reader;

    #[test]
    fn simple_haptic_layout() {
        let m = simple_haptic(Hand::Right, 0.5, 160.0, 12.25);
        let mut top = V2Reader::new(&m);
        let mut data = top.struct_body().unwrap();
        let mut h = data.struct_body().unwrap();
        assert_eq!(h.bytes(4).unwrap(), &1u32.to_le_bytes());
        h.skip_padding().unwrap();
        assert_eq!(h.f64().unwrap(), 12.25);
        assert_eq!(h.bytes(4).unwrap(), &1u32.to_le_bytes());
        h.skip_padding().unwrap();
        let size = u32::from_le_bytes(h.bytes(4).unwrap().try_into().unwrap());
        assert_eq!(size as usize, h.bytes_left().len());
        assert_eq!(
            h.bytes(4).unwrap(),
            &djb2("::xrs::XrsSimpleHaptic").to_le_bytes()
        );
        let mut s = h.struct_body().unwrap();
        assert_eq!(s.f32().unwrap(), 160.0);
        assert_eq!(s.f32().unwrap(), 0.5);
        // The amplitude is clamped to what the headset accepts.
        let loud = simple_haptic(Hand::Left, 3.0, 0.0, 0.0);
        assert!(loud.windows(4).any(|w| w == 1.0f32.to_le_bytes()));
    }
}
