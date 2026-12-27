//! Disco session start: reading the headset's invite and the PC's `sessionInviteAccepted` and
//! `gpuStreamChannelDidCreate` events.
//!
//! Layouts: `docs/protocol/08-disco.md` (Session, steps 6 and 7). Verification: events built with
//! these members and the defaults below took one Quest 3 (December 2026 firmware) to streaming
//! from a scratch test server; tests use hand-built values.

use crate::disco_ripc::{Packet, event};
use crate::error::ProtoError;
use crate::reflect::{V0Record, V0Struct, v0_find, v0_find_deep, v0_records};

/// Session types the headset invites to. Streaming is 3.
pub const SESSION_STREAMING: u32 = 3;

/// What the PC needs from a `sessionGotInvited` call's `InviteMessage` records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite<'a> {
    pub session_type: u32,
    pub link_flow_session_id: String,
    /// `inviteSessionFeatures` as sent; the PC repeats it.
    pub features: &'a [u8],
    /// `clientChannelInfo` as sent; the PC repeats it as `hostChannelInfo`.
    pub channels: &'a [u8],
    /// `deviceConfig` as sent (lens field of view: `reflect::invite_lens_fov`).
    pub records: Vec<V0Record<'a>>,
}

fn missing(what: &'static str) -> ProtoError {
    ProtoError::Invalid {
        what: "InviteMessage",
        detail: format!("no {what}"),
    }
}

/// Reads an `InviteMessage` (the records of a `sessionGotInvited` call).
pub fn parse_invite(records: &[u8]) -> Result<Invite<'_>, ProtoError> {
    let recs = v0_records(records)?;
    let invite = v0_find(&recs, "::xrs::XrsInvite", "invite").ok_or(missing("invite"))?;
    let session_type = v0_find_deep(invite, "::xrs::XrsSessionType", "sessionType", 2)
        .and_then(|v| v.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or(missing("sessionType"))?;
    let link_flow_session_id = v0_find_deep(invite, "std::string", "linkFlowSessionId", 2)
        .and_then(|v| {
            let n = u32::from_le_bytes(v.get(0..4)?.try_into().ok()?) as usize;
            Some(String::from_utf8_lossy(v.get(4..4 + n)?).into_owned())
        })
        .unwrap_or_default();
    let features = v0_find(&recs, "::xrs::XrsSessionFeatures", "inviteSessionFeatures")
        .ok_or(missing("inviteSessionFeatures"))?;
    let channels = v0_find(&recs, "::xrs::XrsChannelInfoList", "clientChannelInfo")
        .ok_or(missing("clientChannelInfo"))?;
    Ok(Invite {
        session_type,
        link_flow_session_id,
        features,
        channels,
        records: recs,
    })
}

/// Stream parameters the PC announces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamOffer {
    pub refresh_hz: u32,
    /// `XrsVideoCodec`; 1 was used for HEVC.
    pub codec: u16,
    pub slices: u32,
    /// `adapterType`: 0 unknown, 1 Ethernet, 2 Wi-Fi.
    pub adapter_type: u32,
    pub pose_hz: u32,
    pub previously_paired: bool,
    pub host_app_version: String,
    pub width: u32,
    pub height: u32,
    /// Largest encoded picture in bytes.
    pub image_size: u32,
}

impl Default for StreamOffer {
    /// The values used on hardware.
    fn default() -> Self {
        Self {
            refresh_hz: 72,
            codec: 1,
            slices: 1,
            adapter_type: 1,
            pose_hz: 500,
            previously_paired: true,
            host_app_version: "1.0".into(),
            width: 3840,
            height: 1920,
            image_size: 2 << 20,
        }
    }
}

fn string(s: &str) -> Vec<u8> {
    let mut v = (s.len() as u32).to_le_bytes().to_vec();
    v.extend_from_slice(s.as_bytes());
    v
}

/// The `sessionInviteAccepted` event (payload `InviteOkMessage`), posted on the handle of the
/// headset's `sessionGotInvited` call after replying to it.
pub fn invite_accepted(
    call: &Packet,
    invite: &Invite<'_>,
    offer: &StreamOffer,
) -> Result<Packet, ProtoError> {
    let mut ok = V0Struct::new();
    ok.raw(
        "::xrs::XrsSessionType",
        "sessionType",
        &invite.session_type.to_le_bytes(),
    )
    .raw(
        "std::vector<uint8_t>",
        "pairingHashedRandomValue",
        &0u32.to_le_bytes(),
    )
    .raw(
        "bool",
        "previouslyPaired",
        &[u8::from(offer.previously_paired)],
    )
    .raw("uint32_t", "adapterType", &offer.adapter_type.to_le_bytes())
    .raw("uint32_t", "hmdPoseFrequency", &offer.pose_hz.to_le_bytes())
    .raw(
        "uint32_t",
        "initialRefreshRate",
        &offer.refresh_hz.to_le_bytes(),
    )
    .raw(
        "::xrs::XrsColorSpace",
        "composeColorSpace",
        &0u32.to_le_bytes(),
    )
    .raw(
        "::xrs::XrsVideoCodec",
        "videoCodec",
        &offer.codec.to_le_bytes(),
    )
    .raw("uint32_t", "numberOfSlices", &offer.slices.to_le_bytes())
    .raw("std::string", "transmissionType", &string("AIRLINK_DISCO"))
    .raw("uint32_t", "currentStreamingVersion", &0u32.to_le_bytes())
    .raw(
        "uint32_t",
        "minimumSupportedStreamingVersion",
        &0u32.to_le_bytes(),
    )
    .raw(
        "std::string",
        "hostAppVersion",
        &string(&offer.host_app_version),
    )
    .raw(
        "std::string",
        "linkFlowSessionId",
        &string(&invite.link_flow_session_id),
    );
    let mut msg = V0Struct::new();
    msg.nested("::xrs::XrsInviteOk", "inviteOk", &ok)
        .raw(
            "::xrs::XrsSessionFeatures",
            "inviteSessionFeatures",
            invite.features,
        )
        .raw(
            "::xrs::XrsChannelInfoList",
            "hostChannelInfo",
            invite.channels,
        );
    event(call, "sessionInviteAccepted", "InviteOkMessage", &msg)
}

