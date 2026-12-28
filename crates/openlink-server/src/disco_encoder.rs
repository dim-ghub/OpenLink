//! A live test source for Disco: ffmpeg's `testsrc2` pattern at the Disco picture size, flipped
//! bottom-up and encoded to HEVC in real time by an external `ffmpeg`.
//!
//! Keyframes only, so the newest picture can always be sent on its own and older ones dropped.
//! Packet sizes come from `framecrc` on stderr. The command line is unit
//! tested. Hardware: with `hevc_vaapi` on one AMD RDNA2 GPU, 3840x1920 at 72 Hz and 40 Mb/s
//! encoded at about 113 pictures a second (largest picture 224 kB), and the stream was shown on
//! one Quest 3 (1088 pictures received, no queue drops). Other GPUs and `libx265` are untested.

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Largest packet accepted from ffmpeg.
const MAX_PACKET: usize = 16 * 1024 * 1024;

/// The packet size from one `framecrc` line (`stream, dts, pts, duration, size, crc`).
pub fn framecrc_size(line: &str) -> Option<usize> {
    if line.starts_with('#') {
        return None;
    }
    let parts: Vec<&str> = line.split(',').map(str::trim).collect();
    if parts.len() < 6 || parts[0] != "0" {
        return None;
    }
    parts[4]
        .parse()
        .ok()
        .filter(|n| (1..=MAX_PACKET).contains(n))
}

/// The DRM render node VA-API encoders use: `OPENLINK_VAAPI_DEVICE`, else the first one.
pub(crate) fn vaapi_device() -> String {
    std::env::var("OPENLINK_VAAPI_DEVICE").unwrap_or_else(|_| "/dev/dri/renderD128".into())
}

/// Where to look for ffmpeg when `--ffmpeg` is not given.
pub fn default_ffmpeg() -> PathBuf {
    std::env::var_os("OPENLINK_FFMPEG").map_or_else(|| PathBuf::from("ffmpeg"), PathBuf::from)
}

#[derive(Debug, Clone)]
pub struct PatternConfig {
    pub ffmpeg: PathBuf,
    /// `hevc_vaapi` (GPU) or `libx265` (software).
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_mbps: u32,
}

impl PatternConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=400).contains(&self.bitrate_mbps) {
            return Err("the bit rate must be between 1 and 400 Mb/s".into());
        }
        if !(1..=120).contains(&self.fps) {
            return Err("the frame rate must be between 1 and 120".into());
        }
        if !(16..=8192).contains(&self.width) || !(16..=8192).contains(&self.height) {
            return Err("the picture size must be between 16 and 8192 pixels".into());
        }
        if self.codec.is_empty()
            || !self
                .codec
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err("the encoder name must be letters, digits and underscores".into());
        }
        Ok(())
    }

    /// ffmpeg arguments: generated input paced in real time, flipped, keyframes only, no
    /// B-frames; Annex B on stdout and `framecrc` on stderr.
    pub fn args(&self) -> Vec<String> {
        let vaapi = self.codec.ends_with("vaapi");
        let rate = format!("{}M", self.bitrate_mbps);
        let mut a: Vec<String> = vec!["-v".into(), "quiet".into()];
        if vaapi {
            a.extend(["-vaapi_device".into(), vaapi_device()]);
        }
        a.extend([
            "-re".into(),
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            format!(
                "testsrc2=size={}x{}:rate={}",
                self.width, self.height, self.fps
            ),
            "-vf".into(),
            if vaapi {
                "vflip,format=nv12,hwupload".into()
            } else {
                "vflip,format=yuv420p".into()
            },
            "-c:v".into(),
            self.codec.clone(),
            "-g".into(),
            "1".into(),
            "-bf".into(),
            "0".into(),
        ]);
        if vaapi {
            a.extend(["-rc_mode".into(), "CBR".into()]);
        } else {
            a.extend([
                "-preset".into(),
                "ultrafast".into(),
                "-tune".into(),
                "zerolatency".into(),
            ]);
        }
        a.extend(
            [
                "-b:v",
                &rate,
                "-maxrate",
                &rate,
                "-bufsize",
                &rate,
                "-map",
                "0:v",
                "-flush_packets",
                "1",
                "-f",
                "tee",
                "[f=framecrc:flush_packets=1]pipe:2|[f=hevc:flush_packets=1]pipe:1",
            ]
            .map(String::from),
        );
        a
    }
}

