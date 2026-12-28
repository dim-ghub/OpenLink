//! `openlink disco`: serve a headset on December 2026 firmware (the Disco protocol) and show it an
//! HEVC file or a live test pattern.
//!
//! Diagnostic, like the early `--test-image` path: it advertises `_metaal_sp_v1`, accepts one TLS
//! connection at a time on a single socket, runs [`DiscoSession`] and sends a picture at each
//! refresh: the file's access units in a loop, or the newest picture from a live ffmpeg pattern
//! (`disco_encoder`). A file must be side by side (left eye on the left), bottom-up, at the
//! offered picture size, with no B-frames.
//!
//! Verification: [`serve_connection`] (and so [`DiscoSession`]) streamed a moving test file with
//! predicted pictures to one Quest 3 (December 2026 firmware) at 72 Hz: the headset reported 1666
//! pictures received, no queue drops; the live pattern was also shown (1088 received, no drops).
//! Those runs used a test identity the headset already trusted;
//! the command's own setup (identity from the key store, the advertisement, `--accept-pairing`
//! with a new headset) was later run by the user: a new pairing confirmed on the headset, then
//! the live pattern shown.
//!
//! `--record FILE` writes the headset's tracking and input messages ([`RECORDED_CHANNELS`]) to a
//! local file, one line each (`time_ms channel hex`), to work out their layout. The file holds
//! the headset's tracking data: it is created owner-only and must never be committed or shared.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use openlink_proto::disco_input::{Controller, DeviceInput};
use openlink_proto::disco_session::StreamOffer;
use openlink_proto::disco_video::split_access_units;
use openlink_tls::{Randomness, ServerHandshake, SessionEvent};
use sha2::{Digest, Sha256};

use crate::commands::{EXIT_INVALID_INPUT, EXIT_RUNTIME};
use crate::disco_encoder::{PatternConfig, PatternEncoder};
use crate::disco_server::{Config, DiscoSession, Event, RECORDED_CHANNELS};
use crate::discovery::{Advertisement, DISCO_PROTOCOL_VERSION, Responder, disco_service};
use crate::identity::{from_key, load_or_create};
use crate::mdns_io::{MulticastSocket, serve};
use crate::pair_cmd::{now_unix, resolve_address};
use crate::trust::{Slot, open_raw_store};

/// The certificate's issue time moves in steps this long, so the certificate (which the headset
/// remembers) stays the same across restarts while staying inside its one-year validity.
const ISSUE_STEP_S: i64 = 180 * 24 * 3600;
/// Time on the clock offered to the headset starts here (nanoseconds), as in the tested server.
const CLOCK_BASE_NS: u64 = 1_000_000_000_000;

/// Options for `openlink disco`.
#[derive(Debug, Clone)]
pub struct DiscoArgs {
    pub address: Option<std::net::Ipv4Addr>,
    pub port: u16,
    /// The HEVC file to play, or `None` for the live test pattern.
    pub video: Option<std::path::PathBuf>,
    pub pattern: PatternSettings,
    pub accept_pairing: bool,
    pub refresh_hz: u32,
    pub width: u32,
    pub height: u32,
    /// Write the headset's tracking and input messages here (see the module notes).
    pub record: Option<std::path::PathBuf>,
    /// Print controller buttons and touches when they change.
    pub show_input: bool,
}

/// Writes recorded channel messages as text lines, timed from its creation.
#[derive(Debug)]
pub struct Recorder {
    file: std::io::BufWriter<std::fs::File>,
    start: Instant,
}

impl Recorder {
    /// Creates (or truncates) `path`, owner-only on Unix.
    pub fn create(path: &std::path::Path) -> std::io::Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut r = Self::from_file(options.open(path)?);
        r.note("openlink disco input recording: time_ms channel payload_hex")?;
        r.note("holds headset tracking data: keep it private, never commit it")?;
        Ok(r)
    }

    fn from_file(file: std::fs::File) -> Self {
        Self {
            file: std::io::BufWriter::new(file),
            start: Instant::now(),
        }
    }

    fn ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    /// A `#` comment line with the current time.
    pub fn note(&mut self, text: &str) -> std::io::Result<()> {
        writeln!(self.file, "# {:.1} {text}", self.ms())
    }

    pub fn message(&mut self, channel: &str, payload: &[u8]) -> std::io::Result<()> {
        write!(self.file, "{:.1} {channel} ", self.ms())?;
        for b in payload {
            write!(self.file, "{b:02x}")?;
        }
        writeln!(self.file)
    }

    pub fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// Encoder settings for the live test pattern.
