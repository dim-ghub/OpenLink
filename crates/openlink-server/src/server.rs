//! The OpenLink server: advertise this PC to headsets on the Disco protocol (December 2026
//! firmware, `docs/protocol/08-disco.md`), accept one TLS connection at a time, run
//! [`DiscoSession`] and send a picture at each refresh.
//!
//! `openlink pair` and `openlink run` drive [`serve`] from the console; `openlink service` drives
//! it from a background thread through [`Controls`] and [`Notice`]s. The headset keeps the trust:
//! one that already trusts this PC (by its certificate, made from the key in protected storage)
//! reconnects by itself, and a new one is answered only while [`Controls::allow_pairing`] is on,
//! after which the user confirms the code on the headset. The PC never sees or stores that code.
//!
//! Pictures come from a [`Source`]: an HEVC file's access units in a loop, or the newest picture
//! from a live ffmpeg test pattern (`disco_encoder`). A file must be side by side (left eye on
//! the left), bottom-up, at the offered picture size, with no B-frames.
//!
//! Verification: one Quest 3 (December 2026 firmware): a new pairing confirmed on the headset,
//! reconnects of the paired headset, a moving file and the live pattern at 72 Hz (65 frames a
//! second shown over eight minutes). The SteamVR driver is not connected to this path yet.
//!
//! `--record FILE` writes the headset's tracking and input messages ([`RECORDED_CHANNELS`]) to a
//! local file, one line each (`time_ms channel hex`), to work out their layout. The file holds
//! the headset's tracking data: it is created owner-only and must never be committed or shared.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use openlink_proto::disco_input::{Controller, DeviceInput};
use openlink_proto::disco_session::StreamOffer;
use openlink_proto::disco_video::split_access_units;
use openlink_tls::{Randomness, ServerHandshake, SessionEvent};
use sha2::{Digest, Sha256};

use crate::commands::{EXIT_INVALID_INPUT, EXIT_RUNTIME};
use crate::disco_encoder::{PatternConfig, PatternEncoder};
use crate::disco_server::{Config, DiscoSession, Event, RECORDED_CHANNELS};
use crate::discovery::{Advertisement, DISCO_PROTOCOL_VERSION, Responder, disco_service};
use crate::driver_feed::{DriverFeed, FeedSettings};
use crate::identity::{from_key, load_or_create};
use crate::keystore::{Slot, open_raw_store};
use crate::mdns_io::{MulticastSocket, serve as serve_mdns};
use openlink_proto::driver_link::LinkState;

/// The certificate's issue time moves in steps this long, so the certificate (which the headset
/// remembers) stays the same across restarts while staying inside its one-year validity.
const ISSUE_STEP_S: i64 = 180 * 24 * 3600;
/// Time on the clock offered to the headset starts here (nanoseconds), as in the tested server.
const CLOCK_BASE_NS: u64 = 1_000_000_000_000;

/// Server options (`pair`, `run` and `service`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub address: Option<std::net::Ipv4Addr>,
    pub port: u16,
    /// The HEVC file to play, or `None` for the live test pattern.
    pub video: Option<std::path::PathBuf>,
    pub pattern: PatternSettings,
    pub refresh_hz: u32,
    pub width: u32,
    pub height: u32,
    /// Write the headset's tracking and input messages here (see the module notes).
    pub record: Option<std::path::PathBuf>,
    /// Report controller buttons and touches when they change.
    pub show_input: bool,
    /// Stream SteamVR through the OpenLink driver instead of `video` or the test pattern.
    pub steamvr: bool,
    /// With `steamvr`: start SteamVR when a headset connects and its driver is not connected.
    pub launch_steamvr: bool,
    /// Vibrate the controllers in turn every few seconds (to check haptics without SteamVR).
    pub test_haptics: bool,
    /// Offer the headset's microphone as a PC input device ([`crate::virtual_mic`]).
    pub microphone: bool,
}

