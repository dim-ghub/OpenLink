//! RuntimeReflect: the serialization the headset's Disco (December 2026 firmware) Air Link stack
//! uses for its typed messages, and the Disco messages built from it.
//!
//! Source: reverse-engineered from the headset's streaming library (struct and container
//! serializers, member tables); see `docs/protocol/08-disco.md`. Verification: every layout here was
//! accepted by one Quest 3 (December 2026 firmware) from a scratch test server: the headset
//! decoded the messages and showed the picture they describe. These tests use hand-built values
//! only.
//!
//! Two encodings matter:
//!
//! - **Version 0** (frame metadata). A top-level message is `01 00`, the djb2 hash of the type name
//!   (u32 LE), then records, then a u32 `0`. A record is `[u32 length][u32 djb2(typeName +
//!   memberName)][value]`. A nested struct's value is its records followed by u32 `0` (no type
//!   hash). A `std::array` or `std::vector` value is a u32 count followed by the elements. The
//!   reader skips records whose hash it does not know, so a wrong type name is silent. Container
//!   type names are composed: `std::array<` + element type + `>`.
//! - **Version 2** (stream-channel payloads and tracking). No type hash. A struct is
//!   `varint((byteSize << 1) | hasExtraIds)` followed by its fields in member order; primitives are
//!   raw little-endian; padding members are byte arrays (`varint count` + bytes). An array is a
//!   varint count; an array of structs then has one shared element header
//!   `varint((elementSize << 1) | 1)` and a varint id count (`0`) before the element bodies.

use crate::error::ProtoError;

/// djb2 (`h = h * 33 + byte`, seed 5381) over the UTF-8 bytes: the hash RuntimeReflect uses for
/// type names and for `typeName + memberName`.
pub fn djb2(s: &str) -> u32 {
    s.bytes().fold(5381u32, |h, b| {
        h.wrapping_mul(33).wrapping_add(u32::from(b))
    })
}

// ---------------------------------------------------------------- version 0

/// Builds the records of one version-0 struct.
#[derive(Debug, Default, Clone)]
pub struct V0Struct {
    buf: Vec<u8>,
}

impl V0Struct {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a record: `[u32 len][u32 djb2(ty + name)][value]`.
    pub fn raw(&mut self, ty: &str, name: &str, value: &[u8]) -> &mut Self {
        self.buf
            .extend_from_slice(&(value.len() as u32).to_le_bytes());
        self.buf
            .extend_from_slice(&djb2(&format!("{ty}{name}")).to_le_bytes());
        self.buf.extend_from_slice(value);
        self
    }

    pub fn f32(&mut self, name: &str, v: f32) -> &mut Self {
        self.raw("float", name, &v.to_le_bytes())
    }

    pub fn f64(&mut self, name: &str, v: f64) -> &mut Self {
        self.raw("double", name, &v.to_le_bytes())
    }

    pub fn u64(&mut self, name: &str, v: u64) -> &mut Self {
        self.raw("uint64_t", name, &v.to_le_bytes())
    }

    /// A nested struct member: its records followed by a u32 `0`.
    pub fn nested(&mut self, ty: &str, name: &str, inner: &V0Struct) -> &mut Self {
        let value = inner.body();
        self.raw(ty, name, &value)
    }

    /// A `std::array` of structs: u32 count, then each element's records and terminator.
    pub fn struct_array(&mut self, element_ty: &str, name: &str, items: &[V0Struct]) -> &mut Self {
        let mut value = (items.len() as u32).to_le_bytes().to_vec();
        for item in items {
            value.extend(item.body());
        }
        self.raw(&format!("std::array<{element_ty}>"), name, &value)
    }

