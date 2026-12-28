//! The SteamVR driver as a picture source for the Disco session (`docs/driver-link.md`).
//!
//! The driver renders and encodes; this module passes its pictures to the session as they arrive,
//! newest first, each with the head pose it was rendered for, and sends the headset's tracking,
//! controller input and connection state back.
//!
//! What the driver must produce, it learns from the link file, read when SteamVR starts: the
//! frame rate, bit rate and per-eye picture size, `bottom_up=1` (Disco pictures are flipped
//! vertically) and the field of view to render (`fov_up`, `fov_down`, `fov_out`, `fov_in`:
//! thousandths of the tangent, left eye; the right eye is its mirror image). The session names the
//! same field of view to the headset with every picture, so the headset can place the picture.
//!
//! Tracking: the tracking channel's first entry is taken as the left controller and the second as
//! the right (the device-input channel's order); an entry is a pose only while its status flags
//! are non-zero. Controller buttons keep the headset's bits, which are the ones the driver maps.
//!
//! Verification: unit tests and a fake driver on loopback. Not yet run with SteamVR or a headset
//! on this path: which entry is which hand, the vertical flip and the rendered field of view are
//! inferred, not seen.

use std::path::Path;
use std::time::{Duration, Instant};

use openlink_proto::disco_input::{Controller as InputController, DeviceInput};
use openlink_proto::driver_link::{
    Controller, ControllerInput, LinkState, Message, Pose, StreamConfig, Tracking,
};
use openlink_proto::reflect::{DiscoTracking, FovPort, RenderPose, TrackingEntry};

use crate::disco_server::default_fov;
use crate::driver_link_io::{DriverLink, LinkEvent};

/// The driver renders this much wider and taller than the lenses show, so the headset has picture
/// to reproject into when the head turns between render and display.
pub const OVERSCAN: f32 = 1.15;
/// Tracking goes to the driver at most this often.
const TRACKING_EVERY: Duration = Duration::from_millis(4);

/// What the driver is asked to produce.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedSettings {
    pub refresh_hz: u32,
    pub bitrate_mbps: u32,
    /// The whole picture: both eyes side by side.
    pub width: u32,
    pub height: u32,
    /// Per eye, as rendered (left, right).
    pub fov: [FovPort; 2],
}

impl FeedSettings {
    /// The Quest 3 lenses with [`OVERSCAN`].
    pub fn new(refresh_hz: u32, bitrate_mbps: u32, width: u32, height: u32) -> Self {
        let wider = |f: FovPort| FovPort {
            up: f.up * OVERSCAN,
            down: f.down * OVERSCAN,
            left: f.left * OVERSCAN,
            right: f.right * OVERSCAN,
        };
        let lens = default_fov();
        // Keep the two eyes exact mirror images, as the link file can only say.
        let left = wider(lens[0]);
        let right = FovPort {
            left: left.right,
            right: left.left,
            ..left
        };
        Self {
            refresh_hz,
            bitrate_mbps,
            width,
            height,
            fov: [left, right],
        }
    }

    /// The lines of the link file after the port and token.
    pub fn hints(&self) -> String {
        let milli = |t: f32| (t * 1000.0).round() as i32;
        let l = self.fov[0];
        format!(
            "fps={}\nbitrate_mbps={}\neye_width={}\neye_height={}\nbottom_up=1\n\
             fov_up={}\nfov_down={}\nfov_out={}\nfov_in={}\n",
            self.refresh_hz,
            self.bitrate_mbps,
            self.width / 2,
            self.height,
            milli(l.up),
            milli(l.down),
            milli(l.left),
            milli(l.right),
        )
    }

    /// The field of view the driver renders with: the link file's thousandths, read back.
    pub fn rendered_fov(&self) -> [FovPort; 2] {
        let back = |t: f32| (t * 1000.0).round() / 1000.0;
        let l = self.fov[0];
        let left = FovPort {
            up: back(l.up),
            down: back(l.down),
            left: back(l.left),
            right: back(l.right),
        };
        [
            left,
            FovPort {
                left: left.right,
                right: left.left,
                ..left
            },
        ]
    }
}