/// Vibration commands: SteamVR's (each with a duration) and the test pulses. A simple
/// vibration lasts until the next command for that hand, so each start is followed by an
/// amplitude-0 command when its duration ends.
struct Haptics {
    stop_at: [Option<Instant>; 2],
    next_test: Option<Instant>,
    test_hand: usize,
}

impl Haptics {
    /// Test pulses: one hand at a time, this long and this often.
    const TEST_PULSE: Duration = Duration::from_millis(400);
    const TEST_EVERY: Duration = Duration::from_secs(3);

    fn new(test: bool) -> Self {
        Self {
            stop_at: [None, None],
            next_test: test.then(Instant::now),
            test_hand: 0,
        }
    }

    /// The commands to send now: `(hand, amplitude, frequency)`.
    fn due(
        &mut self,
        wanted: Vec<openlink_proto::driver_link::Haptic>,
        now: Instant,
    ) -> Vec<(openlink_proto::disco_haptics::Hand, f32, f32)> {
        use openlink_proto::disco_haptics::Hand;
        let hand = |i: usize| if i == 0 { Hand::Left } else { Hand::Right };
        let mut out = Vec::new();
        let mut start = |i: usize, amplitude: f32, frequency: f32, length: Duration| {
            out.push((hand(i), amplitude, frequency));
            self.stop_at[i] = Some(now + length);
        };
        for h in wanted {
            let i = usize::from(h.device.min(1));
            let length = Duration::from_secs_f32(h.duration_s.clamp(0.0, 5.0));
            start(i, h.amplitude, h.frequency_hz, length);
        }
        if let Some(t) = self.next_test {
            if now >= t {
                let i = self.test_hand;
                self.test_hand = 1 - i;
                self.next_test = Some(now + Self::TEST_EVERY);
                start(i, 0.6, 160.0, Self::TEST_PULSE);
            }
        }
        for (i, stop) in self.stop_at.iter_mut().enumerate() {
            if stop.is_some_and(|t| now >= t) && !out.iter().any(|o| o.0 == hand(i)) {
                *stop = None;
                out.push((hand(i), 0.0, 0.0));
            }
        }
        out
    }
}

/// Switches a running [`serve`] reads.
#[derive(Debug, Default)]
pub struct Controls {
    /// Ends [`serve`] (after the current connection notices, within a few milliseconds).
    pub stop: AtomicBool,
    /// Answer a new headset's pairing request. Read when a headset connects.
    pub allow_pairing: AtomicBool,
}

/// What [`serve`] reports, for the console or a front end. Never carries secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// Advertising on this TCP port; no headset connected.
    Advertising { port: u16 },
    /// A headset connected (TLS established).
    Connected,
    /// The headset asks to pair: `new` when it does not trust this PC yet; `answered` when the
    /// session goes ahead (always for a paired headset).
    PairingRequested { new: bool, answered: bool },
    /// A pairing exchange ended (`ok`: the headset accepted it).
    PairingConcluded { ok: bool },
    /// The first picture was sent.
    Streaming,
    /// The connection ended; `error` is `None` for a normal end.
    ConnectionEnded {
        pictures: u64,
        error: Option<String>,
    },
    /// A line for the console only (controller input, progress, recording).
    Line(String),
}

impl Notice {
    /// The console line, if any.
    pub fn line(&self) -> Option<String> {
        Some(match self {
            Notice::Advertising { port } => format!(
                "Advertising on port {port}. In the headset, open Quest Link and select OpenLink."
            ),
            Notice::Connected => return None,
            Notice::PairingRequested { new: false, .. } => "Paired headset connecting.".into(),
            Notice::PairingRequested { answered: true, .. } => {
                "A new headset asks to pair: confirm the code on the headset.".into()
            }
            Notice::PairingRequested { .. } => {
                "A new headset asks to pair. To allow it, run `openlink pair` and confirm the code on the headset.".into()
            }
            Notice::PairingConcluded { ok: true } => "Pairing completed.".into(),
            Notice::PairingConcluded { ok: false } => "Pairing ended without success.".into(),
            Notice::Streaming => "Streaming.".into(),
            Notice::ConnectionEnded { pictures, error: None } => {
                format!("Headset disconnected ({pictures} pictures sent).")
            }
            Notice::ConnectionEnded { pictures, error: Some(e) } => {
                format!("Headset connection failed after {pictures} pictures: {e}")
            }
            Notice::Line(l) => l.clone(),
        })
    }
}