/// The `gpuStreamChannelDidCreate` event (payload `GpuStreamChannelConfig`), posted on the handle
/// of the headset's `sessionInviteOkAck` call for the streaming session.
pub fn gpu_stream_channel_did_create(
    call: &Packet,
    offer: &StreamOffer,
) -> Result<Packet, ProtoError> {
    let mut enc = V0Struct::new();
    enc.raw("uint32_t", "numSlices", &offer.slices.to_le_bytes())
        .raw("::xrs::XrsVideoCodec", "codec", &offer.codec.to_le_bytes())
        .raw(
            "::xrs::XrsAlphaEncodingScheme",
            "alphaEncodingScheme",
            &2u16.to_le_bytes(),
        )
        .raw(
            "::xrs::XrsImageProcessingScheme",
            "imageProcessingScheme",
            &0u16.to_le_bytes(),
        )
        .raw("uint32_t", "fps", &offer.refresh_hz.to_le_bytes())
        .raw("uint8_t", "errorRobustnessMode", &[0])
        .raw("uint8_t", "numOfTemporalLayers", &[0]);
    let mut cfg = V0Struct::new();
    cfg.raw("uint32_t", "width", &offer.width.to_le_bytes())
        .raw("uint32_t", "height", &offer.height.to_le_bytes())
        .raw("uint32_t", "imageSize", &offer.image_size.to_le_bytes())
        .nested(
            "::xrs::GpuStreamChannelEncoderConfig",
            "encoderConfig",
            &enc,
        );
    event(
        call,
        "gpuStreamChannelDidCreate",
        "GpuStreamChannelConfig",
        &cfg,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disco_ripc::KIND_EVENT;
    use crate::reflect::djb2;

    fn invite_records() -> Vec<u8> {
        let mut inv = V0Struct::new();
        inv.raw("::xrs::XrsSessionType", "sessionType", &3u32.to_le_bytes())
            .raw("std::string", "linkFlowSessionId", &string("abc"));
        let mut msg = V0Struct::new();
        msg.nested("::xrs::XrsInvite", "invite", &inv)
            .raw(
                "::xrs::XrsSessionFeatures",
                "inviteSessionFeatures",
                &[1, 2, 3],
            )
            .raw("::xrs::XrsDeviceConfiguration", "deviceConfig", &[0; 4])
            .raw("::xrs::XrsChannelInfoList", "clientChannelInfo", &[4, 5]);
        msg.body()
    }

    fn call() -> Packet {
        let mut h = vec![0u8; 32];
        h[0] = 0x3e;
        h[1] = 2;
        Packet {
            header: h,
            body: vec![],
        }
    }

    #[test]
    fn invite_is_read() {
        let r = invite_records();
        let inv = parse_invite(&r).unwrap();
        assert_eq!(inv.session_type, SESSION_STREAMING);
        assert_eq!(inv.link_flow_session_id, "abc");
        assert_eq!(inv.features, &[1, 2, 3]);
        assert_eq!(inv.channels, &[4, 5]);
        assert!(parse_invite(&V0Struct::new().body()).is_err());
    }

    #[test]
    fn invite_accepted_repeats_features_and_channels() {
        let r = invite_records();
        let inv = parse_invite(&r).unwrap();
        let e = invite_accepted(&call(), &inv, &StreamOffer::default()).unwrap();
        assert_eq!(e.call().unwrap().kind, KIND_EVENT);
        let recs = v0_records(&e.body[10..]).unwrap();
        assert_eq!(
            v0_find(&recs, "::xrs::XrsSessionFeatures", "inviteSessionFeatures"),
            Some(&[1u8, 2, 3][..])
        );
        assert_eq!(
            v0_find(&recs, "::xrs::XrsChannelInfoList", "hostChannelInfo"),
            Some(&[4u8, 5][..])
        );
        let ok = v0_records(v0_find(&recs, "::xrs::XrsInviteOk", "inviteOk").unwrap()).unwrap();
        assert_eq!(
            v0_find(&ok, "::xrs::XrsVideoCodec", "videoCodec"),
            Some(&[1u8, 0][..])
        );
        assert_eq!(
            v0_find(&ok, "uint32_t", "initialRefreshRate"),
            Some(&72u32.to_le_bytes()[..])
        );
    }

    #[test]
    fn gpu_channel_event() {
        let e = gpu_stream_channel_did_create(&call(), &StreamOffer::default()).unwrap();
        assert_eq!(e.call().unwrap().method, djb2("gpuStreamChannelDidCreate"));
        let recs = v0_records(&e.body[10..]).unwrap();
        assert_eq!(
            v0_find(&recs, "uint32_t", "width"),
            Some(&3840u32.to_le_bytes()[..])
        );
        let enc = v0_records(
            v0_find(
                &recs,
                "::xrs::GpuStreamChannelEncoderConfig",
                "encoderConfig",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            v0_find(&enc, "uint32_t", "fps"),
            Some(&72u32.to_le_bytes()[..])
        );
    }
}
