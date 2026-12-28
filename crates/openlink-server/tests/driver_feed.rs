//! The Disco driver feed with a fake driver on loopback: the link file, pictures in, state and
//! tracking out.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use openlink_proto::driver_link::{Decoder, Frame, LinkState, Message, Pose, StreamConfig};
use openlink_proto::reflect::{DiscoTracking, RenderPose, RigidBody, TrackingEntry};
use openlink_server::driver_feed::{DriverFeed, FeedSettings};

fn access_unit(last: u8) -> Vec<u8> {
    vec![0, 0, 0, 1, 0x40, 1, 2, 3, last]
}

struct Driver {
    stream: TcpStream,
    decoder: Decoder,
}

impl Driver {
    fn connect(dir: &std::path::Path) -> Self {
        let text = std::fs::read_to_string(dir.join("driver-link.token")).unwrap();
        let get = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(&format!("{k}=")))
                .unwrap()
                .to_string()
        };
        let hex = get("token");
        let mut token = [0u8; 16];
        for (i, b) in token.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
        }
        let mut stream = TcpStream::connect(("127.0.0.1", get("port").parse().unwrap())).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        stream
            .write_all(&Message::Hello { token, pid: 1 }.encode().unwrap())
            .unwrap();
        Self {
            stream,
            decoder: Decoder::new(),
        }
    }

    fn send(&mut self, m: Message) {
        self.stream.write_all(&m.encode().unwrap()).unwrap();
    }

    /// Reads until `want` matches, polling the feed meanwhile (it answers on the caller's thread).
    fn recv_until(&mut self, feed: &mut DriverFeed, want: impl Fn(&Message) -> bool) -> Message {
        let end = Instant::now() + Duration::from_secs(5);
        let mut buf = [0u8; 4096];
        while Instant::now() < end {
            feed.poll();
            while let Some(m) = self.decoder.next_message().unwrap() {
                if want(&m) {
                    return m;
                }
            }
            if let Ok(n) = self.stream.read(&mut buf) {
                assert!(n > 0, "server closed");
                self.decoder.push(&buf[..n]);
            }
        }
        panic!("timed out");
    }
}

