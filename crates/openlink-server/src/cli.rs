//! Command-line definition.

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "openlink",
    version,
    about = "OpenLink: open-source PC server for Quest wireless PC VR"
)]
pub struct Cli {
    /// Log verbosity (written to stderr only; never to disk).
    #[arg(long, global = true, value_enum, default_value_t = LogLevel::Warn, env = "OPENLINK_LOG")]
    pub log_level: LogLevel,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

impl LogLevel {
    pub fn as_tracing(self) -> tracing::Level {
        match self {
            Self::Error => tracing::Level::ERROR,
            Self::Warn => tracing::Level::WARN,
            Self::Info => tracing::Level::INFO,
            Self::Debug => tracing::Level::DEBUG,
        }
    }
}

/// Options shared by `pair`, `run` and `service`.
#[derive(Debug, Clone, clap::Args, PartialEq, Eq)]
pub struct StreamArgs {
    /// This PC's IPv4 address on the headset's network (default: the address of the interface
    /// this PC uses to reach the local network).
    #[arg(long)]
    pub address: Option<std::net::Ipv4Addr>,
    /// TCP port to listen on (default: a free port chosen by the OS, advertised to the headset).
    #[arg(long, default_value_t = 0)]
    pub port: u16,
    /// Play this HEVC file in a loop instead of the live test pattern (Annex B, side by side,
    /// bottom-up, no B-frames, at --width by --height).
    #[arg(long, conflicts_with = "steamvr")]
    pub video: Option<std::path::PathBuf>,
    /// Stream SteamVR: pictures come from the OpenLink SteamVR driver, and head and controller
    /// tracking and controller input go to it. Start SteamVR after the server, so the driver
    /// reads the picture size, refresh rate and bit rate.
    #[arg(long)]
    pub steamvr: bool,
    /// With --steamvr: start SteamVR (through Steam) when a headset connects and SteamVR is not
    /// running yet.
    #[arg(long, requires = "steamvr")]
    pub launch_steamvr: bool,
    /// Vibrate the controllers in turn every 3 seconds, to check vibration without SteamVR.
    #[arg(long)]
    pub test_haptics: bool,
    /// Offer the headset's microphone to PC applications as "OpenLink-microphone" (needs
    /// `pactl` and `pw-cat`, as PipeWire provides).
    #[arg(long)]
    pub microphone: bool,
    /// ffmpeg HEVC encoder for the test pattern: `hevc_vaapi` (GPU) or `libx265` (software).
    #[arg(long, default_value = "hevc_vaapi")]
    pub codec: String,
    /// Video bit rate in Mb/s (default: 40 for the test pattern, 100 for SteamVR).
    #[arg(long, value_parser = clap::value_parser!(u32).range(5..=500))]
    pub bitrate_mbps: Option<u32>,
    /// The ffmpeg program for the test pattern.
    #[arg(long, env = "OPENLINK_FFMPEG")]
    pub ffmpeg: Option<std::path::PathBuf>,
    /// Display refresh rate offered to the headset: 72, 80, 90 or 120.
    #[arg(long, default_value_t = 72, value_parser = clap::value_parser!(u32).range(72..=120))]
    pub refresh_hz: u32,
    /// Picture width (both eyes side by side).
    #[arg(long, default_value_t = 3840)]
    pub width: u32,
    /// Picture height.
    #[arg(long, default_value_t = 1920)]
    pub height: u32,
    /// Write the headset's tracking and input messages to this file (to work out their
    /// layout). It holds headset tracking data: keep it private.
    #[arg(long)]
    pub record: Option<std::path::PathBuf>,
    /// Print controller buttons and touches when they change.
    #[arg(long)]
    pub show_input: bool,
}

impl StreamArgs {
    pub fn to_options(&self) -> crate::server::Options {
        crate::server::Options {
            address: self.address,
            port: self.port,
            video: self.video.clone(),
            pattern: crate::server::PatternSettings {
                ffmpeg: self
                    .ffmpeg
                    .clone()
                    .unwrap_or_else(crate::disco_encoder::default_ffmpeg),
                codec: self.codec.clone(),
                bitrate_mbps: self
                    .bitrate_mbps
                    .unwrap_or(if self.steamvr { 100 } else { 40 }),
            },
            refresh_hz: self.refresh_hz,
            width: self.width,
            height: self.height,
            record: self.record.clone(),
            show_input: self.show_input,
            steamvr: self.steamvr,
            launch_steamvr: self.launch_steamvr,
            test_haptics: self.test_haptics,
            microphone: self.microphone,
        }
    }
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum Command {
    /// Let a new headset pair with this PC, then stream to it. In the headset, open Quest Link,
    /// select OpenLink and confirm the code shown there. Afterwards `openlink run` is enough.
    Pair {
        #[command(flatten)]
        stream: StreamArgs,
    },
    /// Wait for a paired headset and stream to it, serving it again each time it reconnects,
    /// until interrupted.
    Run {
        #[command(flatten)]
        stream: StreamArgs,
    },
    /// Run in the background for a front end such as the Steam (Millennium) plugin: serve paired
    /// headsets, restarting as needed, and let a new headset pair when asked. Controlled with
    /// `openlink ctl`.
    Service {
        #[command(flatten)]
        stream: StreamArgs,
    },
    /// Send a request to the running `openlink service` and print its answer as one JSON line:
    /// status, pair, cancel or stop.
    Ctl {
        /// status, pair, cancel or stop
        request: String,
    },
    /// Show whether this PC has an identity that headsets can pair with.
    Status,
    /// Delete this PC's identity. Every headset paired with it must pair again (remove OpenLink
    /// from the headset's list of computers first).
    Forget,
}
