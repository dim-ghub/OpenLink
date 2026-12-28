//! `openlink service`: the server as a background process for a small front end (the Millennium
//! plugin in `millennium-plugin/`, which starts it with Steam). It serves paired headsets,
//! restarting the server when it stops, and lets a new headset pair only when asked. Front ends
//! talk to it through `openlink ctl <command>`, which connects to a Unix socket in the per-user
//! link directory (`driver_link_io::default_dir`, created 0700).
//!
//! Pairing is confirmed on the headset: the PC never sees the code. `pair` opens a window of
//! [`PAIR_WINDOW`] in which a new headset's request is answered; the window closes when a pairing
//! completes, on `cancel`, or when it runs out.
//!
//! Commands (one line per connection, one JSON line back): `status`, `pair`, `cancel`, `stop`.
//!
//! The state model and request handling are unit tested.

use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::server::{Notice, Options};

/// How long `pair` lets a new headset pair.
pub const PAIR_WINDOW: Duration = Duration::from_secs(180);

/// Where the server is, as a front end shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Starting,
    /// Advertising; no headset connected.
    Waiting,
    /// A new headset is pairing: the user confirms the code on the headset.
    ConfirmOnHeadset,
    /// A headset connected and is setting up its stream.
    Connecting,
    Streaming,
    /// The server stopped with an error and will be restarted.
    Retrying,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Starting => "starting",
            Phase::Waiting => "waiting",
            Phase::ConfirmOnHeadset => "confirmOnHeadset",
            Phase::Connecting => "connecting",
            Phase::Streaming => "streaming",
            Phase::Retrying => "retrying",
        }
    }
}

/// What the service knows. Pure: the I/O loop feeds it notices, requests and the time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub phase: Phase,
    /// Until when a new headset may pair (`None`: not allowed).
    pub pairing_until: Option<Instant>,
    /// A new headset asked to pair while pairing was not allowed (cleared by `pair`/`cancel`).
    pub new_headset: bool,
    pub error: Option<String>,
    pub message: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self {
            phase: Phase::Starting,
            pairing_until: None,
            new_headset: false,
            error: None,
            message: None,
        }
    }

    pub fn pairing(&self) -> bool {
        self.pairing_until.is_some()
    }

    /// Closes the pairing window once it has run out.
    pub fn tick(&mut self, now: Instant) {
        if self.pairing_until.is_some_and(|t| now >= t) {
            self.pairing_until = None;
        }
    }

    /// Applies a server notice.
    pub fn apply(&mut self, notice: &Notice) {
        match notice {
            Notice::Advertising { .. } => {
                self.phase = Phase::Waiting;
                self.error = None;
            }
            Notice::Connected => self.phase = Phase::Connecting,
            Notice::PairingRequested {
                new: true,
                answered,
            } => {
                if *answered {
                    self.phase = Phase::ConfirmOnHeadset;
                } else {
                    self.new_headset = true;
                }
            }
            Notice::PairingRequested { new: false, .. } => self.phase = Phase::Connecting,
            Notice::PairingConcluded { ok } => {
                if *ok {
                    self.pairing_until = None;
                    self.new_headset = false;
                }
                self.phase = Phase::Connecting;
            }
            Notice::Streaming => self.phase = Phase::Streaming,
            Notice::ConnectionEnded { error, .. } => {
                self.error = error.clone();
                self.phase = Phase::Waiting;
            }
            Notice::Line(_) => {}
        }
        if let Some(line) = notice.line() {
            self.message = Some(line);
        }
    }

    pub fn to_json(&self) -> String {
        let mut s = format!(
            "{{\"running\":true,\"phase\":\"{}\",\"pairing\":{},\"newHeadset\":{}",
            self.phase.name(),
            self.pairing(),
            self.new_headset
        );
        for (key, value) in [("error", &self.error), ("message", &self.message)] {
            if let Some(v) = value {
                s += &format!(",\"{key}\":{}", json_string(v));
            }
        }
        s.push('}');
        s
    }
}

fn json_string(v: &str) -> String {
    let mut s = String::with_capacity(v.len() + 2);
    s.push('"');
    for c in v.chars() {
        match c {
            '"' => s += "\\\"",
            '\\' => s += "\\\\",
            '\n' => s += "\\n",
            '\r' => s += "\\r",
            '\t' => s += "\\t",
            c if (c as u32) < 0x20 => s += &format!("\\u{:04x}", c as u32),
            c => s.push(c),
        }
    }
    s.push('"');
    s
}

/// A request from `openlink ctl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Status,
    Pair,
    Cancel,
    Stop,
}

