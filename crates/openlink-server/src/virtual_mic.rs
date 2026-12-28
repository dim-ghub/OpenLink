//! The headset's microphone as a PC input device ("OpenLink microphone"), through the PulseAudio
//! interface of PipeWire (or PulseAudio itself).
//!
//! Three pieces, all removed again when [`VirtualMic`] is dropped:
//! - a null sink (`openlink_mic_feed`) that runs on its own clock,
//! - a `pw-cat` process playing the headset's samples into it,
//! - a remapped source (`openlink_mic`) of that sink's monitor, which applications record from.
//!
//! A null sink drains its input whether or not anything records, so no stale audio builds up
//! while the microphone is unused (a pipe source would hold the last 640 ms instead). Blocks are
//! handed to a writer thread through a bounded queue and dropped when it is full, so a stalled
//! `pw-cat` never blocks the session.
//!
//! Checked on one PC (PipeWire 1.6 with its PulseAudio server): the source appears, a test tone
//! written in is recorded back intact, and the feed keeps draining while nothing records.

use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;

const FEED_SINK: &str = "openlink_mic_feed";
const SOURCE: &str = "openlink_mic";

/// Blocks (10 ms each) queued for the writer; more are dropped.
const QUEUE_BLOCKS: usize = 8;

/// The virtual microphone. Feed it 48 kHz mono signed 16-bit little-endian samples.
#[derive(Debug)]
pub struct VirtualMic {
    modules: Vec<u32>,
    player: Child,
    queue: Option<SyncSender<Vec<u8>>>,
    writer: Option<JoinHandle<()>>,
    dropped: u64,
}

impl VirtualMic {
    /// Creates the devices. Fails with a readable reason when `pactl` or `pw-cat` is missing or
    /// the audio server refuses.
    pub fn start() -> Result<Self, String> {
        remove_stale_modules();
        let mut modules = Vec::new();
        let made = (|| {
            modules.push(load_module(&[
                "module-null-sink",
                &format!("sink_name={FEED_SINK}"),
                "channels=1",
                "rate=48000",
                "sink_properties=device.description=OpenLink-microphone-feed",
            ])?);
            modules.push(load_module(&[
                "module-remap-source",
                &format!("master={FEED_SINK}.monitor"),
                &format!("source_name={SOURCE}"),
                "channels=1",
                "source_properties=device.description=OpenLink-microphone",
            ])?);
            Command::new("pw-cat")
                .args(["--playback", "--raw", "--target", FEED_SINK])
                .args(["--format", "s16", "--rate", "48000", "--channels", "1"])
                .args(["--latency", "20ms", "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("cannot start pw-cat: {e}"))
        })();
        let mut player = match made {
            Ok(p) => p,
            Err(e) => {
                unload_modules(&modules);
                return Err(e);
            }
        };
        let stdin = player.stdin.take().expect("piped stdin");
        let (queue, blocks) = sync_channel(QUEUE_BLOCKS);
        let writer = std::thread::Builder::new()
            .name("openlink-mic".into())
            .spawn(move || write_blocks(stdin, blocks))
            .map_err(|e| format!("cannot start the microphone writer: {e}"))?;
        Ok(Self {
            modules,
            player,
            queue: Some(queue),
            writer: Some(writer),
            dropped: 0,
        })
    }

    /// Queues one block of samples; drops it if the writer is behind.
    pub fn write(&mut self, samples: Vec<u8>) {
        if let Some(q) = &self.queue {
            match q.try_send(samples) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => self.dropped += 1,
                Err(TrySendError::Disconnected(_)) => self.queue = None,
            }
        }
    }

    /// Blocks dropped because the writer was behind.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

impl Drop for VirtualMic {
    fn drop(&mut self) {
        self.queue = None;
        let _ = self.player.kill();
        let _ = self.player.wait();
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
        unload_modules(&self.modules);
    }
}

fn write_blocks(mut stdin: ChildStdin, blocks: std::sync::mpsc::Receiver<Vec<u8>>) {
    for b in blocks {
        if stdin.write_all(&b).is_err() {
            return;
        }
    }
}

fn pactl(args: &[&str]) -> Result<String, String> {
    let out = Command::new("pactl")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cannot run pactl: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(format!("pactl {} failed: {}", args[0], why.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn load_module(args: &[&str]) -> Result<u32, String> {
    let mut all = vec!["load-module"];
    all.extend_from_slice(args);
    let out = pactl(&all)?;
    out.trim()
        .parse()
        .map_err(|_| format!("pactl load-module {}: unexpected answer", args[0]))
}

fn unload_modules(modules: &[u32]) {
    for id in modules.iter().rev() {
        let _ = pactl(&["unload-module", &id.to_string()]);
    }
}

/// Modules left behind by a run that did not exit cleanly.
fn remove_stale_modules() {
    if let Ok(list) = pactl(&["list", "short", "modules"]) {
        let mut stale = stale_module_ids(&list);
        stale.sort_unstable();
        unload_modules(&stale);
    }
}

/// The ids in `pactl list short modules` output that belong to this module's devices.
fn stale_module_ids(list: &str) -> Vec<u32> {
    let ours = [
        format!("sink_name={FEED_SINK} "),
        format!("source_name={SOURCE} "),
    ];
    list.lines()
        .filter(|l| {
            let l = format!("{} ", l.replace('\t', " "));
            ours.iter().any(|o| l.contains(o.as_str()))
        })
        .filter_map(|l| l.split_whitespace().next()?.parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_its_own_stale_modules() {
        let list = "\
7\tmodule-null-sink\tsink_name=openlink_mic_feed channels=1 rate=48000\t\n\
8\tmodule-remap-source\tmaster=openlink_mic_feed.monitor source_name=openlink_mic channels=1\t\n\
9\tmodule-null-sink\tsink_name=openlink_mic_feed_other\t\n\
10\tmodule-alsa-card\tdevice_id=0\t\n";
        assert_eq!(stale_module_ids(list), vec![7, 8]);
    }
}