    /// The records followed by the u32 `0` terminator.
    pub fn body(&self) -> Vec<u8> {
        let mut out = self.buf.clone();
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    /// A top-level message of type `ty`: `01 00`, type hash, records, terminator.
    pub fn message(&self, ty: &str) -> Vec<u8> {
        let mut out = vec![1u8, 0];
        out.extend_from_slice(&djb2(ty).to_le_bytes());
        out.extend(self.body());
        out
    }
}

/// One version-0 record as read: the member hash and its value bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct V0Record<'a> {
    pub hash: u32,
    pub value: &'a [u8],
}

/// Splits a version-0 struct body (records up to the `0` terminator or the end of `b`).
pub fn v0_records(b: &[u8]) -> Result<Vec<V0Record<'_>>, ProtoError> {
    let mut out = Vec::new();
    let mut p = 0;
    while p + 4 <= b.len() {
        let len = u32::from_le_bytes(b[p..p + 4].try_into().expect("4 bytes")) as usize;
        if len == 0 {
            break;
        }
        let end = p
            .checked_add(8)
            .and_then(|v| v.checked_add(len))
            .filter(|&e| e <= b.len())
            .ok_or(ProtoError::Truncated {
                what: "reflect v0 record",
                needed: p + 8 + len,
                have: b.len(),
            })?;
        let hash = u32::from_le_bytes(b[p + 4..p + 8].try_into().expect("4 bytes"));
        out.push(V0Record {
            hash,
            value: &b[p + 8..end],
        });
        p = end;
    }
    Ok(out)
}

/// Parses a version-0 top-level message of type `ty` and returns its records.
pub fn v0_message<'a>(b: &'a [u8], ty: &str) -> Result<Vec<V0Record<'a>>, ProtoError> {
    if b.len() < 6 {
        return Err(ProtoError::Truncated {
            what: "reflect v0 header",
            needed: 6,
            have: b.len(),
        });
    }
    if b[0] & 1 == 0 || b[1] != 0 {
        return Err(ProtoError::Unsupported {
            what: "reflect header",
            detail: format!("flags {:#04x} version {}", b[0], b[1]),
        });
    }
    let hash = u32::from_le_bytes(b[2..6].try_into().expect("4 bytes"));
    if hash != djb2(ty) {
        return Err(ProtoError::Invalid {
            what: "reflect type hash",
            detail: format!("{hash:#010x} is not {ty}"),
        });
    }
    v0_records(&b[6..])
}

/// Finds the value of member `ty name` among `records`.
pub fn v0_find<'a>(records: &[V0Record<'a>], ty: &str, name: &str) -> Option<&'a [u8]> {
    let h = djb2(&format!("{ty}{name}"));
    records.iter().find(|r| r.hash == h).map(|r| r.value)
}

// ---------------------------------------------------------------- version 2

/// Appends an unsigned LEB128 varint.
pub fn put_varint(out: &mut Vec<u8>, mut v: u32) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Appends a version-2 struct: header `varint(len << 1)` and the field bytes.
pub fn put_v2_struct(out: &mut Vec<u8>, fields: &[u8]) {
    put_varint(out, (fields.len() as u32) << 1);
    out.extend_from_slice(fields);
}

/// Appends a version-2 padding member of `n` zero bytes.
pub fn put_v2_padding(out: &mut Vec<u8>, n: u8) {
    put_varint(out, u32::from(n));
    out.extend(std::iter::repeat_n(0u8, usize::from(n)));
}

/// Appends a version-2 array of equally sized structs (`bodies` are the element field bytes).
pub fn put_v2_struct_array(out: &mut Vec<u8>, bodies: &[Vec<u8>]) -> Result<(), ProtoError> {
    put_varint(out, bodies.len() as u32);
    let Some(first) = bodies.first() else {
        return Ok(());
    };
    if bodies.iter().any(|b| b.len() != first.len()) {
        return Err(ProtoError::Invalid {
            what: "reflect v2 array",
            detail: "elements differ in size".into(),
        });
    }
    put_varint(out, ((first.len() as u32) << 1) | 1);
    put_varint(out, 0);
    for b in bodies {
        out.extend_from_slice(b);
    }
    Ok(())
}

