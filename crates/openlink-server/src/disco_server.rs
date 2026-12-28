//! Sans-IO Disco session: decrypted commlib messages in, replies and picture packets out.
//!
//! Follows `docs/protocol/08-disco.md` (Session). No sockets, clocks or randomness: the caller
//! passes the time and the per-connection random values. Verification: unit tests with a simulated
//! headset, an offline replay of a recorded hardware session, and one hardware run through
//! `server::serve_connection` (one Quest 3, December 2026 firmware: pairing request answered,
//! moving pictures shown at 72 Hz, head poses decoded from the tracking channel and carried in the
//! pictures).
//!
//! Pairing: the headset shows a code and asks the user to confirm on the headset. How the code is
//! derived is not reproduced, so the PC cannot show it; [`Config::accept_pairing`] decides
//! whether the PC answers the pairing exchange at all.

use std::collections::HashMap;

use openlink_proto::disco::{self, ControlRequest, Message, PAIRING_TOPIC, STATE_TOPIC};
use openlink_proto::disco_input::{self, DeviceInput};
use openlink_proto::disco_ripc::Capabilities;
use openlink_proto::disco_ripc::{self, KIND_CALL, KIND_LOOKUP, KIND_SETUP_BUFFER_STREAM, Packet};
use openlink_proto::disco_session::{self as session, SESSION_STREAMING, StreamOffer};
use openlink_proto::disco_video::{self, Picture, PictureConfig};
use openlink_proto::reflect::{
    self, DiscoTracking, FovPort, FrameData, FrameTiming, RenderPose, djb2,
};

/// RUNTIMEIPC topics: on 0 the headset is the server, on 1 the PC is.
const RIPC_REVERSE_TOPIC: u32 = 0;
const RIPC_TOPIC: u32 = 1;
/// The first stream channel's topic; channels are numbered in `SetupBufferStream` order.
const FIRST_CHANNEL_TOPIC: u32 = 2;
/// Capability ids the PC offers and confirms (as accepted on hardware).
const OFFER_IDS: [u32; 6] = [2, 5, 4, 3, 6, 1];
const CONFIRM_IDS: [u32; 6] = [1, 6, 3, 4, 5, 2];
/// Pictures wait this long after the picture channel's buffer-pool handshake...
const POOL_SETTLE_NS: u64 = 300_000_000;
/// ...or at most this long after the picture topic is created.
const PICTURE_TOPIC_SETTLE_NS: u64 = 4_000_000_000;

/// Calls the headset makes on the PC's server, by name (the response type derives from it).
const METHODS: [&str; 6] = [
    "notifyClientIsReady",
    "commandGotDelivered",
    "sessionGotInvited",
    "sessionInviteOkAck",
    "gpuStreamChannelDidConnect",
    "sessionClientDidTerminate",
];

/// Stream channels whose messages [`Config::record_input`] keeps: tracking and input only. The
/// audio (microphone) and camera channels are never recorded.
pub const RECORDED_CHANNELS: [&str; 5] = [
    "TrackingChannel",
    "DeviceInputChannel",
    "InputControlChannel",
    "HandsChannel",
    "SkeletonChannel",
];

/// Per-connection settings.
#[derive(Clone)]
pub struct Config {
    /// The UUID advertised as `eiu` (16 bytes, and the same as text for the transport name).
    pub uuid: [u8; 16],
    pub uuid_text: String,
    pub display_name: String,
    pub offer: StreamOffer,
    /// Answer a new headset's pairing exchange (it then asks the user to confirm on the headset).
    /// A headset that already trusts this PC (auto-confirm) is answered regardless.
    pub accept_pairing: bool,
    /// Fresh per connection.
    pub server_random: [u8; 32],
    pub system_id: u64,
    pub process_id: u32,
    /// Keep the headset's messages on [`RECORDED_CHANNELS`] for [`DiscoSession::take_recorded`].
    pub record_input: bool,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("offer", &self.offer)
            .field("accept_pairing", &self.accept_pairing)
            .finish_non_exhaustive()
    }
}

/// Things the caller may want to report.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The headset asks to pair. `auto_confirm`: it already trusts this PC (a reconnect).
    /// `answered`: the session goes ahead (always for a reconnect, else only with
    /// [`Config::accept_pairing`]).
    PairingRequested {
        auto_confirm: bool,
        answered: bool,
    },
    /// `ConcludePairing` result (2 = success).
    PairingConcluded(Option<u32>),
    SessionInvited {
        session_type: u32,
    },
    PictureChannelReady,
    /// The first head pose arrived on the tracking channel (pictures carry it from now on).
    HeadTracking,
    /// The first controller state arrived on the device-input channel.
    ControllerInput,
    Disconnected,
    UnknownCall {
        method: u32,
    },
    /// A state- or pairing-topic message the session does not answer.
    UnknownControl {
        topic: u32,
        version: u32,
        ty: u32,
    },
}

