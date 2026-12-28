//! Controller state from a Disco headset's device-input channel.
//!
//! Layout: `docs/protocol/08-disco.md` (Controller input). Derived from one recorded session with
//! one Quest 3 (December 2026 firmware) in which every button, touch sensor, trigger, grip and
//! thumbstick direction was used in a known order; the recording is not in the repository. Tests
//! use hand-built messages.
//!
//! The message is a version-2 struct whose leading members are not understood. They are followed by
//! an array of controller entries (left, right, then an unused third), each 61 bytes on the wire.
//! The array is found by its shape: a small count, then a shared element header for elements of
//! at least [`MIN_ENTRY`] bytes, then an id count of 0, with exactly enough bytes left for the
//! elements **[I]**.

use crate::error::ProtoError;
use crate::reflect::V2Reader;

/// Bytes of an entry this decoder reads: status, buttons, touches, trigger, grip, thumbstick.
pub const MIN_ENTRY: usize = 26;

/// Button bits in [`Controller::buttons`] (left and right entries use different bits).
pub mod button {
    pub const A: u32 = 0x0000_0001;
    pub const B: u32 = 0x0000_0002;
    pub const RIGHT_STICK: u32 = 0x0000_0004;
    pub const X: u32 = 0x0000_0100;
    pub const Y: u32 = 0x0000_0200;
    pub const LEFT_STICK: u32 = 0x0000_0400;
    /// The left controller's menu button.
    pub const MENU: u32 = 0x4000_0000;
    /// The right controller's Meta button (seen pressed on one Quest 3).
    pub const META: u32 = 0x0100_0000;
    /// Set with either thumbstick click.
    pub const STICK_CLICK: u32 = 0x8000_0000;
}

/// Touch bits in [`Controller::touches`] (the same bits on both hands).
pub mod touch {
    /// A on the right, X on the left.
    pub const LOWER_BUTTON: u32 = 0x01;
    /// B on the right, Y on the left.
    pub const UPPER_BUTTON: u32 = 0x02;
    pub const STICK: u32 = 0x04;
    pub const TRIGGER: u32 = 0x08;
    /// Set while the controller is held; cleared when it is put down. Meaning inferred **[I]**.
    pub const HELD: u32 = 0x10;
    pub const THUMB_REST: u32 = 0x20;
}

/// One controller's input.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Controller {
    /// First byte of the entry: 100 for both connected controllers and 0 for the unused entry;
    /// possibly the battery level **[I]**.
    pub status: u8,
    pub buttons: u32,
    pub touches: u32,
    /// 0.0 released to 1.0 pressed (inverted from the wire, where 1.0 is released).
    pub trigger: f32,
    /// 0.0 released to 1.0 pressed.
    pub grip: f32,
    /// x right, y up, each -1.0 to 1.0.
    pub stick: [f32; 2],
}

/// Left and right controllers, `None` where the entry is unused (status 0).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeviceInput {
    pub left: Option<Controller>,
    pub right: Option<Controller>,
}

/// Decodes a device-input channel payload (after the channel prefix).
pub fn parse_device_input(payload: &[u8]) -> Result<DeviceInput, ProtoError> {
    let mut top = V2Reader::new(payload);
    let body = top.struct_body()?;
    let fields = body.bytes_left();
    let entries = find_entries(fields).ok_or(ProtoError::Invalid {
        what: "device input",
        detail: format!("no controller array in {} bytes", fields.len()),
    })?;
    let mut hands = entries.iter().map(|e| entry(e));
    let left = hands.next().transpose()?.flatten();
    let right = hands.next().transpose()?.flatten();
    Ok(DeviceInput { left, right })
}