/// A reading cursor over version-2 bytes.
#[derive(Debug, Clone)]
pub struct V2Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> V2Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }

    pub fn position(&self) -> usize {
        self.p
    }

    /// The bytes not read yet.
    pub fn bytes_left(&self) -> &'a [u8] {
        &self.b[self.p..]
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], ProtoError> {
        let end =
            self.p
                .checked_add(n)
                .filter(|&e| e <= self.b.len())
                .ok_or(ProtoError::Truncated {
                    what: "reflect v2 data",
                    needed: self.p.saturating_add(n),
                    have: self.b.len(),
                })?;
        let s = &self.b[self.p..end];
        self.p = end;
        Ok(s)
    }

    pub fn varint(&mut self) -> Result<u32, ProtoError> {
        let mut v: u32 = 0;
        for shift in (0..35).step_by(7) {
            let byte = self.bytes(1)?[0];
            v |= u32::from(byte & 0x7f)
                .checked_shl(shift)
                .ok_or(ProtoError::Invalid {
                    what: "reflect v2 varint",
                    detail: "too long".into(),
                })?;
            if byte & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(ProtoError::Invalid {
            what: "reflect v2 varint",
            detail: "too long".into(),
        })
    }

    pub fn f32(&mut self) -> Result<f32, ProtoError> {
        Ok(f32::from_le_bytes(
            self.bytes(4)?.try_into().expect("4 bytes"),
        ))
    }

    pub fn f64(&mut self) -> Result<f64, ProtoError> {
        Ok(f64::from_le_bytes(
            self.bytes(8)?.try_into().expect("8 bytes"),
        ))
    }

    /// Reads a struct header and returns a reader over exactly its field bytes (the caller's
    /// cursor moves past the whole struct, so unread trailing fields are skipped).
    pub fn struct_body(&mut self) -> Result<V2Reader<'a>, ProtoError> {
        let header = self.varint()?;
        if header & 1 != 0 {
            let n = self.varint()?;
            for _ in 0..n {
                self.varint()?;
            }
        }
        let body = self.bytes((header >> 1) as usize)?;
        Ok(V2Reader::new(body))
    }

    /// Skips a padding member (`varint count` + bytes).
    pub fn skip_padding(&mut self) -> Result<(), ProtoError> {
        let n = self.varint()? as usize;
        self.bytes(n).map(|_| ())
    }

    /// Reads an array-of-structs header and returns the element bodies (equally sized when the
    /// shared-header flag is set; otherwise each element carries its own struct header).
    pub fn struct_array(&mut self) -> Result<Vec<V2Reader<'a>>, ProtoError> {
        let count = self.varint()? as usize;
        let mut out = Vec::with_capacity(count.min(1024));
        if count == 0 {
            return Ok(out);
        }
        let header = self.varint()?;
        let ids = self.varint()?;
        for _ in 0..ids {
            self.varint()?;
        }
        if header & 1 == 1 {
            let size = (header >> 1) as usize;
            for _ in 0..count {
                out.push(V2Reader::new(self.bytes(size)?));
            }
        } else {
            out.push(V2Reader::new(self.bytes((header >> 1) as usize)?));
            for _ in 1..count {
                out.push(self.struct_body()?);
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------- Disco messages

/// A pose as the headset reports it and as frames echo it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderPose {
    /// Quaternion x, y, z, w.
    pub orientation: [f32; 4],
    /// Metres.
    pub translation: [f32; 3],
    /// Headset clock, seconds.
    pub time_s: f64,
}

/// Field-of-view tangents of one eye (all positive).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FovPort {
    pub up: f32,
    pub down: f32,
    pub left: f32,
    pub right: f32,
}

impl FovPort {
    /// From half-angles in degrees (as the headset's lens description gives them).
    pub fn from_degrees(up: f32, down: f32, left: f32, right: f32) -> Self {
        let t = |d: f32| d.to_radians().tan();
        Self {
            up: t(up),
            down: t(down),
            left: t(left),
            right: t(right),
        }
    }
}