/// A picture from the driver.
#[derive(Debug, Clone, PartialEq)]
pub struct DriverPicture {
    /// One HEVC access unit, Annex B.
    pub data: Vec<u8>,
    pub render_pose: Option<RenderPose>,
}

/// The driver link with its state.
#[derive(Debug)]
pub struct DriverFeed {
    link: DriverLink,
    settings: FeedSettings,
    state: LinkState,
    config: Option<StreamConfig>,
    /// Waiting for a keyframe: predicted pictures before it cannot be decoded.
    need_key: bool,
    picture: Option<DriverPicture>,
    tracking_seq: u32,
    tracking_sent: Option<(u64, Instant)>,
    /// The size mismatch has been reported.
    size_reported: bool,
    pictures: u64,
    /// Start SteamVR when a headset connects without the driver (`--launch-steamvr`).
    launch_steamvr: bool,
    /// When SteamVR was last started.
    launched: Option<Instant>,
    /// Vibrations from SteamVR not yet sent to the headset.
    haptics: Vec<openlink_proto::driver_link::Haptic>,
}

/// Vibrations kept between two polls; more are dropped (SteamVR sends a few per frame at most).
const MAX_HAPTICS: usize = 64;

impl DriverFeed {
    /// Opens the link and writes the link file into `dir`.
    pub fn start(dir: &Path, settings: FeedSettings) -> Result<Self, String> {
        let link = DriverLink::start_with(dir, &settings.hints())?;
        Ok(Self {
            link,
            settings,
            state: LinkState::Idle,
            config: None,
            need_key: true,
            picture: None,
            tracking_seq: 0,
            tracking_sent: None,
            size_reported: false,
            pictures: 0,
            launch_steamvr: false,
            launched: None,
            haptics: Vec::new(),
        })
    }

    pub fn settings(&self) -> &FeedSettings {
        &self.settings
    }

    pub fn connected(&self) -> bool {
        self.link.connected()
    }

    /// The vibrations SteamVR asked for since the last call, oldest first.
    pub fn take_haptics(&mut self) -> Vec<openlink_proto::driver_link::Haptic> {
        std::mem::take(&mut self.haptics)
    }

    pub fn set_launch_steamvr(&mut self, on: bool) {
        self.launch_steamvr = on;
    }

    /// Starts SteamVR if that is enabled, the driver is not connected and no start was tried
    /// recently ([`crate::steamvr_launch`]). Returns a line for the console when it acted.
    pub fn launch_steamvr_if_needed(&mut self, now: Instant) -> Option<String> {
        if !self.launch_steamvr
            || !crate::steamvr_launch::should_launch(self.connected(), self.launched, now)
        {
            return None;
        }
        self.launched = Some(now);
        Some(match crate::steamvr_launch::launch() {
            Ok(()) => "Starting SteamVR.".into(),
            Err(e) => format!("Could not start SteamVR: {e}"),
        })
    }

    /// Pictures received from the driver and kept (some may have been replaced by newer ones).
    pub fn pictures(&self) -> u64 {
        self.pictures
    }