#[derive(Debug, Clone)]
pub struct PatternSettings {
    pub ffmpeg: std::path::PathBuf,
    pub codec: String,
    pub bitrate_mbps: u32,
}

/// Where pictures come from.
#[derive(Debug)]
pub enum Source {
    /// Access units played in a loop.
    File { units: Vec<Vec<u8>>, next: usize },
    /// The live pattern, started when the headset is ready for pictures and stopped with the
    /// connection. Repeats the last picture when no new one is ready (keyframes only).
    Pattern {
        config: PatternConfig,
        encoder: Option<PatternEncoder>,
        last: Option<Vec<u8>>,
    },
}

impl Source {
    /// The picture to send now, if any.
    pub fn picture(&mut self) -> Result<Option<Vec<u8>>, String> {
        match self {
            Self::File { units, next } => {
                let u = units.get(*next % units.len().max(1)).cloned();
                *next += 1;
                Ok(u)
            }
            Self::Pattern {
                config,
                encoder,
                last,
            } => {
                if encoder.is_none() {
                    *encoder = Some(PatternEncoder::start(config)?);
                }
                let enc = encoder.as_ref().expect("started above");
                if enc.has_failed() {
                    return Err("the ffmpeg encoder stopped".into());
                }
                if let Some(p) = enc.take() {
                    *last = Some(p);
                }
                Ok(last.clone())
            }
        }
    }

    /// Stops a live encoder at the end of a connection.
    pub fn pause(&mut self) {
        if let Self::Pattern { encoder, last, .. } = self {
            *encoder = None;
            *last = None;
        }
    }
}

/// Asks for BBR congestion control on the headset connection. Wi-Fi loses a little traffic
/// (about 1% measured on one link), and the default CUBIC then keeps its window so small that
/// pictures leave at about 20 Mb/s; BBR does not treat such losses as congestion. Linux lets an
/// unprivileged program select BBR only once `tcp_bbr` is loaded and listed in
/// `net.ipv4.tcp_allowed_congestion_control`; otherwise the default stays and a hint is logged.
fn use_bbr(s: TcpStream) -> TcpStream {
    #[cfg(target_os = "linux")]
    {
        let sock = socket2::Socket::from(s);
        match sock.set_tcp_congestion(b"bbr") {
            Ok(()) => tracing::info!("TCP congestion control: bbr"),
            Err(e) => tracing::warn!(
                error = %e,
                "BBR congestion control is not available, so the picture rate may be limited on Wi-Fi; \
                 to allow it: sudo modprobe tcp_bbr && sudo sysctl \
                 net.ipv4.tcp_allowed_congestion_control=\"reno cubic bbr\""
            ),
        }
        sock.into()
    }
    #[cfg(not(target_os = "linux"))]
    s
}

/// The certificate issue time for `now`: the start of the current step.
pub fn issue_time(now_unix: i64) -> i64 {
    now_unix - now_unix.rem_euclid(ISSUE_STEP_S)
}

/// The endpoint UUID advertised as `eiu`: derived from the server key so it never changes for
/// this installation, and one-way so it reveals nothing about the key. Version 4 layout.
pub fn endpoint_uuid(server_key: &[u8]) -> ([u8; 16], String) {
    let mut h = Sha256::new();
    h.update(b"openlink disco endpoint uuid\0");
    h.update(server_key);
    let d = h.finalize();
    let mut u = [0u8; 16];
    u.copy_from_slice(&d[..16]);
    u[6] = (u[6] & 0x0f) | 0x40;
    u[8] = (u[8] & 0x3f) | 0x80;
    let x = |r: std::ops::Range<usize>| u[r].iter().map(|b| format!("{b:02x}")).collect::<String>();
    let text = format!(
        "{}-{}-{}-{}-{}",
        x(0..4),
        x(4..6),
        x(6..8),
        x(8..10),
        x(10..16)
    );
    (u, text)
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| format!("no system randomness: {e}"))?;
    Ok(b)
}