/// Per-frame metadata (`::xrs::XrsFrameData`, version 0): the subset the headset needs to place
/// the picture. The picture itself must be side by side (left eye on the left) and bottom-up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameData {
    pub render_pose: Option<RenderPose>,
    /// Left eye, then right eye.
    pub fov: Option<[FovPort; 2]>,
    pub present_index: u64,
    /// Timing members, in seconds on the headset's clock (not the PC's). With these on the PC's
    /// clock or zero, one Quest 3 reported its display time about 1000 s ahead and clamped every
    /// frame, and showed fewer frames (47 of 72 per second against 65).
    pub timing: FrameTiming,
}

/// `XrsFrameData` timing members, in seconds on the headset's clock.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameTiming {
    pub target_deadline_s: f64,
    pub target_vsync_s: f64,
    pub pc_present_begin_s: f64,
    pub estimated_gpu_end_s: f64,
}

pub const FRAME_DATA_TYPE: &str = "::xrs::XrsFrameData";

/// Builds the `XrsFrameData` message that rides in each video packet's metadata section.
pub fn frame_data(f: &FrameData) -> Vec<u8> {
    let mut s = V0Struct::new();
    if let Some(p) = f.render_pose {
        let mut q = V0Struct::new();
        for (n, v) in ["x", "y", "z", "w"].iter().zip(p.orientation) {
            q.f32(n, v);
        }
        let mut t = V0Struct::new();
        for (n, v) in ["x", "y", "z"].iter().zip(p.translation) {
            t.f32(n, v);
        }
        let mut rp = V0Struct::new();
        rp.nested("::xrs::XrsQuat", "orientation", &q)
            .nested("::xrs::XrsVector3", "translation", &t)
            .f64("timeInSeconds", p.time_s);
        s.nested("::xrs::XrsRenderPose", "renderPose", &rp);
    }
    if let Some(fov) = f.fov {
        let ports: Vec<V0Struct> = fov
            .iter()
            .map(|e| {
                let mut p = V0Struct::new();
                p.f32("UpTan", e.up)
                    .f32("DownTan", e.down)
                    .f32("LeftTan", e.left)
                    .f32("RightTan", e.right);
                p
            })
            .collect();
        s.struct_array("::xrs::XrsFovPort", "renderFovPorts", &ports);
    }
    s.u64("presentIndex", f.present_index)
        .u64("pcPresentIndex", f.present_index)
        .f64("targetDeadlineSeconds", f.timing.target_deadline_s)
        .f64("targetVsyncSeconds", f.timing.target_vsync_s)
        .f64("pcPresentBeginSeconds", f.timing.pc_present_begin_s)
        .f64("estimatedGpuEndSeconds", f.timing.estimated_gpu_end_s);
    s.message(FRAME_DATA_TYPE)
}

/// Finds member `ty name` in a version-0 struct body or in any struct nested inside it
/// (depth first, up to `depth` levels). Values that do not parse as records are leaves.
pub fn v0_find_deep<'a>(body: &'a [u8], ty: &str, name: &str, depth: u8) -> Option<&'a [u8]> {
    let records = v0_records(body).ok()?;
    if let Some(v) = v0_find(&records, ty, name) {
        return Some(v);
    }
    if depth == 0 {
        return None;
    }
    records
        .iter()
        .filter(|r| r.value.len() >= 12)
        .find_map(|r| v0_find_deep(r.value, ty, name, depth - 1))
}