pub(crate) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The address to serve on: the one given, else the local address of the interface the OS would
/// use to reach another host. A UDP `connect` only picks a route; nothing is sent.
pub(crate) fn resolve_address(
    given: Option<std::net::Ipv4Addr>,
) -> Result<std::net::Ipv4Addr, String> {
    if let Some(a) = given {
        return Ok(a);
    }
    let probe = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| {
            s.connect((std::net::Ipv4Addr::new(192, 0, 2, 1), 9))?;
            s.local_addr()
        })
        .map_err(|e| {
            format!("cannot work out this PC's network address ({e}); pass `--address`")
        })?;
    match probe.ip() {
        std::net::IpAddr::V4(a) if !a.is_unspecified() && !a.is_loopback() => Ok(a),
        _ => Err("cannot work out this PC's network address; pass `--address`".into()),
    }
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
        r.note("openlink input recording: time_ms channel payload_hex")?;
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
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// SteamVR's pictures through the OpenLink driver, each sent once as it arrives.
    Driver(Box<DriverFeed>),
}

impl Source {
    /// The source the options ask for: the file, read and split now, or the live pattern.
    pub fn from_options(opts: &Options) -> Result<Self, String> {
        if !(1..=120).contains(&opts.refresh_hz) {
            return Err("the refresh rate must be between 1 and 120".into());
        }
        if opts.steamvr {
            let settings = FeedSettings::new(
                opts.refresh_hz,
                opts.pattern.bitrate_mbps,
                opts.width,
                opts.height,
            );
            let mut feed = DriverFeed::start(&crate::driver_link_io::default_dir()?, settings)?;
            feed.set_launch_steamvr(opts.launch_steamvr);
            return Ok(Source::Driver(Box::new(feed)));
        }
        if let Some(path) = &opts.video {
            let video =
                std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let units: Vec<Vec<u8>> = split_access_units(&video)
                .into_iter()
                .map(<[u8]>::to_vec)
                .collect();
            if units.is_empty() {
                return Err("the video file is empty".into());
            }
            return Ok(Source::File { units, next: 0 });
        }
        let config = PatternConfig {
            ffmpeg: opts.pattern.ffmpeg.clone(),
            codec: opts.pattern.codec.clone(),
            width: opts.width,
            height: opts.height,
            fps: opts.refresh_hz,
            bitrate_mbps: opts.pattern.bitrate_mbps,
        };
        config.validate()?;
        Ok(Source::Pattern {
            config,
            encoder: None,
            last: None,
        })
    }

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
            Self::Driver(_) => Ok(None),
        }
    }

    /// Whether pictures are taken at each refresh ([`Self::picture`]); the driver's are sent as
    /// they arrive instead.
    fn paced(&self) -> bool {
        !matches!(self, Self::Driver(_))
    }

    /// Reads the driver link between connections, so the driver is answered and its pictures
    /// do not pile up.
    fn idle(&mut self, notify: &mut dyn FnMut(Notice)) {
        if let Self::Driver(feed) = self {
            for line in feed.poll() {
                notify(Notice::Line(line));
            }
            drop(feed.take_picture());
        }
    }

    fn set_link_state(&mut self, state: LinkState) {
        if let Self::Driver(feed) = self {
            feed.set_state(state);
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
    // Fixed label: changing it changes the UUID, and paired headsets would no longer know this PC.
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

/// `openlink pair` (`allow_pairing`) and `openlink run`: serve from the console until Ctrl-C.
pub fn console(
    opts: &Options,
    allow_pairing: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> u8 {
    let mut source = match Source::from_options(opts) {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            return EXIT_INVALID_INPUT;
        }
    };
    let controls = Arc::new(Controls::default());
    controls
        .allow_pairing
        .store(allow_pairing, Ordering::Relaxed);
    {
        let controls = Arc::clone(&controls);
        if let Err(e) = ctrlc::set_handler(move || controls.stop.store(true, Ordering::Relaxed)) {
            let _ = writeln!(err, "error: cannot install the interrupt handler: {e}");
            return EXIT_RUNTIME;
        }
    }
    let mut sink = |n: Notice| {
        if let Notice::Advertising { .. } = n {
            if allow_pairing {
                let _ = writeln!(
                    out,
                    "Pairing is allowed. Confirm the code the headset shows there. Ctrl-C stops."
                );
            } else {
                let _ = writeln!(out, "Waiting for a paired headset. Ctrl-C stops.");
            }
        }
        if let Some(line) = n.line() {
            let _ = writeln!(out, "{line}");
        }
    };
    match serve(opts, &mut source, &controls, &mut sink) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            EXIT_RUNTIME
        }
    }
}