pub fn disco(args: &DiscoArgs, out: &mut impl Write, err: &mut impl Write) -> u8 {
    if !(1..=120).contains(&args.refresh_hz) {
        let _ = writeln!(err, "error: the refresh rate must be between 1 and 120");
        return EXIT_INVALID_INPUT;
    }
    let mut source = match &args.video {
        Some(path) => {
            let video = match std::fs::read(path) {
                Ok(v) => v,
                Err(e) => {
                    let _ = writeln!(err, "error: cannot read {}: {e}", path.display());
                    return EXIT_INVALID_INPUT;
                }
            };
            let units: Vec<Vec<u8>> = split_access_units(&video)
                .into_iter()
                .map(<[u8]>::to_vec)
                .collect();
            if units.is_empty() {
                let _ = writeln!(err, "error: the video file is empty");
                return EXIT_INVALID_INPUT;
            }
            Source::File { units, next: 0 }
        }
        None => {
            let config = PatternConfig {
                ffmpeg: args.pattern.ffmpeg.clone(),
                codec: args.pattern.codec.clone(),
                width: args.width,
                height: args.height,
                fps: args.refresh_hz,
                bitrate_mbps: args.pattern.bitrate_mbps,
            };
            if let Err(e) = config.validate() {
                let _ = writeln!(err, "error: {e}");
                return EXIT_INVALID_INPUT;
            }
            Source::Pattern {
                config,
                encoder: None,
                last: None,
            }
        }
    };
    match run(args, &mut source, out) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            EXIT_RUNTIME
        }
    }
}

fn run(args: &DiscoArgs, source: &mut Source, out: &mut impl Write) -> Result<(), String> {
    let address = resolve_address(args.address)?;
    let key_store = open_raw_store(Slot::ServerKey).map_err(|e| e.to_string())?;
    drop(load_or_create(key_store.as_ref(), now_unix()).map_err(|e| e.to_string())?);
    let key = key_store
        .get()
        .map_err(|e| e.to_string())?
        .ok_or("server key missing after creation")?;
    let (uuid, uuid_text) = endpoint_uuid(&key);

    let listener = TcpListener::bind(SocketAddr::from((address, args.port)))
        .map_err(|e| format!("cannot listen on {address}:{}: {e}", args.port))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;

    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = Arc::clone(&stop);
        ctrlc::set_handler(move || stop.store(true, Ordering::Relaxed))
            .map_err(|e| format!("cannot install the interrupt handler: {e}"))?;
    }
    let mut mdns = MulticastSocket::open(address).map_err(|e| {
        format!(
            "cannot open the mDNS socket on {address}: {e}\nhint: the firewall must allow UDP 5353."
        )
    })?;
    let service = disco_service(port, &uuid_text, "OpenLink", DISCO_PROTOCOL_VERSION)
        .ok_or("advertisement too long")?;
    let responder = Responder::new(Advertisement {
        address,
        services: vec![service],
    });
    let advertiser = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || serve(&mut mdns, &responder, &stop))
    };
    let _ = writeln!(
        out,
        "Advertising on port {port}. In the headset, open Quest Link and select OpenLink. Ctrl-C stops."
    );

    let offer = StreamOffer {
        refresh_hz: args.refresh_hz,
        width: args.width,
        height: args.height,
        ..StreamOffer::default()
    };
    let mut recorder = match &args.record {
        Some(path) => {
            let r = Recorder::create(path)
                .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
            let _ = writeln!(
                out,
                "Recording tracking and input ({}) to {}. It holds headset tracking data: keep it private.",
                RECORDED_CHANNELS.join(", "),
                path.display()
            );
            Some(r)
        }
        None => None,
    };
    let clock = Instant::now();
    let result = (|| -> Result<(), String> {
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let identity =
                        from_key(&key, issue_time(now_unix())).map_err(|e| e.to_string())?;
                    let cfg = Config {
                        uuid,
                        uuid_text: uuid_text.clone(),
                        display_name: "OpenLink".into(),
                        offer: offer.clone(),
                        accept_pairing: args.accept_pairing,
                        server_random: random()?,
                        system_id: u64::from_le_bytes(random()?),
                        process_id: std::process::id(),
                        record_input: recorder.is_some(),
                    };
                    let randomness = Randomness::generate().map_err(|e| e.to_string())?;
                    match serve_connection(
                        stream,
                        identity,
                        randomness,
                        cfg,
                        source,
                        args.refresh_hz,
                        &stop,
                        clock,
                        recorder.as_mut(),
                        args.show_input,
                        out,
                    ) {
                        Ok(()) => tracing::info!("headset connection ended"),
                        // Sizes and states only; the error values carry no payload bytes.
                        Err(e) => tracing::warn!(error = %e, "headset connection failed"),
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(format!("accept failed: {e}")),
            }
        }
        Ok(())
    })();
    stop.store(true, Ordering::Relaxed);
    let _ = advertiser.join();
    result
}