    /// Reads what the driver sent. Returns lines for the console.
    pub fn poll(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        while let Some(ev) = self.link.try_event() {
            match ev {
                LinkEvent::Connected => {
                    lines.push("SteamVR driver connected.".into());
                    self.picture = None;
                    self.need_key = true;
                    self.link.send(Message::Status(self.state));
                    self.link.send(Message::KeyframeRequest);
                }
                LinkEvent::Config(c) => {
                    if (c.width, c.height) != (self.settings.width, self.settings.height)
                        && !self.size_reported
                    {
                        self.size_reported = true;
                        lines.push(format!(
                            "SteamVR renders {}x{}, but {}x{} was offered to the headset: restart SteamVR so the driver reads the new size.",
                            c.width, c.height, self.settings.width, self.settings.height
                        ));
                    }
                    self.config = Some(c);
                }
                LinkEvent::Frame(f) => {
                    if !self.wants_pictures() || !self.size_matches() {
                        continue;
                    }
                    if f.keyframe {
                        self.need_key = false;
                    } else if self.need_key {
                        continue;
                    }
                    if !(f.data.starts_with(&[0, 0, 1]) || f.data.starts_with(&[0, 0, 0, 1])) {
                        self.need_key = true;
                        self.link.send(Message::KeyframeRequest);
                        continue;
                    }
                    // Newest wins. A predicted picture must not replace one that was never sent,
                    // or its reference is lost: then wait for a keyframe instead.
                    if self.picture.is_some() && !f.keyframe {
                        self.picture = None;
                        self.need_key = true;
                        self.link.send(Message::KeyframeRequest);
                        continue;
                    }
                    self.pictures += 1;
                    self.picture = Some(DriverPicture {
                        data: f.data,
                        render_pose: f.render_pose.map(render_pose),
                    });
                }
                LinkEvent::Haptic(h) => {
                    if self.haptics.len() < MAX_HAPTICS {
                        self.haptics.push(h);
                    }
                }
                LinkEvent::Bye => lines.push("SteamVR is closing.".into()),
                LinkEvent::Disconnected => {
                    lines.push("SteamVR driver disconnected.".into());
                    self.picture = None;
                    self.need_key = true;
                    self.config = None;
                    self.size_reported = false;
                }
            }
        }
        lines
    }

    fn wants_pictures(&self) -> bool {
        matches!(self.state, LinkState::Starting | LinkState::Streaming)
    }

    fn size_matches(&self) -> bool {
        self.config
            .as_ref()
            .is_none_or(|c| (c.width, c.height) == (self.settings.width, self.settings.height))
    }

    /// The newest picture not yet taken.
    pub fn take_picture(&mut self) -> Option<DriverPicture> {
        self.picture.take()
    }

    /// Tells the driver about the headset connection. Entering `Starting` asks for a keyframe.
    pub fn set_state(&mut self, s: LinkState) {
        if self.state == s {
            return;
        }
        self.state = s;
        self.link.send(Message::Status(s));
        if s == LinkState::Starting {
            self.picture = None;
            self.need_key = true;
            self.tracking_sent = None;
            self.link.send(Message::KeyframeRequest);
        }
    }

    /// Sends the newest tracking (message number `count`) unless it was sent already or the last
    /// one went out less than [`TRACKING_EVERY`] ago.
    pub fn send_tracking(
        &mut self,
        tracking: &DiscoTracking,
        count: u64,
        input: Option<DeviceInput>,
        pc_now_ns: u64,
        now: Instant,
    ) {
        if !self.link.connected() {
            return;
        }
        if let Some((last, at)) = self.tracking_sent {
            if last == count || now.duration_since(at) < TRACKING_EVERY {
                return;
            }
        }
        self.tracking_sent = Some((count, now));
        let t = link_tracking(self.tracking_seq, tracking, input, pc_now_ns);
        self.tracking_seq = self.tracking_seq.wrapping_add(1);
        self.link.send(Message::Tracking(t));
    }
}

fn link_pose(p: &RenderPose) -> Pose {
    Pose {
        orientation: p.orientation,
        position: p.translation,
        time_ns: (p.time_s * 1e9) as i64,
    }
}

fn render_pose(p: Pose) -> RenderPose {
    RenderPose {
        orientation: p.orientation,
        translation: p.position,
        time_s: p.time_ns as f64 / 1e9,
    }
}

fn link_input(c: InputController) -> ControllerInput {
    ControllerInput {
        pressed: c.buttons,
        touched: c.touches,
        trigger: c.trigger,
        grip: c.grip,
        stick: c.stick,
    }
}