/// Reads the per-eye lens field of view from the headset's streaming invite records:
/// `deviceConfig` holds (one struct further down) `leftLens` and `rightLens`, each with
/// `eyeFovDegrees` = up, down, left, right in degrees.
pub fn invite_lens_fov(invite_records: &[V0Record<'_>]) -> Option<[FovPort; 2]> {
    let config = v0_find(
        invite_records,
        "::xrs::XrsDeviceConfiguration",
        "deviceConfig",
    )?;
    let eye = |name: &str| -> Option<FovPort> {
        let lens = v0_records(v0_find_deep(config, "::xrs::XrsLens", name, 3)?).ok()?;
        let deg = v0_records(v0_find(
            &lens,
            "::xrs::XrsLens::EyeFovDegrees",
            "eyeFovDegrees",
        )?)
        .ok()?;
        let f = |n: &str| -> Option<f32> {
            Some(f32::from_le_bytes(
                v0_find(&deg, "float", n)?.try_into().ok()?,
            ))
        };
        Some(FovPort::from_degrees(
            f("up")?,
            f("down")?,
            f("left")?,
            f("right")?,
        ))
    };
    Some([eye("leftLens")?, eye("rightLens")?])
}

/// A tracked body: velocities and pose (`::xrs::XrsRigidBodyPose`; accelerations are skipped).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RigidBody {
    /// Radians per second, tracking space.
    pub angular_velocity: [f32; 3],
    /// Metres per second, tracking space.
    pub linear_velocity: [f32; 3],
    pub pose: RenderPose,
}

/// One `trackingEntries` element: a body and its `statusFlags`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackingEntry {
    pub body: RigidBody,
    pub status_flags: u32,
}

/// The leading members of a tracking-channel message (`::xrs::XrsDiscoTracking`, version 2).
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoTracking {
    pub entries: Vec<TrackingEntry>,
    pub head: RigidBody,
}

fn read_vec3(r: &mut V2Reader<'_>) -> Result<[f32; 3], ProtoError> {
    let mut v = r.struct_body()?;
    Ok([v.f32()?, v.f32()?, v.f32()?])
}

fn read_rigid_body(r: &mut V2Reader<'_>) -> Result<RigidBody, ProtoError> {
    let mut body = r.struct_body()?;
    let angular_velocity = read_vec3(&mut body)?;
    let linear_velocity = read_vec3(&mut body)?;
    body.struct_body()?; // angular acceleration
    body.struct_body()?; // linear acceleration
    let mut pose = body.struct_body()?;
    let mut q = pose.struct_body()?;
    let orientation = [q.f32()?, q.f32()?, q.f32()?, q.f32()?];
    let mut t = pose.struct_body()?;
    let translation = [t.f32()?, t.f32()?, t.f32()?];
    pose.skip_padding()?;
    let time_s = pose.f64()?;
    Ok(RigidBody {
        angular_velocity,
        linear_velocity,
        pose: RenderPose {
            orientation,
            translation,
            time_s,
        },
    })
}

/// Decodes a tracking-channel message: every tracking entry and the head.
pub fn parse_tracking(b: &[u8]) -> Result<DiscoTracking, ProtoError> {
    let mut top = V2Reader::new(b).struct_body()?;
    let entries = top
        .struct_array()?
        .into_iter()
        .map(|mut e| {
            let body = read_rigid_body(&mut e)?;
            let flags = e.bytes(4)?;
            Ok(TrackingEntry {
                body,
                status_flags: u32::from_le_bytes(flags.try_into().expect("4 bytes")),
            })
        })
        .collect::<Result<Vec<_>, ProtoError>>()?;
    let head = read_rigid_body(&mut top)?;
    Ok(DiscoTracking { entries, head })
}

/// Tracking-channel message (`::xrs::XrsDiscoTracking`, version 2): the head pose.
pub fn tracking_head_pose(b: &[u8]) -> Result<RenderPose, ProtoError> {
    parse_tracking(b).map(|t| t.head.pose)
}

/// One eye's mesh grid side (vertices per row) in [`rectify_mesh`].
pub const MESH_SIDE: usize = 65;