/// The controller entries' bytes, found by the array's shape.
fn find_entries(fields: &[u8]) -> Option<Vec<&[u8]>> {
    (0..fields.len().min(64)).find_map(|start| {
        let mut r = V2Reader::new(fields.get(start..)?);
        let count = r.varint().ok()? as usize;
        if !(1..=8).contains(&count) {
            return None;
        }
        let header = r.varint().ok()?;
        let size = (header >> 1) as usize;
        if header & 1 == 0 || size < MIN_ENTRY || r.varint().ok()? != 0 {
            return None;
        }
        let elements = r.bytes(count.checked_mul(size)?).ok()?;
        // The array is the last member but for a short trailer.
        if fields.len() - start - r.position() > 16 {
            return None;
        }
        Some(elements.chunks(size).collect())
    })
}

fn entry(e: &[u8]) -> Result<Option<Controller>, ProtoError> {
    let mut r = V2Reader::new(e);
    let status = r.bytes(1)?[0];
    if status == 0 {
        return Ok(None);
    }
    let buttons = u32::from_le_bytes(r.bytes(4)?.try_into().expect("4 bytes"));
    let touches = u32::from_le_bytes(r.bytes(4)?.try_into().expect("4 bytes"));
    let trigger = 1.0 - r.f32()?;
    let grip = 1.0 - r.f32()?;
    let mut s = r.struct_body()?;
    let stick = [s.f32()?, s.f32()?];
    Ok(Some(Controller {
        status,
        buttons,
        touches,
        trigger,
        grip,
        stick,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_bytes(
        status: u8,
        buttons: u32,
        touches: u32,
        trigger: f32,
        stick: [f32; 2],
    ) -> Vec<u8> {
        let mut e = vec![status];
        e.extend(buttons.to_le_bytes());
        e.extend(touches.to_le_bytes());
        e.extend((1.0 - trigger).to_le_bytes());
        e.extend(1.0f32.to_le_bytes()); // grip released
        e.push(8 << 1); // thumbstick struct, 8 bytes
        e.extend(stick[0].to_le_bytes());
        e.extend(stick[1].to_le_bytes());
        e.resize(61, 0); // members not decoded
        e
    }

    fn message(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut fields = vec![1, 1, 0, 4, 0x39, 0x9e, 0x3f, 0xf8, 2, 3, 0];
        fields.push(entries.len() as u8);
        fields.push((61 << 1) | 1);
        fields.push(0);
        for e in entries {
            fields.extend(e);
        }
        fields.extend([0xaa, 0x2b, 0x80, 0x3d, 0x3e, 0, 0, 0]);
        let mut m = Vec::new();
        crate::reflect::put_v2_struct(&mut m, &fields);
        m
    }

    #[test]
    fn decodes_both_hands() {
        let left = entry_bytes(
            100,
            button::X | button::MENU,
            touch::HELD | touch::THUMB_REST,
            0.25,
            [0.0, -1.0],
        );
        let right = entry_bytes(100, button::A, touch::LOWER_BUTTON, 1.0, [0.5, 0.0]);
        let unused = vec![0u8; 61];
        let m = message(&[left, right, unused]);
        let d = parse_device_input(&m).unwrap();
        let l = d.left.unwrap();
        assert_eq!(l.buttons, button::X | button::MENU);
        assert_eq!(l.touches, touch::HELD | touch::THUMB_REST);
        assert_eq!(l.trigger, 0.25);
        assert_eq!(l.grip, 0.0);
        assert_eq!(l.stick, [0.0, -1.0]);
        let r = d.right.unwrap();
        assert_eq!(
            (r.buttons, r.trigger, r.stick),
            (button::A, 1.0, [0.5, 0.0])
        );
    }

    #[test]
    fn unused_entry_and_bad_input() {
        let m = message(&[vec![0u8; 61], entry_bytes(100, 0, 0, 0.0, [0.0, 0.0])]);
        let d = parse_device_input(&m).unwrap();
        assert!(d.left.is_none() && d.right.is_some());
        assert!(parse_device_input(&m[..m.len() / 2]).is_err());
        assert!(parse_device_input(&[0x04, 1, 2]).is_err());
    }
}