/// The driver link's tracking message for a headset tracking message and the newest input.
pub fn link_tracking(
    sequence: u32,
    t: &DiscoTracking,
    input: Option<DeviceInput>,
    pc_now_ns: u64,
) -> Tracking {
    let tracked =
        |i: usize| -> Option<&TrackingEntry> { t.entries.get(i).filter(|e| e.status_flags != 0) };
    let pose = |i: usize| tracked(i).map(|e| link_pose(&e.body.pose));
    let velocity = |i: usize| {
        tracked(i).map(|e| {
            let (a, l) = (e.body.angular_velocity, e.body.linear_velocity);
            [a[0], a[1], a[2], l[0], l[1], l[2]]
        })
    };
    let head = link_pose(&t.head.pose);
    Tracking {
        sequence,
        age_ns: (pc_now_ns as i64).saturating_sub(head.time_ns),
        head: Some(head),
        left: Controller {
            pose: pose(0),
            input: input.and_then(|i| i.left).map(link_input),
        },
        right: Controller {
            pose: pose(1),
            input: input.and_then(|i| i.right).map(link_input),
        },
        velocities: [velocity(0), velocity(1)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlink_proto::reflect::RigidBody;

    fn body(x: f32, t: f64) -> RigidBody {
        RigidBody {
            angular_velocity: [0.1, 0.2, 0.3],
            linear_velocity: [1.0, 2.0, 3.0],
            pose: RenderPose {
                orientation: [0.0, 0.0, 0.0, 1.0],
                translation: [x, 1.0, -0.5],
                time_s: t,
            },
        }
    }

    #[test]
    fn hints_name_the_size_flip_and_field_of_view() {
        let s = FeedSettings::new(90, 60, 3840, 1920);
        let h = s.hints();
        for line in [
            "fps=90",
            "bitrate_mbps=60",
            "eye_width=1920",
            "eye_height=1920",
            "bottom_up=1",
        ] {
            assert!(h.lines().any(|l| l == line), "{line} missing from {h}");
        }
        // Quest 3 left eye: up 44, down 55, out 54, in 40 degrees, times the overscan.
        let milli = |d: f32| (d.to_radians().tan() * OVERSCAN * 1000.0).round() as i32;
        for (k, d) in [("up", 44.0), ("down", 55.0), ("out", 54.0), ("in", 40.0)] {
            assert!(
                h.lines().any(|l| l == format!("fov_{k}={}", milli(d))),
                "fov_{k} in {h}"
            );
        }
        let f = s.rendered_fov();
        assert_eq!(f[0].left, f[1].right);
        assert_eq!(f[0].right, f[1].left);
        assert_eq!(f[0].up, milli(44.0) as f32 / 1000.0);
    }

    #[test]
    fn tracking_maps_entries_to_hands_and_skips_untracked_ones() {
        let t = DiscoTracking {
            entries: vec![
                TrackingEntry {
                    body: body(-0.2, 10.0),
                    status_flags: 15,
                },
                TrackingEntry {
                    body: body(0.2, 10.001),
                    status_flags: 0,
                },
                TrackingEntry {
                    body: body(9.0, 0.0),
                    status_flags: 0,
                },
            ],
            head: body(0.0, 10.002),
        };
        let input = DeviceInput {
            left: Some(InputController {
                status: 1,
                buttons: 0x100,
                touches: 0x1,
                trigger: 0.25,
                grip: 0.5,
                stick: [0.1, -0.2],
            }),
            right: None,
        };
        let m = link_tracking(7, &t, Some(input), 10_012_000_000);
        assert_eq!(m.sequence, 7);
        assert_eq!(m.age_ns, 10_000_000);
        assert_eq!(m.head.unwrap().time_ns, 10_002_000_000);
        let left = m.left.pose.unwrap();
        assert_eq!(left.position, [-0.2, 1.0, -0.5]);
        assert_eq!(left.time_ns, 10_000_000_000);
        assert!(m.right.pose.is_none(), "untracked entry");
        let li = m.left.input.unwrap();
        assert_eq!(
            (li.pressed, li.touched, li.trigger, li.grip),
            (0x100, 1, 0.25, 0.5)
        );
        assert!(m.right.input.is_none());
        assert_eq!(m.velocities[0], Some([0.1, 0.2, 0.3, 1.0, 2.0, 3.0]));
        assert_eq!(m.velocities[1], None);
    }
}