/// Field of view used until the invite gives the headset's own (one Quest 3's lens angles).
pub fn default_fov() -> [FovPort; 2] {
    [
        FovPort::from_degrees(44.0, 55.0, 54.0, 40.0),
        FovPort::from_degrees(44.0, 55.0, 40.0, 54.0),
    ]
}

#[derive(Debug)]
pub struct DiscoSession {
    cfg: Config,
    decoder: disco::Decoder,
    channels: Vec<String>,
    picture_topic: Option<u32>,
    picture_topic_at: u64,
    pool_handshake_at: Option<u64>,
    mesh_sent: bool,
    session_types: HashMap<Vec<u8>, u32>,
    head: Option<RenderPose>,
    tracking: Option<DiscoTracking>,
    /// Tracking messages decoded so far.
    tracking_count: u64,
    fov: [FovPort; 2],
    frame: u64,
    events: Vec<Event>,
    recorded: Vec<(String, Vec<u8>)>,
    input: Option<DeviceInput>,
    /// The current pairing exchange is being answered.
    pairing_answered: bool,
    /// The headset's clock minus ours (ns): from the best recent clock-sync round trip, or
    /// before the first one completes, from the newest request alone.
    headset_offset_ns: Option<i64>,
    /// Microphone blocks not yet taken (at most [`MAX_MICROPHONE_BLOCKS`]).
    microphone: Vec<Vec<u8>>,
    /// Recent complete clock-sync round trips: `(round trip, offset)` in ns, oldest first.
    clock_samples: std::collections::VecDeque<(i64, i64)>,
}

/// Microphone blocks kept between two calls to `take_microphone` (half a second); older ones
/// are dropped.
const MAX_MICROPHONE_BLOCKS: usize = 50;

/// Clock-sync round trips kept; the one with the shortest round trip gives the offset.
const CLOCK_SAMPLES: usize = 16;

impl DiscoSession {
    pub fn new(cfg: Config) -> Self {
        Self {
            cfg,
            decoder: disco::Decoder::new(),
            channels: Vec::new(),
            picture_topic: None,
            picture_topic_at: 0,
            pool_handshake_at: None,
            mesh_sent: false,
            session_types: HashMap::new(),
            head: None,
            tracking: None,
            tracking_count: 0,
            fov: default_fov(),
            frame: 0,
            events: Vec::new(),
            recorded: Vec::new(),
            input: None,
            pairing_answered: false,
            headset_offset_ns: None,
            clock_samples: std::collections::VecDeque::new(),
            microphone: Vec::new(),
        }
    }

    /// Decrypted bytes from the headset; returns the encoded replies to send, in order.
    pub fn receive(
        &mut self,
        data: &[u8],
        now_ns: u64,
    ) -> Result<Vec<u8>, openlink_proto::error::ProtoError> {
        self.decoder.push(data);
        let mut out = Vec::new();
        while let Some(m) = self.decoder.next_message()? {
            for r in self.handle(&m, now_ns) {
                out.extend(r.encode());
            }
        }
        Ok(out)
    }

    /// Events since the last call.
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Messages kept for recording since the last call: channel name and channel payload.
    pub fn take_recorded(&mut self) -> Vec<(String, Vec<u8>)> {
        std::mem::take(&mut self.recorded)
    }

    /// The newest head pose from the tracking channel.
    pub fn head_pose(&self) -> Option<RenderPose> {
        self.head
    }

    /// The newest tracking message (head and tracked controllers), and how many have arrived.
    pub fn tracking(&self) -> Option<(&DiscoTracking, u64)> {
        self.tracking.as_ref().map(|t| (t, self.tracking_count))
    }

    /// The lenses' field of view, from the headset's invite (Quest 3 values before it).
    pub fn lens_fov(&self) -> [FovPort; 2] {
        self.fov
    }

    /// The newest controller state from the device-input channel.
    pub fn device_input(&self) -> Option<DeviceInput> {
        self.input
    }