#[allow(clippy::too_many_arguments)]
pub fn serve_connection(
    s: TcpStream,
    identity: openlink_tls::ServerIdentity,
    randomness: Randomness,
    cfg: Config,
    source: &mut Source,
    refresh_hz: u32,
    stop: &AtomicBool,
    clock: Instant,
    mut recorder: Option<&mut Recorder>,
    show_input: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let now_ns = || clock.elapsed().as_nanos() as u64 + CLOCK_BASE_NS;
    let io = |e: std::io::Error| e.to_string();
    s.set_nonblocking(false).map_err(io)?;
    s.set_nodelay(true).map_err(io)?;
    let mut s = use_bbr(s);
    s.set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(io)?;
    let mut hs = ServerHandshake::new(identity, randomness);
    let mut buf = vec![0u8; 65536];
    while !hs.is_established() {
        let n = s.read(&mut buf).map_err(io)?;
        if n == 0 {
            return Err("closed during the TLS handshake".into());
        }
        let reply = hs
            .feed(&buf[..n])
            .map_err(|e| format!("TLS handshake: {e}"))?;
        s.write_all(&reply).map_err(io)?;
    }
    let (mut tls, _) = hs
        .into_session()
        .map_err(|e| format!("TLS handshake: {e}"))?;
    tracing::info!("headset connected (TLS established)");
    let mut session = DiscoSession::new(cfg);
    s.set_read_timeout(Some(Duration::from_millis(2)))
        .map_err(io)?;
    // A headset that stops reading must not block this loop (and Ctrl-C) forever.
    s.set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(io)?;
    let period = Duration::from_secs(1) / refresh_hz;
    let mut next_picture = Instant::now();
    let mut sent = 0u64;
    let mut reported = std::collections::HashSet::new();
    let mut shown_input = String::new();
    let result = (|| -> Result<(), String> {
        while !stop.load(Ordering::Relaxed) {
            if Instant::now() >= next_picture {
                next_picture += period;
                let picture = if session.picture_ready(now_ns()) {
                    source.picture()?
                } else {
                    None
                };
                if let Some(m) = picture.and_then(|p| session.picture(&p, now_ns())) {
                    sent += 1;
                    s.write_all(&tls.seal(&m)).map_err(io)?;
                    if sent == 1 {
                        let _ = writeln!(out, "Sending pictures.");
                        if let Some(r) = recorder.as_deref_mut() {
                            r.note("pictures started").map_err(io)?;
                        }
                    }
                }
                if next_picture < Instant::now() {
                    next_picture = Instant::now() + period;
                }
            }
            let n = match s.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            };
            tls.push(&buf[..n]);
            loop {
                match tls.next_event().map_err(|e| format!("TLS: {e}"))? {
                    Some(SessionEvent::Data(d)) => {
                        let replies = session.receive(&d, now_ns()).map_err(|e| e.to_string())?;
                        if !replies.is_empty() {
                            s.write_all(&tls.seal(&replies)).map_err(io)?;
                        }
                    }
                    Some(SessionEvent::Closed) => return Ok(()),
                    None => break,
                }
            }
            for ev in session.take_events() {
                // The headset repeats some messages every second: name each unanswered kind once.
                if let Event::UnknownControl { .. } = ev {
                    if !reported.insert(format!("{ev:?}")) {
                        continue;
                    }
                }
                report(&ev, out);
            }
            if show_input {
                if let Some(input) = session.device_input() {
                    let line = describe_input(&input);
                    if line != shown_input {
                        let _ = writeln!(out, "{line}");
                        shown_input = line;
                    }
                }
            }
            let recorded = session.take_recorded();
            if let Some(r) = recorder.as_deref_mut() {
                for (channel, payload) in &recorded {
                    r.message(channel, payload).map_err(io)?;
                }
            }
        }
        let _ = s.write_all(&tls.close_notify());
        Ok(())
    })();
    source.pause();
    if let Some(r) = recorder {
        let _ = r.note("connection ended");
        let _ = r.flush();
    }
    let _ = writeln!(out, "Sent {sent} pictures.");
    result
}