/// A flat two-eye rectification mesh (`::xrs::XrsRectifyMesh`, version 2) for the mesh stream
/// channel: per eye a grid with positions in normalized device coordinates and texture
/// coordinates in that eye's half of the side-by-side picture.
pub fn rectify_mesh(id: u32, width: i32, height: i32) -> Result<Vec<u8>, ProtoError> {
    let last = (MESH_SIDE - 1) as f32;
    let vec2 = |x: f32, y: f32| {
        let mut f = x.to_le_bytes().to_vec();
        f.extend(y.to_le_bytes());
        let mut out = Vec::new();
        put_v2_struct(&mut out, &f);
        out
    };
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for eye in 0..2usize {
        for row in 0..MESH_SIDE {
            let v = row as f32 / last;
            for col in 0..MESH_SIDE {
                let u = (eye as f32 + col as f32 / last) / 2.0;
                let mut e = vec2(2.0 * u - 1.0, 1.0 - 2.0 * v);
                e.extend(vec2(u, v));
                vertices.push(e);
            }
        }
        for row in 0..MESH_SIDE - 1 {
            for col in 0..MESH_SIDE - 1 {
                let i = (eye * MESH_SIDE * MESH_SIDE + row * MESH_SIDE + col) as u16;
                let below = i + MESH_SIDE as u16;
                indices.extend([i, i + 1, below, i + 1, below + 1, below]);
            }
        }
    }
    let mut f = Vec::new();
    put_v2_struct_array(&mut f, &vertices)?;
    put_v2_padding(&mut f, 8);
    put_varint(&mut f, indices.len() as u32);
    for i in indices {
        f.extend(i.to_le_bytes());
    }
    put_v2_padding(&mut f, 8);
    for _ in 0..2 {
        let mut r = width.to_le_bytes().to_vec();
        r.extend(height.to_le_bytes());
        put_v2_struct(&mut f, &r);
    }
    f.extend(id.to_le_bytes());
    put_v2_padding(&mut f, 4);
    let mut out = Vec::new();
    put_v2_struct(&mut out, &f);
    Ok(out)
}

/// Encodes an `XrsRigidBodyPose` (version 2) with zero velocities and accelerations.
fn v2_rigid_body(pose: &RenderPose) -> Vec<u8> {
    let mut f = Vec::new();
    for _ in 0..4 {
        put_v2_struct(&mut f, &[0u8; 12]);
    }
    let mut rp = Vec::new();
    let q: Vec<u8> = pose
        .orientation
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    put_v2_struct(&mut rp, &q);
    let t: Vec<u8> = pose
        .translation
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    put_v2_struct(&mut rp, &t);
    put_v2_padding(&mut rp, 4);
    rp.extend(pose.time_s.to_le_bytes());
    put_v2_struct(&mut f, &rp);
    let mut out = Vec::new();
    put_v2_struct(&mut out, &f);
    out
}