fn eventually<T>(feed: &mut DriverFeed, mut f: impl FnMut(&mut DriverFeed) -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        feed.poll();
        if let Some(v) = f(feed) {
            return v;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("condition not reached");
}

fn dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("openlink-feed-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn frame(id: u64, keyframe: bool, last: u8) -> Message {
    Message::Frame(Frame {
        frame_id: id,
        keyframe,
        render_pose: Some(Pose {
            orientation: [0.0, 0.0, 0.0, 1.0],
            position: [0.0, 1.6, 0.0],
            time_ns: 1_500_000_000,
        }),
        timing: None,
        data: access_unit(last),
    })
}

#[test]
fn link_file_tells_the_driver_what_to_render() {
    let d = dir("hints");
    let feed = DriverFeed::start(&d, FeedSettings::new(90, 120, 3840, 1920)).unwrap();
    let text = std::fs::read_to_string(d.join("driver-link.token")).unwrap();
    for line in [
        "fps=90",
        "bitrate_mbps=120",
        "eye_width=1920",
        "eye_height=1920",
        "bottom_up=1",
    ] {
        assert!(text.lines().any(|l| l == line), "{line}");
    }
    assert!(text.lines().any(|l| l.starts_with("fov_down=")));
    drop(feed);
    assert!(
        !d.join("driver-link.token").exists(),
        "removed with the feed"
    );
}

#[test]
fn pictures_flow_only_while_a_headset_is_connected() {
    let d = dir("frames");
    let mut feed = DriverFeed::start(&d, FeedSettings::new(72, 100, 3840, 1920)).unwrap();
    let mut driver = Driver::connect(&d);
    driver.recv_until(&mut feed, |m| matches!(m, Message::Welcome { .. }));
    driver.recv_until(&mut feed, |m| *m == Message::Status(LinkState::Idle));
    driver.send(Message::StreamConfig(StreamConfig {
        width: 3840,
        height: 1920,
        fps_milli: 72_000,
        bitrate_kbps: 100_000,
    }));

    // No headset yet: dropped, not kept for later.
    driver.send(frame(1, true, 1));
    std::thread::sleep(Duration::from_millis(100));
    feed.poll();
    assert!(feed.take_picture().is_none());

    feed.set_state(LinkState::Starting);
    driver.recv_until(&mut feed, |m| *m == Message::Status(LinkState::Starting));
    driver.recv_until(&mut feed, |m| *m == Message::KeyframeRequest);

    // A predicted picture before any keyframe is useless.
    driver.send(frame(2, false, 2));
    driver.send(frame(3, true, 3));
    let p = eventually(&mut feed, DriverFeed::take_picture);
    assert_eq!(p.data.last(), Some(&3));
    let pose = p.render_pose.unwrap();
    assert_eq!(pose.translation, [0.0, 1.6, 0.0]);
    assert_eq!(pose.time_s, 1.5);
    assert!(feed.take_picture().is_none(), "each picture once");

    // Predicted pictures taken in time follow their keyframe.
    driver.send(frame(4, false, 4));
    assert_eq!(
        eventually(&mut feed, DriverFeed::take_picture).data.last(),
        Some(&4)
    );

    // The headset leaves: pictures stop again.
    feed.set_state(LinkState::Ended);
    driver.recv_until(&mut feed, |m| *m == Message::Status(LinkState::Ended));
    driver.send(frame(5, true, 5));
    std::thread::sleep(Duration::from_millis(100));
    feed.poll();
    assert!(feed.take_picture().is_none());
}

#[test]
fn a_picture_of_another_size_is_not_sent() {
    let d = dir("size");
    let mut feed = DriverFeed::start(&d, FeedSettings::new(72, 100, 3840, 1920)).unwrap();
    let mut driver = Driver::connect(&d);
    driver.recv_until(&mut feed, |m| matches!(m, Message::Welcome { .. }));
    feed.set_state(LinkState::Starting);
    driver.send(Message::StreamConfig(StreamConfig {
        width: 1920,
        height: 1088,
        fps_milli: 72_000,
        bitrate_kbps: 100_000,
    }));
    driver.send(frame(1, true, 1));
    let end = Instant::now() + Duration::from_secs(5);
    let mut lines = Vec::new();
    while Instant::now() < end && !lines.iter().any(|l: &String| l.contains("restart SteamVR")) {
        lines.extend(feed.poll());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        lines.iter().any(|l| l.contains("restart SteamVR")),
        "{lines:?}"
    );
    std::thread::sleep(Duration::from_millis(100));
    feed.poll();
    assert!(feed.take_picture().is_none());
}

#[test]
fn tracking_reaches_the_driver_once_per_message() {
    let d = dir("tracking");
    let mut feed = DriverFeed::start(&d, FeedSettings::new(72, 100, 3840, 1920)).unwrap();
    let mut driver = Driver::connect(&d);
    driver.recv_until(&mut feed, |m| matches!(m, Message::Welcome { .. }));
    eventually(&mut feed, |f| f.connected().then_some(()));
    let body = |x: f32| RigidBody {
        angular_velocity: [0.0; 3],
        linear_velocity: [0.0; 3],
        pose: RenderPose {
            orientation: [0.0, 0.0, 0.0, 1.0],
            translation: [x, 1.0, 0.0],
            time_s: 2.0,
        },
    };
    let t = DiscoTracking {
        entries: vec![
            TrackingEntry {
                body: body(-0.3),
                status_flags: 15,
            },
            TrackingEntry {
                body: body(0.3),
                status_flags: 15,
            },
        ],
        head: body(0.0),
    };
    let start = Instant::now();
    feed.send_tracking(&t, 1, None, 2_010_000_000, start);
    // Same message again, and a newer one too soon: neither is sent.
    feed.send_tracking(
        &t,
        1,
        None,
        2_010_000_000,
        start + Duration::from_millis(10),
    );
    feed.send_tracking(&t, 2, None, 2_010_000_000, start + Duration::from_millis(2));
    feed.send_tracking(
        &t,
        3,
        None,
        2_020_000_000,
        start + Duration::from_millis(20),
    );
    let Message::Tracking(a) = driver.recv_until(&mut feed, |m| matches!(m, Message::Tracking(_)))
    else {
        unreachable!()
    };
    assert_eq!((a.sequence, a.age_ns), (0, 10_000_000));
    assert_eq!(a.left.pose.unwrap().position[0], -0.3);
    assert_eq!(a.right.pose.unwrap().position[0], 0.3);
    let Message::Tracking(b) = driver.recv_until(&mut feed, |m| matches!(m, Message::Tracking(_)))
    else {
        unreachable!()
    };
    assert_eq!((b.sequence, b.age_ns), (1, 20_000_000));
}