/// Buttons, touches and fully pressed triggers and grips of both controllers, as one line.
fn describe_input(input: &DeviceInput) -> String {
    use openlink_proto::disco_input::{button, touch};
    let hand = |c: Option<Controller>, lower: &'static str, upper: &'static str| {
        let Some(c) = c else {
            return "-".to_string();
        };
        let mut names: Vec<&str> = [
            (button::A | button::X, lower),
            (button::B | button::Y, upper),
            (button::RIGHT_STICK | button::LEFT_STICK, "stick"),
            (button::MENU, "menu"),
        ]
        .iter()
        .filter(|(bit, _)| c.buttons & bit != 0)
        .map(|&(_, n)| n)
        .collect();
        if c.trigger > 0.5 {
            names.push("trigger");
        }
        if c.grip > 0.5 {
            names.push("grip");
        }
        let touched: Vec<&str> = [
            (touch::LOWER_BUTTON, lower),
            (touch::UPPER_BUTTON, upper),
            (touch::STICK, "stick"),
            (touch::TRIGGER, "trigger"),
            (touch::THUMB_REST, "rest"),
        ]
        .iter()
        .filter(|(bit, _)| c.touches & bit != 0)
        .map(|&(_, n)| n)
        .collect();
        format!(
            "pressed [{}] touched [{}]",
            names.join(" "),
            touched.join(" ")
        )
    };
    format!(
        "left {} | right {}",
        hand(input.left, "X", "Y"),
        hand(input.right, "A", "B")
    )
}

fn report(ev: &Event, out: &mut impl Write) {
    let line = match ev {
        Event::PairingRequested {
            auto_confirm: true, ..
        } => "Paired headset reconnecting.",
        Event::PairingRequested { answered: true, .. } => {
            "A new headset asks to pair: confirm the code on the headset."
        }
        Event::PairingRequested { .. } => {
            "A new headset asks to pair. To allow it, restart with --accept-pairing and confirm the code on the headset."
        }
        Event::PairingConcluded(Some(2)) => "Pairing completed.",
        Event::PairingConcluded(_) => "Pairing ended without success.",
        Event::SessionInvited { .. } | Event::UnknownCall { .. } => {
            tracing::debug!(event = ?ev, "session event");
            return;
        }
        Event::PictureChannelReady => "Picture channel ready.",
        Event::HeadTracking => "Head tracking received.",
        Event::ControllerInput => "Controller input received.",
        Event::Disconnected => "The headset ended the session.",
        Event::UnknownControl { topic, version, ty } => {
            tracing::warn!(topic, version, ty, "unanswered control message");
            return;
        }
    };
    let _ = writeln!(out, "{line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_line_names_buttons_and_touches() {
        use openlink_proto::disco_input::{button, touch};
        let idle = Controller {
            status: 100,
            buttons: 0,
            touches: touch::HELD,
            trigger: 0.0,
            grip: 0.0,
            stick: [0.0, 0.0],
        };
        let input = DeviceInput {
            left: Some(Controller {
                buttons: button::Y | button::MENU,
                grip: 0.9,
                ..idle
            }),
            right: Some(Controller {
                touches: touch::LOWER_BUTTON | touch::THUMB_REST,
                ..idle
            }),
        };
        assert_eq!(
            describe_input(&input),
            "left pressed [Y menu grip] touched [] | right pressed [] touched [A rest]"
        );
        let none = DeviceInput {
            left: None,
            right: None,
        };
        assert_eq!(describe_input(&none), "left - | right -");
    }

    #[test]
    fn recorder_writes_one_line_per_message() {
        let dir = std::env::temp_dir().join(format!("openlink-rec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("input.txt");
        let mut r = Recorder::create(&path).unwrap();
        r.message("TrackingChannel", &[0x00, 0xab, 0x10]).unwrap();
        r.flush().unwrap();
        drop(r);
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("# "));
        let fields: Vec<&str> = lines[2].split(' ').collect();
        assert_eq!(&fields[1..], &["TrackingChannel", "00ab10"]);
        assert!(fields[0].parse::<f64>().is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "owner-only");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn issue_time_is_stable_within_a_step_and_never_ahead() {
        let t = 1_800_000_000;
        assert_eq!(issue_time(t), issue_time(t + 3600));
        assert!(issue_time(t) <= t && t - issue_time(t) < ISSUE_STEP_S);
    }

    #[test]
    fn endpoint_uuid_is_stable_and_version_4() {
        let (a, text) = endpoint_uuid(b"key one");
        assert_eq!(endpoint_uuid(b"key one").0, a);
        assert_ne!(endpoint_uuid(b"key two").0, a);
        assert_eq!(text.len(), 36);
        assert_eq!(&text[14..15], "4");
        assert!(matches!(&text[19..20], "8" | "9" | "a" | "b"));
    }
}
