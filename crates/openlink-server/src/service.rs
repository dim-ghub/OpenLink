//! `openlink service`: the server as a background process for a small front end (the Millennium
//! plugin in `millennium-plugin/`, which starts it with Steam). It serves the stored pairing with
//! the SteamVR driver link, restarting the engine when it stops, and pairs a new headset only when
//! asked. Front ends talk to it through `openlink ctl <command>`, which connects to a Unix socket in
//! the per-user link directory (`driver_link_io::default_dir`, created 0700).
//!
//! The pairing code travels only over that socket, to be shown on screen; it is never logged and
//! never written to a file. Progress lines that contain it are dropped.
//!
//! Commands (one line per connection, one JSON line back): `status`, `pair` (pair a new headset,
//! then serve it), `confirm` / `reject` (the codes match / do not), `cancel` (stop pairing, go back
//! to serving the stored pairing), `stop` (end the service).
//!
//! Verification: the state model and the request handling are unit tested; the socket loop was run
//! by hand on Linux. Unix only for now (Windows has the desktop app).

use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::cli::SessionArgs;
use crate::engine::{self, Event, Handle};
use crate::pair_cmd::Mode;

/// Where the engine is, as a front end shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// No headset is paired; waiting for the user to start pairing.
    Unpaired,
    Starting,
    /// Advertising; the headset has not connected.
    Waiting,
    /// Pairing: a code is shown on both sides and the user decides.
    AwaitingConfirmation,
    /// A trusted or just-paired headset is setting up its streaming connection.
    Connecting,
    Streaming,
    /// The headset went away; waiting for it again.
    Reconnecting,
    /// The engine stopped with an error and will be restarted.
    Retrying,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Unpaired => "unpaired",
            Phase::Starting => "starting",
            Phase::Waiting => "waiting",
            Phase::AwaitingConfirmation => "awaitingConfirmation",
            Phase::Connecting => "connecting",
            Phase::Streaming => "streaming",
            Phase::Reconnecting => "reconnecting",
            Phase::Retrying => "retrying",
        }
    }
}

/// What the service knows. Pure: the I/O loop feeds it engine events and requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub phase: Phase,
    /// The engine is pairing a new headset (not serving a stored one).
    pub pairing: bool,
    /// A headset is paired (a trust record is stored).
    pub paired: bool,
    /// Short, non-secret id of the paired headset.
    pub headset: Option<String>,
    /// Shown only while [`Phase::AwaitingConfirmation`].
    pub code: Option<String>,
    pub error: Option<String>,
    /// The last progress line (never one with the code in it).
    pub message: Option<String>,
}

/// What the I/O loop should do after an engine event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    Nothing,
    /// The engine ended: start it again (after a pause when it failed).
    Restart {
        pause: bool,
    },
}

/// Lines that contain the pairing code are shown on screen only, never kept (as in the app).
fn keep_line(line: &str) -> bool {
    !(line.starts_with("Confirm this code")
        || line.starts_with("Trusted headset: confirming")
        || line.starts_with("Type y and Enter"))
}

impl State {
    pub fn new(paired: bool, headset: Option<String>) -> Self {
        Self {
            phase: if paired {
                Phase::Starting
            } else {
                Phase::Unpaired
            },
            pairing: false,
            paired,
            headset,
            code: None,
            error: None,
            message: None,
        }
    }

    /// The engine `start` call for the next run: pairing if asked, else the stored pairing, else
    /// nothing (wait for `pair`).
    pub fn next_mode(&self) -> Option<Mode> {
        if self.pairing {
            Some(Mode::Pair)
        } else if self.paired {
            Some(Mode::Run)
        } else {
            None
        }
    }

    pub fn apply(&mut self, event: &Event) -> After {
        match event {
            Event::Waiting => {
                self.phase = if self.phase == Phase::Streaming || self.phase == Phase::Reconnecting
                {
                    Phase::Reconnecting
                } else {
                    Phase::Waiting
                };
                self.code = None;
            }
            Event::Code { code, auto } => {
                if *auto {
                    self.phase = Phase::Connecting;
                    self.code = None;
                } else {
                    self.phase = Phase::AwaitingConfirmation;
                    self.code = Some(code.clone());
                }
            }
            Event::Paired { id } => {
                self.phase = Phase::Connecting;
                self.code = None;
                self.paired = true;
                self.pairing = false;
                self.headset = Some(id.clone());
                self.error = None;
            }
            Event::Streaming => {
                self.phase = Phase::Streaming;
                self.code = None;
                self.error = None;
            }
            Event::Disconnected => {
                self.phase = Phase::Reconnecting;
                self.code = None;
            }
            Event::Log(line) => {
                if keep_line(line) {
                    self.message = Some(line.clone());
                }
            }
            Event::Ended { error } => {
                self.code = None;
                self.error = error.clone();
                if error.is_some() && self.pairing {
                    // A failed or rejected pairing returns to serving the stored pairing.
                    self.pairing = false;
                }
                self.phase = match self.next_mode() {
                    None => Phase::Unpaired,
                    Some(_) if error.is_some() => Phase::Retrying,
                    Some(_) => Phase::Starting,
                };
                if self.next_mode().is_some() {
                    return After::Restart {
                        pause: error.is_some(),
                    };
                }
            }
        }
        After::Nothing
    }