/// A running pattern encoder. Dropping it stops ffmpeg.
#[derive(Debug)]
pub struct PatternEncoder {
    child: Child,
    stop: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<Vec<u8>>>>,
    ended: Arc<AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl PatternEncoder {
    pub fn start(cfg: &PatternConfig) -> Result<Self, String> {
        cfg.validate()?;
        let mut child = Command::new(&cfg.ffmpeg)
            .args(cfg.args())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                format!(
                    "cannot start ffmpeg ({}): {e}. Install ffmpeg or pass --ffmpeg <path>.",
                    cfg.ffmpeg.display()
                )
            })?;
        let mut stdout = child.stdout.take().ok_or("ffmpeg has no stdout")?;
        let stderr = child.stderr.take().ok_or("ffmpeg has no stderr")?;
        let stop = Arc::new(AtomicBool::new(false));
        let latest = Arc::new(Mutex::new(None));
        let ended = Arc::new(AtomicBool::new(false));
        let reader = {
            let (stop, latest, ended) =
                (Arc::clone(&stop), Arc::clone(&latest), Arc::clone(&ended));
            std::thread::spawn(move || {
                let mut sizes = BufReader::new(stderr);
                let mut line = String::new();
                while !stop.load(Ordering::Relaxed) {
                    line.clear();
                    if sizes.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let Some(size) = framecrc_size(&line) else {
                        continue;
                    };
                    let mut packet = vec![0u8; size];
                    if stdout.read_exact(&mut packet).is_err() {
                        break;
                    }
                    *latest.lock().unwrap_or_else(|p| p.into_inner()) = Some(packet);
                }
                ended.store(true, Ordering::Relaxed);
            })
        };
        Ok(Self {
            child,
            stop,
            latest,
            ended,
            reader: Some(reader),
        })
    }

    /// The newest encoded picture since the last call, if any.
    pub fn take(&self) -> Option<Vec<u8>> {
        self.latest.lock().unwrap_or_else(|p| p.into_inner()).take()
    }

    /// ffmpeg stopped on its own.
    pub fn has_failed(&self) -> bool {
        self.ended.load(Ordering::Relaxed) && !self.stop.load(Ordering::Relaxed)
    }
}

impl Drop for PatternEncoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framecrc_lines_give_packet_sizes_and_junk_gives_none() {
        assert_eq!(
            framecrc_size("0,          0,          0,        1,    12345, 0xdeadbeef"),
            Some(12345)
        );
        assert_eq!(framecrc_size("#tb 0: 1/30"), None);
        assert_eq!(framecrc_size("1, 0, 0, 1, 10, 0x0"), None, "other stream");
        assert_eq!(framecrc_size("0, 0, 0, 1, 0, 0x0"), None, "empty packet");
        assert_eq!(framecrc_size("0, 0, 0, 1, 99999999999, 0x0"), None);
        assert_eq!(framecrc_size(""), None);
    }

    fn cfg(codec: &str) -> PatternConfig {
        PatternConfig {
            ffmpeg: "ffmpeg".into(),
            codec: codec.into(),
            width: 3840,
            height: 1920,
            fps: 72,
            bitrate_mbps: 40,
        }
    }

    #[test]
    fn command_is_flipped_keyframe_only_and_paced() {
        let a = cfg("hevc_vaapi").args();
        let at = |flag: &str| a.iter().position(|x| x == flag).map(|i| a[i + 1].as_str());
        assert_eq!(at("-i"), Some("testsrc2=size=3840x1920:rate=72"));
        assert_eq!(at("-vf"), Some("vflip,format=nv12,hwupload"));
        assert_eq!(at("-g"), Some("1"));
        assert_eq!(at("-bf"), Some("0"));
        assert_eq!(at("-b:v"), Some("40M"));
        assert!(a.contains(&"-re".to_string()));
        assert!(a.iter().position(|x| x == "-vaapi_device") < a.iter().position(|x| x == "-i"));
        let sw = cfg("libx265").args();
        assert!(!sw.contains(&"-vaapi_device".to_string()));
        assert!(sw.contains(&"vflip,format=yuv420p".to_string()));
    }

    #[test]
    fn settings_are_checked() {
        assert!(cfg("hevc_vaapi").validate().is_ok());
        assert!(cfg("a b").validate().is_err());
        assert!(
            PatternConfig {
                fps: 0,
                ..cfg("libx265")
            }
            .validate()
            .is_err()
        );
        assert!(
            PatternConfig {
                width: 9000,
                ..cfg("libx265")
            }
            .validate()
            .is_err()
        );
    }
}