impl Request {
    pub fn parse(line: &str) -> Option<Self> {
        Some(match line.trim() {
            "status" => Request::Status,
            "pair" => Request::Pair,
            "cancel" => Request::Cancel,
            "stop" => Request::Stop,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Request::Status => "status",
            Request::Pair => "pair",
            Request::Cancel => "cancel",
            Request::Stop => "stop",
        }
    }
}

/// Applies a request to the state; returns whether the service should exit.
pub fn handle(state: &mut State, request: Request, now: Instant) -> bool {
    match request {
        Request::Status => false,
        Request::Pair => {
            state.pairing_until = Some(now + PAIR_WINDOW);
            state.new_headset = false;
            false
        }
        Request::Cancel => {
            state.pairing_until = None;
            state.new_headset = false;
            false
        }
        Request::Stop => true,
    }
}

/// The restart delay after `failures` consecutive server failures: 2 s doubling to a minute (a
/// headset that is off is not an emergency).
pub fn backoff(failures: u32) -> Duration {
    Duration::from_secs(2u64 << failures.saturating_sub(1).min(5)).min(Duration::from_secs(60))
}

// ---- the process ---------------------------------------------------------------------------

pub use imp::{ctl, serve};

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

mod imp {
    use super::*;
    use crate::server::{Controls, Source};
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    fn socket_path() -> Result<PathBuf, String> {
        Ok(crate::driver_link_io::default_dir()?.join("control.sock"))
    }

    /// `openlink ctl <request>`: sends one request to the running service and prints its answer.
    /// `status` with no service running prints `{"running":false}` and succeeds.
    pub fn ctl(request: &str, out: &mut impl Write, err: &mut impl Write) -> u8 {
        let Some(req) = Request::parse(request) else {
            let _ = writeln!(
                err,
                "error: unknown request {request:?}; use status, pair, cancel or stop"
            );
            return crate::commands::EXIT_USAGE;
        };
        let path = match socket_path() {
            Ok(p) => p,
            Err(e) => {
                let _ = writeln!(err, "error: {e}");
                return crate::commands::EXIT_RUNTIME;
            }
        };
        let answer = (|| -> std::io::Result<String> {
            let mut s = UnixStream::connect(&path)?;
            s.set_read_timeout(Some(Duration::from_secs(15)))?;
            writeln!(s, "{}", req.name())?;
            let mut line = String::new();
            BufReader::new(s).read_line(&mut line)?;
            Ok(line)
        })();
        match answer {
            Ok(line) => {
                let _ = writeln!(out, "{}", line.trim_end());
                0
            }
            Err(_) if req == Request::Status => {
                let _ = writeln!(out, "{{\"running\":false}}");
                0
            }
            Err(e) => {
                let _ = writeln!(err, "error: the OpenLink service is not running ({e})");
                crate::commands::EXIT_RUNTIME
            }
        }
    }