/// Encodes the leading members of an `XrsDiscoTracking` message (tracking entries with their
/// status flags, then the head pose), as a simulated headset sends it. For tests.
pub fn tracking_message(
    entries: &[(RenderPose, u32)],
    head: &RenderPose,
) -> Result<Vec<u8>, ProtoError> {
    let bodies: Vec<Vec<u8>> = entries
        .iter()
        .map(|(p, flags)| {
            let mut e = v2_rigid_body(p);
            e.extend(flags.to_le_bytes());
            e
        })
        .collect();
    let mut f = Vec::new();
    put_v2_struct_array(&mut f, &bodies)?;
    f.extend(v2_rigid_body(head));
    let mut msg = Vec::new();
    put_v2_struct(&mut msg, &f);
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn djb2_matches_reference_values() {
        assert_eq!(djb2(""), 5381);
        assert_eq!(djb2("a"), 5381 * 33 + 97);
        // Values the headset logged in its hash-mismatch warnings.
        assert_eq!(djb2("::xrs::XrsFrameData"), 2221849612);
        assert_eq!(djb2("highwind::ripc::detail::StreamingMetadata"), 913809823);
    }

    #[test]
    fn v0_message_round_trips_and_nests() {
        let mut inner = V0Struct::new();
        inner.f32("x", 1.5);
        let mut s = V0Struct::new();
        s.u64("presentIndex", 7).nested("::T", "inner", &inner);
        let m = s.message("::Top");
        assert_eq!(&m[..2], &[1, 0]);
        assert_eq!(&m[2..6], &djb2("::Top").to_le_bytes());
        let recs = v0_message(&m, "::Top").unwrap();
        assert_eq!(recs.len(), 2);
        assert_eq!(
            v0_find(&recs, "uint64_t", "presentIndex").unwrap(),
            &7u64.to_le_bytes()
        );
        let nested = v0_records(v0_find(&recs, "::T", "inner").unwrap()).unwrap();
        assert_eq!(
            v0_find(&nested, "float", "x").unwrap(),
            &1.5f32.to_le_bytes()
        );
        assert!(v0_message(&m, "::Other").is_err());
    }

    #[test]
    fn v0_records_reject_overlong_lengths() {
        let mut b = 100u32.to_le_bytes().to_vec();
        b.extend(1u32.to_le_bytes());
        assert!(matches!(v0_records(&b), Err(ProtoError::Truncated { .. })));
    }

    #[test]
    fn frame_data_layout() {
        let pose = RenderPose {
            orientation: [0.0, 0.0, 0.0, 1.0],
            translation: [0.1, 1.6, -0.2],
            time_s: 12.5,
        };
        let fov = FovPort::from_degrees(44.0, 55.0, 54.0, 40.0);
        let m = frame_data(&FrameData {
            render_pose: Some(pose),
            fov: Some([fov, fov]),
            present_index: 42,
            timing: FrameTiming {
                target_deadline_s: 5.5,
                target_vsync_s: 5.5,
                pc_present_begin_s: 5.25,
                estimated_gpu_end_s: 5.25,
            },
        });
        let recs = v0_message(&m, FRAME_DATA_TYPE).unwrap();
        let rp = v0_records(v0_find(&recs, "::xrs::XrsRenderPose", "renderPose").unwrap()).unwrap();
        let q = v0_records(v0_find(&rp, "::xrs::XrsQuat", "orientation").unwrap()).unwrap();
        assert_eq!(v0_find(&q, "float", "w").unwrap(), &1.0f32.to_le_bytes());
        assert_eq!(
            v0_find(&rp, "double", "timeInSeconds").unwrap(),
            &12.5f64.to_le_bytes()
        );
        let ports = v0_find(&recs, "std::array<::xrs::XrsFovPort>", "renderFovPorts").unwrap();
        assert_eq!(&ports[..4], &2u32.to_le_bytes());
        let first = v0_records(&ports[4..]).unwrap();
        let up = f32::from_le_bytes(
            v0_find(&first, "float", "UpTan")
                .unwrap()
                .try_into()
                .unwrap(),
        );
        assert!((up - 44f32.to_radians().tan()).abs() < 1e-6);
        assert_eq!(
            v0_find(&recs, "uint64_t", "presentIndex").unwrap(),
            &42u64.to_le_bytes()
        );
        for (name, v) in [
            ("targetDeadlineSeconds", 5.5f64),
            ("targetVsyncSeconds", 5.5),
            ("pcPresentBeginSeconds", 5.25),
            ("estimatedGpuEndSeconds", 5.25),
        ] {
            assert_eq!(v0_find(&recs, "double", name).unwrap(), &v.to_le_bytes());
        }
    }

    #[test]
    fn varints() {
        for v in [0u32, 1, 127, 128, 300, 16_384, u32::MAX] {
            let mut b = Vec::new();
            put_varint(&mut b, v);
            assert_eq!(V2Reader::new(&b).varint().unwrap(), v);
        }
        let mut b = Vec::new();
        put_varint(&mut b, 1120);
        assert_eq!(b, [0xe0, 0x08]);
        assert!(V2Reader::new(&[0x80, 0x80]).varint().is_err());
    }

    #[test]
    fn tracking_head_pose_skips_entries() {
        let head = RenderPose {
            orientation: [0.1, 0.2, 0.3, 0.927_362],
            translation: [0.5, 1.7, -0.25],
            time_s: 1015.25,
        };
        let other = RenderPose {
            orientation: [0.0, 1.0, 0.0, 0.0],
            translation: [9.0, 9.0, 9.0],
            time_s: 3.0,
        };
        let entry = {
            let mut e = v2_rigid_body(&other);
            e.extend(7u32.to_le_bytes()); // statusFlags
            e
        };
        let mut f = Vec::new();
        put_v2_struct_array(&mut f, &[entry.clone(), entry.clone(), entry]).unwrap();
        f.extend(v2_rigid_body(&head));
        f.extend(123u64.to_le_bytes()); // a later member, ignored
        let mut msg = Vec::new();
        put_v2_struct(&mut msg, &f);
        // The rigid-body header is 96 bytes, as on the wire.
        assert_eq!(&v2_rigid_body(&head)[..2], &[0xc0, 0x01]);
        let built = tracking_message(&[(other, 7); 3], &head).unwrap();
        assert_eq!(tracking_head_pose(&built).unwrap(), head);
        let t = parse_tracking(&built).unwrap();
        assert_eq!(t.entries.len(), 3);
        assert_eq!(t.entries[2].status_flags, 7);
        assert_eq!(t.entries[2].body.pose, other);
        assert_eq!(t.head.pose, head);
        assert_eq!(tracking_head_pose(&msg).unwrap(), head);
        assert!(tracking_head_pose(&msg[..msg.len() / 2]).is_err());
    }

    #[test]
    fn rectify_mesh_sizes() {
        let m = rectify_mesh(0, 3840, 1920).unwrap();
        let mut r = V2Reader::new(&m);
        let mut body = r.struct_body().unwrap();
        assert_eq!(r.position(), m.len());
        let verts = body.struct_array().unwrap();
        assert_eq!(verts.len(), 2 * MESH_SIDE * MESH_SIDE);
        let mut v = verts[MESH_SIDE * MESH_SIDE + MESH_SIDE - 1].clone();
        let mut pos = v.struct_body().unwrap();
        assert_eq!(pos.f32().unwrap(), 1.0); // right edge of the right eye
        let mut uv = v.struct_body().unwrap();
        assert_eq!(uv.f32().unwrap(), 1.0);
        body.skip_padding().unwrap();
        let n = body.varint().unwrap() as usize;
        assert_eq!(n, 2 * 64 * 64 * 6);
        body.bytes(2 * n).unwrap();
        body.skip_padding().unwrap();
        let mut res = body.struct_body().unwrap();
        assert_eq!(res.bytes(4).unwrap(), &3840i32.to_le_bytes());
    }

    #[test]
    fn invite_lens_fov_reads_degrees() {
        let eye = |l: f32, r: f32| {
            let mut d = V0Struct::new();
            d.f32("up", 44.0)
                .f32("down", 55.0)
                .f32("left", l)
                .f32("right", r);
            let mut lens = V0Struct::new();
            lens.nested("::xrs::XrsLens::EyeFovDegrees", "eyeFovDegrees", &d);
            lens
        };
        let mut config = V0Struct::new();
        config
            .nested("::xrs::XrsLens", "leftLens", &eye(54.0, 40.0))
            .nested("::xrs::XrsLens", "rightLens", &eye(40.0, 54.0));
        let mut outer = V0Struct::new();
        outer
            .u64("unrelated", 1)
            .nested("::xrs::Inner", "hmd", &config);
        let mut invite = V0Struct::new();
        invite.nested("::xrs::XrsDeviceConfiguration", "deviceConfig", &outer);
        let body = invite.body();
        let recs = v0_records(&body).unwrap();
        let [l, r] = invite_lens_fov(&recs).unwrap();
        assert!((l.left - 54f32.to_radians().tan()).abs() < 1e-6);
        assert!((r.right - 54f32.to_radians().tan()).abs() < 1e-6);
        assert!(invite_lens_fov(&[]).is_none());
    }
}