    /// The microphone blocks received since the last call, oldest first: 48 kHz mono signed
    /// 16-bit samples, 10 ms each.
    pub fn take_microphone(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.microphone)
    }

    /// A vibration command for one controller (amplitude 0 stops it), on the haptics channel.
    /// `None` until the headset has set that channel up.
    pub fn haptic(
        &self,
        hand: openlink_proto::disco_haptics::Hand,
        amplitude: f32,
        frequency_hz: f32,
        now_ns: u64,
    ) -> Option<Vec<u8>> {
        let topic = self.channel_topic("HapticChannel")?;
        let when = self.headset_time_ns(now_ns) as f64 / 1e9;
        let body =
            openlink_proto::disco_haptics::simple_haptic(hand, amplitude, frequency_hz, when);
        Some(
            Message {
                topic,
                body: disco_video::channel_payload(&body),
            }
            .encode(),
        )
    }

    /// Whether the headset is ready for pictures.
    pub fn picture_ready(&self, now_ns: u64) -> bool {
        self.picture_topic.is_some()
            && (self
                .pool_handshake_at
                .is_some_and(|t| now_ns.saturating_sub(t) >= POOL_SETTLE_NS)
                || now_ns.saturating_sub(self.picture_topic_at) >= PICTURE_TOPIC_SETTLE_NS)
    }

    /// One encoded picture message (HEVC access unit, side by side, bottom-up), carrying the
    /// newest head pose. `None` until [`Self::picture_ready`].
    pub fn picture(&mut self, access_unit: &[u8], now_ns: u64) -> Option<Vec<u8>> {
        self.rendered_picture(access_unit, self.head, self.fov, now_ns)
    }

    /// Like [`Self::picture`], for a picture rendered elsewhere (the SteamVR driver): with the
    /// head pose and field of view it was rendered with, which the headset reprojects from.
    pub fn rendered_picture(
        &mut self,
        access_unit: &[u8],
        render_pose: Option<RenderPose>,
        fov: [FovPort; 2],
        now_ns: u64,
    ) -> Option<Vec<u8>> {
        if !self.picture_ready(now_ns) {
            return None;
        }
        let topic = self.picture_topic?;
        // Times in the frame go on the headset's clock: aim the picture two refresh periods ahead.
        let headset_now_ns = self.headset_time_ns(now_ns);
        let now_s = headset_now_ns as f64 / 1e9;
        let lead_s = 2.0 / f64::from(self.cfg.offer.refresh_hz.max(1));
        let meta = disco_video::metadata_section(&reflect::frame_data(&FrameData {
            render_pose,
            fov: Some(fov),
            present_index: self.frame,
            timing: FrameTiming {
                target_deadline_s: now_s + lead_s,
                target_vsync_s: now_s + lead_s,
                pc_present_begin_s: now_s,
                estimated_gpu_end_s: now_s,
            },
        }));
        let body = Picture {
            frame_id: self.frame,
            // The packet's number within this picture, not a running count: the headset rejects
            // numbers over 2048, which a running count passes after 2048 pictures.
            packet: 0,
            timestamp_ns: headset_now_ns,
            metadata: &meta,
            config: Some(PictureConfig {
                width: self.cfg.offer.width as i32,
                height: self.cfg.offer.height as i32,
            }),
            access_unit,
        }
        .encode()
        .ok()?;
        self.frame += 1;
        Some(Message { topic, body }.encode())
    }

    /// `now_ns` (this side's clock) on the headset's clock. Unchanged before the first
    /// clock-sync request.
    pub fn headset_time_ns(&self, now_ns: u64) -> u64 {
        (now_ns as i64)
            .saturating_add(self.headset_offset_ns.unwrap_or(0))
            .max(0) as u64
    }

    fn channel_topic(&self, name: &str) -> Option<u32> {
        let i = self.channels.iter().position(|c| c == name)?;
        Some(FIRST_CHANNEL_TOPIC + i as u32)
    }

    fn handle(&mut self, m: &Message, now_ns: u64) -> Vec<Message> {
        let reply = |body: Vec<u8>| {
            vec![Message {
                topic: m.topic,
                body,
            }]
        };
        if m.topic == STATE_TOPIC || m.topic == PAIRING_TOPIC {
            return self.control(m, now_ns);
        }
        if m.topic >= STATE_TOPIC {
            return Vec::new();
        }
        let b = &m.body;
        if m.topic >= FIRST_CHANNEL_TOPIC && Some(m.topic) != self.picture_topic {
            if disco_video::is_channel_handshake(b) {
                let mut out = reply(b.clone());
                if !self.mesh_sent && Some(m.topic) == self.channel_topic("MeshChannel") {
                    self.mesh_sent = true;
                    if let Ok(mesh) = reflect::rectify_mesh(
                        0,
                        self.cfg.offer.width as i32,
                        self.cfg.offer.height as i32,
                    ) {
                        out.push(Message {
                            topic: m.topic,
                            body: disco_video::channel_payload(&mesh),
                        });
                    }
                }
                return out;
            }
            if self.cfg.record_input {
                let i = (m.topic - FIRST_CHANNEL_TOPIC) as usize;
                if let Some(name) = self.channels.get(i) {
                    if RECORDED_CHANNELS.contains(&name.as_str()) {
                        self.recorded.push((name.clone(), b.clone()));
                    }
                }
            }
            if Some(m.topic) == self.channel_topic("AudioChannel") {
                if let Some(a) = disco_video::channel_body(b)
                    .and_then(|p| openlink_proto::disco_audio::parse_audio(p).ok())
                {
                    if self.microphone.len() == MAX_MICROPHONE_BLOCKS {
                        self.microphone.remove(0);
                    }
                    self.microphone.push(a.samples.to_vec());
                }
                return Vec::new();
            }
            if Some(m.topic) == self.channel_topic("TrackingChannel") {
                if let Some(t) =
                    disco_video::channel_body(b).and_then(|t| reflect::parse_tracking(t).ok())
                {
                    if self.head.is_none() {
                        self.events.push(Event::HeadTracking);
                    }
                    self.head = Some(t.head.pose);
                    self.tracking = Some(t);
                    self.tracking_count += 1;
                }
                return Vec::new();
            }
            if Some(m.topic) == self.channel_topic("DeviceInputChannel") {
                if let Some(input) = disco_video::channel_body(b)
                    .and_then(|p| disco_input::parse_device_input(p).ok())
                {
                    if self.input.is_none() {
                        self.events.push(Event::ControllerInput);
                    }
                    self.input = Some(input);
                }
                return Vec::new();
            }
        }
        // The picture channel's buffer-pool handshake: answer the first pass only.
        if b.len() >= 60 && b[18] == 0x52 {
            if self.pool_handshake_at.is_some() {
                return Vec::new();
            }
            self.pool_handshake_at = Some(now_ns);
            let mut a = b.clone();
            a[18 + 37] = 1;
            return reply(a);
        }
        let Ok(p) = Packet::decode(b) else {
            return Vec::new();
        };
        if let Some(kind) = p.handshake_kind() {
            return self.ripc_handshake(m.topic, kind, &p);
        }
        let Some(call) = p.call() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut send = |topic: u32, r: Result<Packet, _>| {
            if let Ok(r) = r {
                out.push(Message {
                    topic,
                    body: r.encode(),
                });
            }
        };
        match call.kind {
            KIND_LOOKUP => send(m.topic, disco_ripc::lookup_reply(&p)),
            KIND_SETUP_BUFFER_STREAM => {
                if let Ok(setup) = disco_ripc::parse_setup_buffer_stream(&p.body) {
                    if setup.stream == "MeshChannel" {
                        // A new streaming session numbers its channels afresh.
                        self.channels.clear();
                        self.mesh_sent = false;
                    }
                    tracing::debug!(
                        name = %setup.stream,
                        topic = FIRST_CHANNEL_TOPIC + self.channels.len() as u32,
                        "stream channel"
                    );
                    self.channels.push(setup.stream.clone());
                    send(
                        m.topic,
                        disco_ripc::setup_buffer_stream_reply(&p, &setup, 1),
                    );
                }
            }
            KIND_CALL if !call.from_server => {
                let Some(name) = METHODS.iter().find(|n| djb2(n) == call.method) else {
                    self.events.push(Event::UnknownCall {
                        method: call.method,
                    });
                    return Vec::new();
                };
                send(m.topic, disco_ripc::call_success_reply(&p, name));
                let handle = p.header[9..17].to_vec();
                match *name {
                    "sessionGotInvited" => {
                        if let Ok(c) = disco_ripc::parse_call(&p.body)
                            && let Ok(inv) = session::parse_invite(c.records)
                        {
                            if let Some(fov) = reflect::invite_lens_fov(&inv.records) {
                                self.fov = fov;
                            }
                            self.session_types.insert(handle, inv.session_type);
                            self.events.push(Event::SessionInvited {
                                session_type: inv.session_type,
                            });
                            send(
                                RIPC_TOPIC,
                                session::invite_accepted(&p, &inv, &self.cfg.offer),
                            );
                        }
                    }
                    "sessionInviteOkAck"
                        if self.session_types.get(&handle) == Some(&SESSION_STREAMING) =>
                    {
                        send(
                            m.topic,
                            session::gpu_stream_channel_did_create(&p, &self.cfg.offer),
                        );
                    }
                    "sessionClientDidTerminate" => self.events.push(Event::Disconnected),
                    _ => {}
                }
            }
            _ => {}
        }
        out
    }

    fn ripc_handshake(&mut self, topic: u32, kind: u16, p: &Packet) -> Vec<Message> {
        let caps = match kind {
            // The headset's offer (it is the client): answer with its ids and name.
            1 => disco_ripc::decode_capabilities(&p.body).map(|peer| Capabilities {
                ids: peer.ids,
                system_id: self.cfg.system_id,
                process_id: self.cfg.process_id,
                transport_name: peer.transport_name,
            }),
            // The headset's answer to the PC's offer: confirm.
            2 => Some(Capabilities::ids_only(CONFIRM_IDS.to_vec())),
            _ => None,
        };
        caps.and_then(|c| disco_ripc::handshake(kind + 1, &c))
            .map(|r| {
                vec![Message {
                    topic,
                    body: r.encode(),
                }]
            })
            .unwrap_or_default()
    }

    fn control(&mut self, m: &Message, now_ns: u64) -> Vec<Message> {
        let Some(req) = disco::classify(m) else {
            return Vec::new();
        };
        let body = match req {
            ControlRequest::Connect => {
                disco::connect_ack(&m.body, &self.cfg.uuid, &self.cfg.display_name).ok()
            }
            ControlRequest::ClockSync => {
                if let Some(t) = m.body.get(8..16) {
                    let headset_ns = u64::from_le_bytes(t.try_into().expect("8 bytes"));
                    // Only a rough offset (off by the one-way delay) until a round trip completes.
                    if self.clock_samples.is_empty() {
                        self.headset_offset_ns = Some(headset_ns as i64 - now_ns as i64);
                    }
                }
                disco::clock_sync_reply(&m.body, now_ns, now_ns).ok()
            }
            ControlRequest::ClockSyncResult {
                pc_sent_ns,
                headset_received_ns,
                headset_sent_ns,
            } => {
                self.clock_round_trip(pc_sent_ns, headset_received_ns, headset_sent_ns, now_ns);
                None
            }
            ControlRequest::TopicCreate { index } => {
                return self.topic_create(m, index, now_ns);
            }
            ControlRequest::Disconnect => {
                self.events.push(Event::Disconnected);
                Some(disco::ack(0x21))
            }
            ControlRequest::PairingRequest { auto_confirm } => {
                self.pairing_answered = auto_confirm || self.cfg.accept_pairing;
                self.events.push(Event::PairingRequested {
                    auto_confirm,
                    answered: self.pairing_answered,
                });
                self.pairing_answered.then(|| disco::ack(0x11))
            }
            ControlRequest::ExchangingCert => self
                .pairing_answered
                .then(|| disco::exchanging_cert_ack(&[], &[], &self.cfg.server_random)),
            ControlRequest::AwaitingUser => self.pairing_answered.then(|| disco::ack(0x31)),
            ControlRequest::ConcludePairing { result } => {
                self.events.push(Event::PairingConcluded(result));
                None
            }
            ControlRequest::Other { version, ty } => {
                self.events.push(Event::UnknownControl {
                    topic: m.topic,
                    version,
                    ty,
                });
                None
            }
        };
        body.map(|body| {
            vec![Message {
                topic: m.topic,
                body,
            }]
        })
        .unwrap_or_default()
    }

    /// One complete clock-sync exchange: our reply left at `pc_sent`, the headset received it at
    /// `hs_received` and answered at `hs_sent`, which arrived at `now`. Standard four-time
    /// estimate; the sample with the shortest round trip among the recent ones is used, since
    /// queueing delay makes the two directions unequal.
    fn clock_round_trip(&mut self, pc_sent: u64, hs_received: u64, hs_sent: u64, now: u64) {
        let (t0, t1, t2, t3) = (
            pc_sent as i64,
            hs_received as i64,
            hs_sent as i64,
            now as i64,
        );
        let rtt = (t3 - t0) - (t2 - t1);
        if rtt < 0 || t3 < t0 {
            return;
        }
        let offset = ((t1 - t0) + (t2 - t3)) / 2;
        if self.clock_samples.len() == CLOCK_SAMPLES {
            self.clock_samples.pop_front();
        }
        self.clock_samples.push_back((rtt, offset));
        if let Some(&(_, best)) = self.clock_samples.iter().min_by_key(|s| s.0) {
            self.headset_offset_ns = Some(best);
        }
    }

    /// The shortest recent clock-sync round trip (ns), once one has completed.
    pub fn clock_round_trip_ns(&self) -> Option<i64> {
        self.clock_samples.iter().map(|s| s.0).min()
    }

    fn topic_create(&mut self, m: &Message, index: u32, now_ns: u64) -> Vec<Message> {
        let mfs = if index >= FIRST_CHANNEL_TOPIC {
            1 << 20
        } else {
            32768
        };
        let Ok(ack) = disco::topic_create_ack(&m.body, mfs) else {
            return Vec::new();
        };
        let mut out = vec![Message {
            topic: STATE_TOPIC,
            body: ack,
        }];
        // The picture channel's topic is created with these two flag bytes.
        if index >= FIRST_CHANNEL_TOPIC && m.body[16] == 0x03 && m.body[17] == 0x11 {
            self.picture_topic = Some(index);
            self.picture_topic_at = now_ns;
            self.pool_handshake_at = None;
            self.events.push(Event::PictureChannelReady);
        }
        if index == RIPC_TOPIC {
            let name = format!("highwind_FixedLan_{}", self.cfg.uuid_text);
            let caps = Capabilities {
                ids: OFFER_IDS.to_vec(),
                system_id: self.cfg.system_id,
                process_id: self.cfg.process_id,
                transport_name: name.into_bytes(),
            };
            if let Some(p) = disco_ripc::handshake(1, &caps) {
                out.push(Message {
                    topic: RIPC_REVERSE_TOPIC,
                    body: p.encode(),
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlink_proto::reflect::V0Struct;

    fn cfg() -> Config {
        Config {
            uuid: [0x11; 16],
            uuid_text: "11111111-1111-1111-1111-111111111111".into(),
            display_name: "OpenLink".into(),
            offer: StreamOffer::default(),
            accept_pairing: true,
            server_random: [7; 32],
            system_id: 42,
            process_id: 5,
            record_input: false,
        }
    }

    fn control(topic: u32, version: u32, ty: u32, len: usize) -> Message {
        let mut body = vec![0u8; len];
        body[0..4].copy_from_slice(&version.to_le_bytes());
        body[4..8].copy_from_slice(&ty.to_le_bytes());
        Message { topic, body }
    }

    fn decode_all(bytes: &[u8]) -> Vec<Message> {
        let mut d = disco::Decoder::new();
        d.push(bytes);
        std::iter::from_fn(|| d.next_message().unwrap()).collect()
    }

    fn topic_create(index: u32, picture: bool) -> Message {
        let mut m = control(STATE_TOPIC, 2, 0x50, 56);
        m.body[44..48].copy_from_slice(&index.to_le_bytes());
        if picture {
            m.body[16] = 0x03;
            m.body[17] = 0x11;
        }
        m
    }

    fn call(kind: u32, method: u32, body: Vec<u8>) -> Message {
        let mut h = vec![0u8; 32];
        h[0] = 0x3e;
        h[1..5].copy_from_slice(&kind.to_le_bytes());
        h[5..9].copy_from_slice(&(body.len() as u32).to_le_bytes());
        h[9] = 0x99;
        h[22..26].copy_from_slice(&method.to_le_bytes());
        Message {
            topic: RIPC_TOPIC,
            body: Packet { header: h, body }.encode(),
        }
    }

    fn setup(stream: &str) -> Message {
        let mut inner = Vec::new();
        for s in ["LinkStreamingClient", "LinkDiscoServer", stream] {
            inner.push(s.len() as u8);
            inner.extend(s.as_bytes());
        }
        inner.extend([2u8, 0]);
        let mut body = vec![(inner.len() * 2) as u8];
        body.extend(inner);
        call(KIND_SETUP_BUFFER_STREAM, 0, body)
    }

    #[test]
    fn connect_clock_and_ripc_offer() {
        let mut s = DiscoSession::new(cfg());
        let mut wire = control(STATE_TOPIC, 2, 0x10, 208).encode();
        wire.extend(control(STATE_TOPIC, 1, 0x30, 16).encode());
        wire.extend(topic_create(1, false).encode());
        let out = decode_all(&s.receive(&wire, 1000).unwrap());
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].kind(), Some((2, 0x11)));
        assert_eq!(&out[0].body[16..32], &[0x11; 16]);
        assert_eq!(out[1].kind(), Some((1, 0x31)));
        assert_eq!(&out[1].body[16..24], &1000u64.to_le_bytes());
        assert_eq!(out[2].kind(), Some((2, 0x51)));
        assert_eq!(out[3].topic, RIPC_REVERSE_TOPIC);
        let p = Packet::decode(&out[3].body).unwrap();
        assert_eq!(p.handshake_kind(), Some(1));
        let caps = disco_ripc::decode_capabilities(&p.body).unwrap();
        assert_eq!(caps.ids, OFFER_IDS);
        assert!(caps.transport_name.ends_with(b"-111111111111"));
    }

    #[test]
    fn pairing_is_answered_only_when_accepted() {
        let exchange = |auto_confirm: bool| {
            let mut req = control(PAIRING_TOPIC, 3, 0x10, 48);
            req.body[12] = u8::from(auto_confirm);
            [
                req.encode(),
                control(PAIRING_TOPIC, 1, 0x20, 304).encode(),
                control(PAIRING_TOPIC, 1, 0x30, 8).encode(),
            ]
            .concat()
        };
        let mut s = DiscoSession::new(cfg());
        let out = decode_all(&s.receive(&exchange(false), 0).unwrap());
        assert_eq!(out.len(), 3);
        assert_eq!(&out[1].body[16..48], &[7; 32]);
        assert_eq!(
            s.take_events(),
            vec![Event::PairingRequested {
                auto_confirm: false,
                answered: true
            }]
        );

        let mut c = cfg();
        c.accept_pairing = false;
        // A new headset is not answered without accept_pairing...
        let mut s = DiscoSession::new(c.clone());
        assert!(s.receive(&exchange(false), 0).unwrap().is_empty());
        assert_eq!(
            s.take_events(),
            vec![Event::PairingRequested {
                auto_confirm: false,
                answered: false
            }]
        );
        // ...but one that already trusts this PC is.
        let mut s = DiscoSession::new(c);
        assert_eq!(decode_all(&s.receive(&exchange(true), 0).unwrap()).len(), 3);
    }

    #[test]
    fn clock_sync_gives_the_headset_clock() {
        let mut s = DiscoSession::new(cfg());
        assert_eq!(s.headset_time_ns(1_000), 1_000);
        let mut req = control(STATE_TOPIC, 1, 0x30, 16);
        req.body[8..16].copy_from_slice(&90_000_000_000_000u64.to_le_bytes());
        let out = decode_all(&s.receive(&req.encode(), 1_000_000_000_000).unwrap());
        assert_eq!(out.len(), 1, "clock-sync reply");
        assert_eq!(s.headset_time_ns(1_000_000_000_500), 90_000_000_000_500);
    }

    #[test]
    fn clock_round_trips_correct_the_offset() {
        let mut s = DiscoSession::new(cfg());
        // The headset's clock is 5 s ahead; each direction takes 1 ms, except one slow sample.
        let ahead = 5_000_000_000u64;
        let result = |pc_sent: u64, out: u64, back: u64| {
            let mut m = control(STATE_TOPIC, 1, 0x32, 32);
            let hs_received = pc_sent + ahead + out;
            m.body[8..16].copy_from_slice(&pc_sent.to_le_bytes());
            m.body[16..24].copy_from_slice(&hs_received.to_le_bytes());
            m.body[24..32].copy_from_slice(&(hs_received + 100).to_le_bytes());
            (m, pc_sent + out + 100 + back)
        };
        let (m, now) = result(10_000_000, 9_000_000, 1_000_000);
        assert!(s.receive(&m.encode(), now).unwrap().is_empty(), "no answer");
        assert_eq!(s.clock_round_trip_ns(), Some(10_000_000));
        let (m, now) = result(20_000_000, 1_000_000, 1_000_000);
        s.receive(&m.encode(), now).unwrap();
        assert_eq!(s.clock_round_trip_ns(), Some(2_000_000));
        assert_eq!(s.headset_time_ns(1_000), 1_000 + ahead);
        // A later request alone no longer moves the offset.
        let mut req = control(STATE_TOPIC, 1, 0x30, 16);
        req.body[8..16].copy_from_slice(&1u64.to_le_bytes());
        s.receive(&req.encode(), 30_000_000).unwrap();
        assert_eq!(s.headset_time_ns(1_000), 1_000 + ahead);
    }

    #[test]
    fn queues_microphone_blocks() {
        let mut s = DiscoSession::new(cfg());
        let wire = [
            setup("MeshChannel").encode(),
            setup("AudioChannel").encode(),
        ]
        .concat();
        s.receive(&wire, 0).unwrap();
        let block = openlink_proto::disco_audio::audio_message(&[1, 0, 2, 0], 5);
        for _ in 0..MAX_MICROPHONE_BLOCKS + 3 {
            let m = Message {
                topic: FIRST_CHANNEL_TOPIC + 1,
                body: disco_video::channel_payload(&block),
            };
            assert!(s.receive(&m.encode(), 0).unwrap().is_empty());
        }
        let got = s.take_microphone();
        assert_eq!(got.len(), MAX_MICROPHONE_BLOCKS, "oldest dropped");
        assert_eq!(got[0], vec![1, 0, 2, 0]);
        assert!(s.take_microphone().is_empty());
    }

    #[test]
    fn records_only_tracking_and_input_channels() {
        let mut c = cfg();
        c.record_input = true;
        let mut s = DiscoSession::new(c);
        let wire = [
            setup("MeshChannel").encode(),
            setup("TrackingChannel").encode(),
            setup("AudioChannel").encode(),
        ]
        .concat();
        s.receive(&wire, 0).unwrap();
        let data = disco_video::channel_payload(&[1, 2, 3, 4]);
        for topic in [2, 3, 4] {
            let m = Message {
                topic,
                body: data.clone(),
            };
            s.receive(&m.encode(), 0).unwrap();
        }
        assert_eq!(
            s.take_recorded(),
            vec![("TrackingChannel".to_string(), data)]
        );
        assert!(s.take_recorded().is_empty());
    }

    #[test]
    fn unanswered_pairing_message_is_reported() {
        // The older version-1 PairingReq is not answered, but it must not pass silently.
        let mut s = DiscoSession::new(cfg());
        let wire = control(PAIRING_TOPIC, 1, 0x10, 40).encode();
        assert!(s.receive(&wire, 0).unwrap().is_empty());
        assert_eq!(
            s.take_events(),
            vec![Event::UnknownControl {
                topic: PAIRING_TOPIC,
                version: 1,
                ty: 0x10
            }]
        );
    }

    #[test]
    fn streaming_session_reaches_pictures() {
        let mut s = DiscoSession::new(cfg());
        // Invite to a streaming session.
        let mut inv = V0Struct::new();
        inv.raw("::xrs::XrsSessionType", "sessionType", &3u32.to_le_bytes());
        let mut msg = V0Struct::new();
        msg.nested("::xrs::XrsInvite", "invite", &inv)
            .raw(
                "::xrs::XrsSessionFeatures",
                "inviteSessionFeatures",
                &[0; 4],
            )
            .raw("::xrs::XrsChannelInfoList", "clientChannelInfo", &[0; 4]);
        let mut body = vec![1u8, 0];
        body.extend(djb2("sessionGotInvited").to_le_bytes());
        body.extend(0u32.to_le_bytes());
        body.extend(msg.body());
        let out = decode_all(
            &s.receive(
                &call(KIND_CALL, djb2("sessionGotInvited"), body).encode(),
                0,
            )
            .unwrap(),
        );
        assert_eq!(out.len(), 2, "reply and sessionInviteAccepted");
        let ev = Packet::decode(&out[1].body).unwrap().call().unwrap();
        assert_eq!(ev.method, djb2("sessionInviteAccepted"));

        let mut ack = vec![1u8, 0];
        ack.extend(djb2("sessionInviteOkAck").to_le_bytes());
        ack.extend([0u8; 8]);
        let out = decode_all(
            &s.receive(
                &call(KIND_CALL, djb2("sessionInviteOkAck"), ack).encode(),
                0,
            )
            .unwrap(),
        );
        assert_eq!(out.len(), 2, "reply and gpuStreamChannelDidCreate");

        // Channels: mesh first (topic 2), tracking second (topic 3) here.
        let wire = [
            setup("MeshChannel").encode(),
            setup("TrackingChannel").encode(),
        ]
        .concat();
        assert_eq!(decode_all(&s.receive(&wire, 0).unwrap()).len(), 2);
        let mut hs = vec![0u8; 30];
        hs[18] = 3;
        let out = decode_all(
            &s.receive(&Message { topic: 2, body: hs }.encode(), 0)
                .unwrap(),
        );
        assert_eq!(out.len(), 2, "echo and mesh");
        assert!(disco_video::channel_body(&out[1].body).is_some());

        // A tracking message on the tracking channel (topic 3) gives the head pose.
        let head = RenderPose {
            orientation: [0.0, 0.0, 0.0, 1.0],
            translation: [0.0, 1.6, 0.0],
            time_s: 12.5,
        };
        let msg = reflect::tracking_message(&[(head, 0)], &head).unwrap();
        let wire = Message {
            topic: 3,
            body: disco_video::channel_payload(&msg),
        };
        assert!(s.receive(&wire.encode(), 0).unwrap().is_empty());
        assert_eq!(s.head_pose(), Some(head));
        assert!(s.take_events().contains(&Event::HeadTracking));
        assert!(s.take_recorded().is_empty()); // recording is off

        // Picture topic, then pool handshake, then pictures after the settle time.
        assert!(s.picture(&[0, 0, 0, 1], 0).is_none());
        s.receive(&topic_create(15, true).encode(), 0).unwrap();
        let mut pool = vec![0u8; 80];
        pool[18] = 0x52;
        let out = decode_all(
            &s.receive(
                &Message {
                    topic: 1,
                    body: pool.clone(),
                }
                .encode(),
                10,
            )
            .unwrap(),
        );
        assert_eq!(out[0].body[55], 1);
        assert!(
            s.receive(
                &Message {
                    topic: 1,
                    body: pool
                }
                .encode(),
                20
            )
            .unwrap()
            .is_empty()
        );
        assert!(s.picture(&[0, 0, 0, 1], 100).is_none());
        let pic = decode_all(&s.picture(&[0, 0, 0, 1, 0x40], POOL_SETTLE_NS + 10).unwrap());
        assert_eq!(pic[0].topic, 15);
        assert!(pic[0].body.ends_with(&[0, 0, 0, 1, 0x40]));
        assert!(s.take_events().contains(&Event::PictureChannelReady));

        // Past 2048 pictures the frame id keeps counting and the packet number stays 0.
        let mut last = Vec::new();
        for i in 0..3000u64 {
            last = s
                .picture(&[0, 0, 0, 1, 0x40], POOL_SETTLE_NS + 20 + i)
                .unwrap();
        }
        let body = &decode_all(&last)[0].body;
        let mut r = &body[5..];
        let mut leb = || {
            let (mut v, mut shift) = (0u64, 0);
            loop {
                let b = r[0];
                r = &r[1..];
                v |= u64::from(b & 0x7f) << shift;
                shift += 7;
                if b & 0x80 == 0 {
                    return v;
                }
            }
        };
        let frame_id = leb();
        assert!(frame_id > 2048, "frame id {frame_id}");
        assert_eq!(leb(), 0, "packet number");
    }

    #[test]
    fn unknown_calls_are_reported_not_answered() {
        let mut s = DiscoSession::new(cfg());
        let body = vec![1u8, 0, 1, 2, 3, 4, 0, 0, 0, 0];
        assert!(
            s.receive(&call(KIND_CALL, 0x1234, body).encode(), 0)
                .unwrap()
                .is_empty()
        );
        assert_eq!(s.take_events(), vec![Event::UnknownCall { method: 0x1234 }]);
    }
}