    pub fn to_json(&self) -> String {
        let mut s = format!(
            "{{\"running\":true,\"phase\":\"{}\",\"pairing\":{},\"paired\":{}",
            self.phase.name(),
            self.pairing,
            self.paired
        );
        for (key, value) in [
            ("headset", &self.headset),
            ("code", &self.code),
            ("error", &self.error),
            ("message", &self.message),
        ] {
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
    Confirm,
    Reject,
    Cancel,
    Stop,
}

impl Request {
    pub fn parse(line: &str) -> Option<Self> {
        Some(match line.trim() {
            "status" => Request::Status,
            "pair" => Request::Pair,
            "confirm" => Request::Confirm,
            "reject" => Request::Reject,
            "cancel" => Request::Cancel,
            "stop" => Request::Stop,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Request::Status => "status",
            Request::Pair => "pair",
            Request::Confirm => "confirm",
            Request::Reject => "reject",
            Request::Cancel => "cancel",
            Request::Stop => "stop",
        }
    }
}

/// What the I/O loop must do for a request, besides answering with the state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Confirm,
    Reject,
    /// Stop the engine; the next one runs in the state's `next_mode`.
    Restart,
    Exit,
}

/// Applies a request to the state. Errors are answers too (`{"error": ...}` on the state).
pub fn handle(state: &mut State, request: Request) -> Result<Action, &'static str> {
    match request {
        Request::Status => Ok(Action::None),
        Request::Pair => {
            if state.pairing {
                return Ok(Action::None);
            }
            state.pairing = true;
            state.error = None;
            state.phase = Phase::Starting;
            Ok(Action::Restart)
        }
        Request::Confirm | Request::Reject => {
            if state.phase != Phase::AwaitingConfirmation {
                return Err("no pairing code is waiting for an answer");
            }
            state.code = None;
            state.phase = Phase::Connecting;
            Ok(if request == Request::Confirm {
                Action::Confirm
            } else {
                Action::Reject
            })
        }
        Request::Cancel => {
            if !state.pairing {
                return Ok(Action::None);
            }
            state.pairing = false;
            state.code = None;
            state.phase = if state.paired {
                Phase::Starting
            } else {
                Phase::Unpaired
            };
            Ok(Action::Restart)
        }
        Request::Stop => Ok(Action::Exit),
    }
}

// ---- the process ---------------------------------------------------------------------------

#[cfg(unix)]
pub use imp::{ctl, serve};

#[cfg(not(unix))]
pub fn serve(_: &SessionArgs, _: &mut impl Write, err: &mut impl Write) -> u8 {
    let _ = writeln!(
        err,
        "error: `openlink service` is not available on this system yet; use the desktop app."
    );
    crate::commands::EXIT_NOT_IMPLEMENTED
}

#[cfg(not(unix))]
pub fn ctl(_: &str, _: &mut impl Write, err: &mut impl Write) -> u8 {
    let _ = writeln!(
        err,
        "error: `openlink ctl` is not available on this system yet."
    );
    crate::commands::EXIT_NOT_IMPLEMENTED
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::mpsc;

    fn socket_path() -> Result<PathBuf, String> {
        Ok(crate::driver_link_io::default_dir()?.join("control.sock"))
    }

    fn stored_pairing() -> (bool, Option<String>) {
        match crate::trust::open_default_store().and_then(|s| s.load()) {
            Ok(Some(rec)) => (true, Some(rec.short_fingerprint())),
            _ => (false, None),
        }
    }

    /// `openlink ctl <request>`: sends one request to the running service and prints its answer.
    /// `status` with no service running prints `{"running":false}` and succeeds.
    pub fn ctl(request: &str, out: &mut impl Write, err: &mut impl Write) -> u8 {
        let Some(req) = Request::parse(request) else {
            let _ = writeln!(
                err,
                "error: unknown request {request:?}; use status, pair, confirm, reject, cancel or stop"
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

    pub fn serve(opts: &SessionArgs, out: &mut impl Write, err: &mut impl Write) -> u8 {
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
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let stop = Arc::clone(&stop);
            let _ =
                ctrlc::set_handler(move || stop.store(true, std::sync::atomic::Ordering::SeqCst));
        }
        let (paired, headset) = stored_pairing();
        let state = Arc::new(Mutex::new(State::new(paired, headset)));
        let _ = writeln!(out, "OpenLink service ready.");
        let code = run_loop(opts, &listener, &state, &stop, err);
        let _ = std::fs::remove_file(&path);
        let _ = writeln!(out, "OpenLink service stopped.");
        code
    }

    fn run_loop(
        opts: &SessionArgs,
        listener: &UnixListener,
        state: &Arc<Mutex<State>>,
        stop: &Arc<std::sync::atomic::AtomicBool>,
        err: &mut impl Write,
    ) -> u8 {
        let mut args = opts.clone();
        args.driver_link = true;
        let (ended_tx, ended_rx) = mpsc::channel::<(u64, After)>();
        let mut handle: Option<Arc<Handle>> = None;
        let mut generation = 0u64;
        // When to start the next engine (None: not wanted now).
        let mut start_at: Option<Instant> = Some(Instant::now());
        let mut failures = 0u32;
        loop {
            if stop.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            // Engine endings, from the engine's own thread.
            while let Ok((generation_of, after)) = ended_rx.try_recv() {
                if generation_of != generation {
                    continue; // an engine that was replaced on purpose
                }
                handle = None;
                if let After::Restart { pause } = after {
                    failures = if pause { failures + 1 } else { 0 };
                    // 2 s doubling to a minute: a headset that is off is not an emergency.
                    let delay = if pause {
                        Duration::from_secs(2u64 << failures.min(5)).min(Duration::from_secs(60))
                    } else {
                        Duration::from_millis(200)
                    };
                    start_at = Some(Instant::now() + delay);
                }
            }
            if handle.is_none() && start_at.is_some_and(|t| Instant::now() >= t) {
                start_at = None;
                let mode = lock(state).next_mode();
                if let Some(mode) = mode {
                    generation += 1;
                    match start_engine(mode, &args, state, generation, ended_tx.clone()) {
                        Ok(h) => handle = Some(h),
                        Err(e) => {
                            let _ = writeln!(err, "OpenLink engine did not start: {e}");
                            let mut s = lock(state);
                            s.error = Some(e);
                            s.phase = Phase::Retrying;
                            failures += 1;
                            start_at = Some(
                                Instant::now()
                                    + Duration::from_secs(2u64 << failures.min(5))
                                        .min(Duration::from_secs(60)),
                            );
                        }
                    }
                }
            }
            // One request at a time; each connection carries one line.
            match listener.accept() {
                Ok((stream, _)) => {
                    let action = answer(stream, state);
                    match action {
                        Action::None => {}
                        Action::Confirm => {
                            if let Some(h) = &handle {
                                h.confirm();
                            }
                        }
                        Action::Reject => {
                            if let Some(h) = &handle {
                                h.reject();
                            }
                        }
                        Action::Restart => {
                            if let Some(h) = handle.take() {
                                generation += 1; // its ending is no longer ours
                                h.cancel();
                                h.join();
                            }
                            failures = 0;
                            start_at = Some(Instant::now());
                        }
                        Action::Exit => break,
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        if let Some(h) = handle.take() {
            h.cancel();
            h.join();
        }
        0
    }

    fn start_engine(
        mode: Mode,
        args: &SessionArgs,
        state: &Arc<Mutex<State>>,
        generation: u64,
        ended: mpsc::Sender<(u64, After)>,
    ) -> Result<Arc<Handle>, String> {
        {
            let mut s = lock(state);
            s.phase = Phase::Starting;
        }
        let shared = Arc::clone(state);
        let report: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(move |event: Event| {
            let after = lock(&shared).apply(&event);
            if matches!(event, Event::Ended { .. }) {
                let _ = ended.send((generation, after));
            }
        });
        engine::start(mode, args.clone(), report).map(Arc::new)
    }

    /// Reads one request line and answers with the state (or an error). Never blocks the loop for
    /// long: a client that sends nothing is dropped after a second.
    fn answer(stream: UnixStream, state: &Arc<Mutex<State>>) -> Action {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
        let mut line = String::new();
        let mut reader = BufReader::new(&stream);
        if reader.read_line(&mut line).is_err() {
            return Action::None;
        }
        let mut writer = &stream;
        let Some(request) = Request::parse(&line) else {
            let _ = writeln!(writer, "{{\"running\":true,\"error\":\"unknown request\"}}");
            return Action::None;
        };
        let mut s = lock(state);
        let result = handle(&mut s, request);
        let reply = match result {
            Ok(_) => s.to_json(),
            Err(e) => {
                let mut v = s.clone();
                v.error = Some(e.to_string());
                v.to_json()
            }
        };
        drop(s);
        let _ = writeln!(writer, "{reply}");
        result.unwrap_or(Action::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_pairing_shows_the_code_then_serves_the_headset() {
        let mut s = State::new(false, None);
        assert_eq!(s.phase, Phase::Unpaired);
        assert_eq!(s.next_mode(), None);
        assert_eq!(handle(&mut s, Request::Pair), Ok(Action::Restart));
        assert_eq!(s.next_mode(), Some(Mode::Pair));
        s.apply(&Event::Waiting);
        s.apply(&Event::Code {
            code: "1234".into(),
            auto: false,
        });
        assert_eq!(s.phase, Phase::AwaitingConfirmation);
        assert!(s.to_json().contains("\"code\":\"1234\""));
        assert_eq!(handle(&mut s, Request::Confirm), Ok(Action::Confirm));
        assert_eq!(s.code, None);
        s.apply(&Event::Paired { id: "ab12".into() });
        s.apply(&Event::Streaming);
        assert_eq!(s.phase, Phase::Streaming);
        assert!(s.paired && !s.pairing);
        assert!(!s.to_json().contains("code"));
        // After pairing, an ending restarts the engine serving the stored pairing.
        assert_eq!(
            s.apply(&Event::Ended { error: None }),
            After::Restart { pause: false }
        );
        assert_eq!(s.next_mode(), Some(Mode::Run));
    }

    #[test]
    fn a_trusted_headset_never_exposes_its_code() {
        let mut s = State::new(true, Some("ab12".into()));
        s.apply(&Event::Code {
            code: "9999".into(),
            auto: true,
        });
        assert_eq!(s.phase, Phase::Connecting);
        assert_eq!(s.code, None);
        s.apply(&Event::Log(
            "Trusted headset: confirming on this PC automatically. Code on the headset: 9999"
                .into(),
        ));
        s.apply(&Event::Log(
            "Confirm this code matches the one on the headset: 9999".into(),
        ));
        assert!(!s.to_json().contains("9999"));
    }

    #[test]
    fn a_failed_pairing_returns_to_the_stored_pairing_after_a_pause() {
        let mut s = State::new(true, Some("ab12".into()));
        handle(&mut s, Request::Pair).unwrap();
        let after = s.apply(&Event::Ended {
            error: Some("rejected".into()),
        });
        assert_eq!(after, After::Restart { pause: true });
        assert!(!s.pairing);
        assert_eq!(s.next_mode(), Some(Mode::Run));
        assert_eq!(s.phase, Phase::Retrying);
    }

    #[test]
    fn without_a_pairing_an_ending_waits_for_the_user() {
        let mut s = State::new(false, None);
        handle(&mut s, Request::Pair).unwrap();
        assert_eq!(
            s.apply(&Event::Ended {
                error: Some("x".into())
            }),
            After::Nothing
        );
        assert_eq!(s.phase, Phase::Unpaired);
    }

    #[test]
    fn answers_need_a_waiting_code_and_disconnects_show_as_reconnecting() {
        let mut s = State::new(true, None);
        assert!(handle(&mut s, Request::Confirm).is_err());
        s.apply(&Event::Streaming);
        s.apply(&Event::Disconnected);
        assert_eq!(s.phase, Phase::Reconnecting);
        s.apply(&Event::Waiting);
        assert_eq!(s.phase, Phase::Reconnecting);
        assert_eq!(handle(&mut s, Request::Stop), Ok(Action::Exit));
        assert_eq!(handle(&mut s, Request::Cancel), Ok(Action::None));
    }

    #[test]
    fn requests_parse_and_json_is_escaped() {
        assert_eq!(Request::parse("status\n"), Some(Request::Status));
        assert_eq!(Request::parse("nope"), None);
        let mut s = State::new(false, None);
        s.message = Some("a \"quoted\"\\ line\n".into());
        let j = s.to_json();
        assert!(j.contains(r#""message":"a \"quoted\"\\ line\n""#), "{j}");
        assert!(j.starts_with("{\"running\":true,\"phase\":\"unpaired\""));
    }
}
