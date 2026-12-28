//! Starts SteamVR when a headset connects and the OpenLink driver is not running yet, so that
//! connecting the headset is enough, as with Meta's own PC software. SteamVR is started through
//! Steam (`steam steam://run/250820`), which also starts Steam if it is not running. The decision
//! is pure ([`should_launch`]) and unit tested; starting the program is not.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// SteamVR's Steam app id.
const STEAMVR_URL: &str = "steam://run/250820";

/// How long after a start no second one is tried: SteamVR takes several seconds before its
/// driver connects, and a headset that reconnects meanwhile must not start it again.
pub const COOLDOWN: Duration = Duration::from_secs(60);

/// Whether to start SteamVR now: only when the driver is not connected and no start was tried
/// within [`COOLDOWN`].
pub fn should_launch(driver_connected: bool, last: Option<Instant>, now: Instant) -> bool {
    !driver_connected && last.is_none_or(|t| now.saturating_duration_since(t) >= COOLDOWN)
}

/// Starts SteamVR through Steam, without waiting for it. Its output is discarded.
pub fn launch() -> Result<(), String> {
    let mut child = Command::new("steam")
        .arg(STEAMVR_URL)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run steam: {e}"))?;
    // Reap it when it exits (the `steam` command hands the request to the running Steam).
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launches_only_without_a_driver_and_after_the_cooldown() {
        let t0 = Instant::now();
        assert!(should_launch(false, None, t0));
        assert!(!should_launch(true, None, t0));
        assert!(!should_launch(false, Some(t0), t0 + Duration::from_secs(5)));
        assert!(should_launch(false, Some(t0), t0 + COOLDOWN));
        assert!(!should_launch(true, Some(t0), t0 + COOLDOWN));
    }
}