/// Advertises this PC and serves headsets one connection at a time until [`Controls::stop`].
/// A connection that fails is reported and the next one is awaited; only setup failures (the key
/// store, the listening socket, mDNS) end it with an error.
pub fn serve(
    opts: &Options,
    source: &mut Source,
    controls: &Controls,
    notify: &mut dyn FnMut(Notice),
) -> Result<(), String> {
    let address = resolve_address(opts.address)?;
    let key_store = open_raw_store(Slot::ServerKey).map_err(|e| e.to_string())?;
    drop(load_or_create(key_store.as_ref(), now_unix()).map_err(|e| e.to_string())?);
    let key = key_store
        .get()
        .map_err(|e| e.to_string())?
        .ok_or("server key missing after creation")?;
    let (uuid, uuid_text) = endpoint_uuid(&key);

    let listener = TcpListener::bind(SocketAddr::from((address, opts.port)))
        .map_err(|e| format!("cannot listen on {address}:{}: {e}", opts.port))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;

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
    // The advertiser has its own stop flag: it must end when this function returns for any reason.
    let mdns_stop = Arc::new(AtomicBool::new(false));
    let advertiser = {
        let stop = Arc::clone(&mdns_stop);
        std::thread::spawn(move || serve_mdns(&mut mdns, &responder, &stop))
    };
    notify(Notice::Advertising { port });

    let offer = StreamOffer {
        refresh_hz: opts.refresh_hz,
        width: opts.width,
        height: opts.height,
        ..StreamOffer::default()
    };
    let result = (|| -> Result<(), String> {
        let mut recorder = match &opts.record {
            Some(path) => {
                let r = Recorder::create(path)
                    .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
                notify(Notice::Line(format!(
                    "Recording tracking and input ({}) to {}. It holds headset tracking data: keep it private.",
                    RECORDED_CHANNELS.join(", "),
                    path.display()
                )));
                Some(r)
            }
            None => None,
        };
        let mut mic = if opts.microphone {
            match crate::virtual_mic::VirtualMic::start() {
                Ok(m) => {
                    notify(Notice::Line(
                        "The headset microphone is available as \"OpenLink-microphone\".".into(),
                    ));
                    Some(m)
                }
                Err(e) => {
                    notify(Notice::Line(format!(
                        "No headset microphone on the PC: {e}"
                    )));
                    None
                }
            }
        } else {
            None
        };
        let clock = Instant::now();
        while !controls.stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let identity =
                        from_key(&key, issue_time(now_unix())).map_err(|e| e.to_string())?;
                    let cfg = Config {
                        uuid,
                        uuid_text: uuid_text.clone(),
                        display_name: "OpenLink".into(),
                        offer: offer.clone(),
                        accept_pairing: controls.allow_pairing.load(Ordering::Relaxed),
                        server_random: random()?,
                        system_id: u64::from_le_bytes(random()?),
                        process_id: std::process::id(),
                        record_input: recorder.is_some(),
                    };
                    let randomness = Randomness::generate().map_err(|e| e.to_string())?;
                    let mut pictures = 0;
                    let outcome = serve_connection(
                        stream,
                        identity,
                        randomness,
                        cfg,
                        source,
                        opts.refresh_hz,
                        &controls.stop,
                        clock,
                        recorder.as_mut(),
                        opts.show_input,
                        opts.test_haptics,
                        mic.as_mut(),
                        &mut pictures,
                        notify,
                    );
                    if let Err(e) = &outcome {
                        // Sizes and states only; the error values carry no payload bytes.
                        tracing::warn!(error = %e, "headset connection failed");
                    }
                    notify(Notice::ConnectionEnded {
                        pictures,
                        error: outcome.err(),
                    });
                    if !controls.stop.load(Ordering::Relaxed) {
                        notify(Notice::Advertising { port });
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    source.idle(notify);
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(format!("accept failed: {e}")),
            }
        }
        Ok(())
    })();
    mdns_stop.store(true, Ordering::Relaxed);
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
    test_haptics: bool,
    mut mic: Option<&mut crate::virtual_mic::VirtualMic>,
    sent: &mut u64,
    notify: &mut dyn FnMut(Notice),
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
    notify(Notice::Connected);
    if let Source::Driver(feed) = &mut *source {
        if let Some(line) = feed.launch_steamvr_if_needed(Instant::now()) {
            notify(Notice::Line(line));
        }
    }
    source.set_link_state(LinkState::Starting);
    let mut session = DiscoSession::new(cfg);
    s.set_read_timeout(Some(Duration::from_millis(2)))
        .map_err(io)?;
    // A headset that stops reading must not block this loop (and Ctrl-C) forever.
    s.set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(io)?;
    let period = Duration::from_secs(1) / refresh_hz;
    let mut next_picture = Instant::now();
    *sent = 0;
    let mut reported = std::collections::HashSet::new();
    let mut shown_input = String::new();
    let mut headset_ended = false;
    let paced = source.paced();
    let mut haptics = Haptics::new(test_haptics);
    let result = (|| -> Result<(), String> {
        while !stop.load(Ordering::Relaxed) {
            let wanted = match &mut *source {
                Source::Driver(feed) => feed.take_haptics(),
                _ => Vec::new(),
            };
            let blocks = session.take_microphone();
            if let Some(m) = mic.as_deref_mut() {
                for b in blocks {
                    m.write(b);
                }
            }
            for (hand, amplitude, frequency) in haptics.due(wanted, Instant::now()) {
                if let Some(m) = session.haptic(hand, amplitude, frequency, now_ns()) {
                    tracing::debug!(?hand, amplitude, "vibration");
                    s.write_all(&tls.seal(&m)).map_err(io)?;
                }
            }
            if let Source::Driver(feed) = &mut *source {
                for line in feed.poll() {
                    notify(Notice::Line(line));
                }
                if session.picture_ready(now_ns()) {
                    feed.set_state(LinkState::Streaming);
                    if let Some(p) = feed.take_picture() {
                        let pose = p.render_pose.or(session.head_pose());
                        let fov = feed.settings().rendered_fov();
                        if let Some(m) = session.rendered_picture(&p.data, pose, fov, now_ns()) {
                            *sent += 1;
                            s.write_all(&tls.seal(&m)).map_err(io)?;
                            if *sent == 1 {
                                notify(Notice::Streaming);
                            }
                        }
                    }
                }
                if let Some((t, count)) = session.tracking() {
                    // The headset stamps tracking with the PC's clock (it learns it from the
                    // clock-sync replies), unlike its own picture timing.
                    feed.send_tracking(t, count, session.device_input(), now_ns(), Instant::now());
                }
            }
            if paced && Instant::now() >= next_picture {
                next_picture += period;
                let picture = if session.picture_ready(now_ns()) {
                    source.picture()?
                } else {
                    None
                };
                if let Some(m) = picture.and_then(|p| session.picture(&p, now_ns())) {
                    *sent += 1;
                    s.write_all(&tls.seal(&m)).map_err(io)?;
                    if *sent == 1 {
                        notify(Notice::Streaming);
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
                // A signal (Ctrl-C) interrupts the read; the stop flag is checked next time round.
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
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
                    Some(SessionEvent::Closed) => {
                        headset_ended = true;
                        return Ok(());
                    }
                    None => break,
                }
            }
            for ev in session.take_events() {
                if ev == Event::Disconnected {
                    headset_ended = true;
                }
                // The headset repeats some messages every second: name each unanswered kind once.
                if let Event::UnknownControl { .. } = ev {
                    if !reported.insert(format!("{ev:?}")) {
                        continue;
                    }
                }
                if let Some(n) = notice(&ev) {
                    notify(n);
                }
            }
            if show_input {
                if let Some(input) = session.device_input() {
                    let line = describe_input(&input);
                    if line != shown_input {
                        notify(Notice::Line(line.clone()));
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
    // The driver closes SteamVR a while after the headset itself ends the session (`Ended`), not
    // after a network failure.
    source.set_link_state(if headset_ended && result.is_ok() {
        LinkState::Ended
    } else {
        LinkState::Disconnected
    });
    if let Some(r) = recorder {
        let _ = r.note("connection ended");
        let _ = r.flush();
    }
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
            (button::META, "meta"),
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

/// The notice for a session event, if any (protocol details go to the debug log only).
fn notice(ev: &Event) -> Option<Notice> {
    Some(match ev {
        Event::PairingRequested {
            auto_confirm,
            answered,
        } => Notice::PairingRequested {
            new: !auto_confirm,
            answered: *answered,
        },
        Event::PairingConcluded(result) => Notice::PairingConcluded {
            ok: *result == Some(2),
        },
        Event::SessionInvited { .. } | Event::UnknownCall { .. } => {
            tracing::debug!(event = ?ev, "session event");
            return None;
        }
        Event::PictureChannelReady => Notice::Line("Picture channel ready.".into()),
        Event::HeadTracking => Notice::Line("Head tracking received.".into()),
        Event::ControllerInput => Notice::Line("Controller input received.".into()),
        Event::Disconnected => Notice::Line("The headset ended the session.".into()),
        Event::UnknownControl { topic, version, ty } => {
            tracing::warn!(topic, version, ty, "unanswered control message");
            return None;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haptics_stop_when_their_duration_ends() {
        use openlink_proto::disco_haptics::Hand;
        use openlink_proto::driver_link::Haptic;
        let t0 = Instant::now();
        let mut h = Haptics::new(false);
        let start = h.due(
            vec![Haptic {
                device: 1,
                duration_s: 0.1,
                frequency_hz: 150.0,
                amplitude: 0.5,
            }],
            t0,
        );
        assert_eq!(start, vec![(Hand::Right, 0.5, 150.0)]);
        assert!(h.due(Vec::new(), t0 + Duration::from_millis(50)).is_empty());
        let stop = h.due(Vec::new(), t0 + Duration::from_millis(101));
        assert_eq!(stop, vec![(Hand::Right, 0.0, 0.0)]);
        assert!(h.due(Vec::new(), t0 + Duration::from_secs(1)).is_empty());
        // Test pulses alternate hands.
        let mut t = Haptics::new(true);
        let t0 = Instant::now();
        assert_eq!(t.due(Vec::new(), t0)[0].0, Hand::Left);
        assert_eq!(
            t.due(Vec::new(), t0 + Haptics::TEST_EVERY)[0].0,
            Hand::Right
        );
    }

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