    /// Binds the control socket, refusing when another service answers on it.
    fn bind(path: &PathBuf) -> Result<UnixListener, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {dir:?}: {e}"))?;
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        if UnixStream::connect(path).is_ok() {
            return Err("an OpenLink service is already running".into());
        }
        let _ = std::fs::remove_file(path); // a stale socket from a service that did not exit cleanly
        let listener = UnixListener::bind(path).map_err(|e| format!("cannot listen: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("cannot listen: {e}"))?;
        Ok(listener)
    }

    pub fn serve(opts: &Options, out: &mut impl Write, err: &mut impl Write) -> u8 {
        let path = match socket_path() {
            Ok(p) => p,
            Err(e) => {
                let _ = writeln!(err, "error: {e}");
                return crate::commands::EXIT_RUNTIME;
            }
        };
        let listener = match bind(&path) {
            Ok(l) => l,
            Err(e) => {
                let _ = writeln!(err, "error: {e}");
                return crate::commands::EXIT_RUNTIME;
            }
        };
        let quit = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let quit = Arc::clone(&quit);
            let _ = ctrlc::set_handler(move || quit.store(true, Ordering::SeqCst));
        }
        let state = Arc::new(Mutex::new(State::new()));
        let controls = Arc::new(Controls::default());
        let server = {
            let (opts, state, controls) = (opts.clone(), Arc::clone(&state), Arc::clone(&controls));
            std::thread::spawn(move || run_server(&opts, &state, &controls))
        };
        let _ = writeln!(out, "OpenLink service ready.");
        while !quit.load(Ordering::SeqCst) {
            {
                let mut s = lock(&state);
                s.tick(Instant::now());
                controls.allow_pairing.store(s.pairing(), Ordering::Relaxed);
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    if answer(stream, &state) {
                        break;
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        controls.stop.store(true, Ordering::Relaxed);
        let _ = server.join();
        let _ = std::fs::remove_file(&path);
        let _ = writeln!(out, "OpenLink service stopped.");
        0
    }

    /// Runs the server until stopped, starting it again after a failure.
    fn run_server(opts: &Options, state: &Arc<Mutex<State>>, controls: &Controls) {
        let mut failures = 0u32;
        while !controls.stop.load(Ordering::Relaxed) {
            lock(state).phase = Phase::Starting;
            let mut served = false;
            let result = Source::from_options(opts).and_then(|mut source| {
                crate::server::serve(opts, &mut source, controls, &mut |n: Notice| {
                    served |= matches!(n, Notice::Streaming);
                    lock(state).apply(&n);
                })
            });
            let Err(e) = result else { break };
            failures = if served { 1 } else { failures + 1 };
            {
                let mut s = lock(state);
                s.error = Some(e);
                s.phase = Phase::Retrying;
            }
            let until = Instant::now() + backoff(failures);
            while Instant::now() < until && !controls.stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    /// Reads one request line and answers with the state; returns whether to exit. Never blocks
    /// the loop for long: a client that sends nothing is dropped after a second.
    fn answer(stream: UnixStream, state: &Arc<Mutex<State>>) -> bool {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
        let mut line = String::new();
        let mut reader = BufReader::new(&stream);
        if reader.read_line(&mut line).is_err() {
            return false;
        }
        let mut writer = &stream;
        let Some(request) = Request::parse(&line) else {
            let _ = writeln!(writer, "{{\"running\":true,\"error\":\"unknown request\"}}");
            return false;
        };
        let mut s = lock(state);
        let exit = handle(&mut s, request, Instant::now());
        let reply = s.to_json();
        drop(s);
        let _ = writeln!(writer, "{reply}");
        exit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_pairing_is_confirmed_on_the_headset_then_streams() {
        let t = Instant::now();
        let mut s = State::new();
        s.apply(&Notice::Advertising { port: 1 });
        assert_eq!(s.phase, Phase::Waiting);
        assert!(!handle(&mut s, Request::Pair, t));
        assert!(s.pairing());
        s.apply(&Notice::Connected);
        s.apply(&Notice::PairingRequested {
            new: true,
            answered: true,
        });
        assert_eq!(s.phase, Phase::ConfirmOnHeadset);
        assert!(s.to_json().contains("\"phase\":\"confirmOnHeadset\""));
        s.apply(&Notice::PairingConcluded { ok: true });
        assert!(!s.pairing(), "the window closes once a headset paired");
        s.apply(&Notice::Streaming);
        assert_eq!(s.phase, Phase::Streaming);
        s.apply(&Notice::ConnectionEnded {
            pictures: 9,
            error: None,
        });
        assert_eq!(s.phase, Phase::Waiting);
    }

    #[test]
    fn a_refused_new_headset_is_flagged_and_the_window_expires() {
        let t = Instant::now();
        let mut s = State::new();
        s.apply(&Notice::PairingRequested {
            new: true,
            answered: false,
        });
        assert!(s.new_headset);
        assert!(s.to_json().contains("\"newHeadset\":true"));
        handle(&mut s, Request::Pair, t);
        assert!(!s.new_headset && s.pairing());
        s.tick(t + PAIR_WINDOW - Duration::from_secs(1));
        assert!(s.pairing());
        s.tick(t + PAIR_WINDOW);
        assert!(!s.pairing());
        handle(&mut s, Request::Pair, t);
        handle(&mut s, Request::Cancel, t);
        assert!(!s.pairing());
        assert!(handle(&mut s, Request::Stop, t));
    }

    #[test]
    fn a_paired_headset_goes_straight_to_connecting_and_failures_are_shown() {
        let mut s = State::new();
        s.apply(&Notice::PairingRequested {
            new: false,
            answered: true,
        });
        assert_eq!(s.phase, Phase::Connecting);
        s.apply(&Notice::ConnectionEnded {
            pictures: 0,
            error: Some("closed".into()),
        });
        assert_eq!(s.error.as_deref(), Some("closed"));
        assert!(s.to_json().contains("\"error\":\"closed\""));
    }

    #[test]
    fn backoff_doubles_to_a_minute() {
        assert_eq!(backoff(1), Duration::from_secs(2));
        assert_eq!(backoff(2), Duration::from_secs(4));
        assert_eq!(backoff(10), Duration::from_secs(60));
    }

    #[test]
    fn requests_parse_and_json_is_escaped() {
        assert_eq!(Request::parse("pair\n"), Some(Request::Pair));
        assert_eq!(Request::parse("confirm"), None);
        assert_eq!(json_string("a\"b\\c\n\u{1}"), "\"a\\\"b\\\\c\\n\\u0001\"");
    }
}
