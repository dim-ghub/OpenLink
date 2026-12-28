//! Command execution. All output goes through the supplied writers so the
//! behavior is testable without spawning a process.

use std::io::Write;
use std::process::ExitCode;

use crate::cli::Command;
use crate::keystore::{RawStore, Slot, StoreError, open_raw_store};

/// Exit code for command-line usage errors.
pub const EXIT_USAGE: u8 = 2;
/// Exit code for invalid input to an implemented command.
pub const EXIT_INVALID_INPUT: u8 = 4;
/// Exit code for runtime failures (network, interrupt handler).
pub const EXIT_RUNTIME: u8 = 5;

/// Opens the server-key store on demand, so commands that do not need it never touch it.
pub type StoreOpener<'a> = &'a dyn Fn() -> Result<Box<dyn RawStore>, StoreError>;

pub fn run(command: &Command, out: &mut impl Write, err: &mut impl Write) -> ExitCode {
    ExitCode::from(execute(
        command,
        &|| open_raw_store(Slot::ServerKey),
        out,
        err,
    ))
}

fn execute(
    command: &Command,
    open: StoreOpener<'_>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> u8 {
    match command {
        Command::Pair { stream } => crate::server::console(&stream.to_options(), true, out, err),
        Command::Run { stream } => crate::server::console(&stream.to_options(), false, out, err),
        Command::Service { stream } => crate::service::serve(&stream.to_options(), out, err),
        Command::Ctl { request } => crate::service::ctl(request, out, err),
        Command::Status => status(open, out, err),
        Command::Forget => forget(open, out, err),
    }
}

fn status(open: StoreOpener<'_>, out: &mut impl Write, err: &mut impl Write) -> u8 {
    match open().and_then(|s| s.get()) {
        Ok(Some(_)) => {
            let _ = writeln!(
                out,
                "This PC has an identity. Headsets paired with it reconnect with `openlink run`."
            );
        }
        Ok(None) => {
            let _ = writeln!(
                out,
                "This PC has no identity yet; `openlink pair` creates one and pairs a headset."
            );
        }
        Err(e) => {
            let _ = writeln!(err, "error: {e}");
            return EXIT_RUNTIME;
        }
    }
    let _ = writeln!(
        out,
        "Headsets keep their own pairing; `openlink ctl status` shows the background service."
    );
    0
}

fn forget(open: StoreOpener<'_>, out: &mut impl Write, err: &mut impl Write) -> u8 {
    match open().and_then(|s| s.remove()) {
        Ok(true) => {
            let _ = writeln!(
                out,
                "Identity removed. Remove OpenLink from the headset's list of computers, then pair again with `openlink pair`."
            );
            0
        }
        Ok(false) => {
            let _ = writeln!(out, "No identity was stored; nothing to remove.");
            0
        }
        Err(e) => {
            let _ = writeln!(err, "error: could not remove the identity: {e}");
            EXIT_RUNTIME
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keystore::MemoryStore;
    use std::sync::Arc;

    fn run_with(store: &Arc<MemoryStore>, c: Command) -> (u8, String, String) {
        struct Shared(Arc<MemoryStore>);
        impl RawStore for Shared {
            fn get(&self) -> Result<Option<Vec<u8>>, StoreError> {
                self.0.get()
            }
            fn put(&self, bytes: &[u8]) -> Result<(), StoreError> {
                self.0.put(bytes)
            }
            fn remove(&self) -> Result<bool, StoreError> {
                self.0.remove()
            }
        }
        let s = Arc::clone(store);
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let code = execute(
            &c,
            &move || Ok(Box::new(Shared(Arc::clone(&s)))),
            &mut o,
            &mut e,
        );
        (
            code,
            String::from_utf8(o).unwrap(),
            String::from_utf8(e).unwrap(),
        )
    }

    #[test]
    fn status_and_forget_follow_the_stored_identity() {
        let store = Arc::new(MemoryStore::default());
        let (code, out, _) = run_with(&store, Command::Status);
        assert_eq!(code, 0);
        assert!(out.contains("no identity yet"));
        assert!(
            run_with(&store, Command::Forget)
                .1
                .contains("nothing to remove")
        );

        store.put(&[1; 32]).unwrap();
        assert!(
            run_with(&store, Command::Status)
                .1
                .contains("has an identity")
        );
        let (code, out, _) = run_with(&store, Command::Forget);
        assert_eq!(code, 0);
        assert!(out.contains("Identity removed"));
        assert!(store.get().unwrap().is_none());
    }

    #[test]
    fn store_failures_are_reported_without_secrets() {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let code = execute(
            &Command::Status,
            &|| Err(StoreError::Unavailable("no keyring".into())),
            &mut o,
            &mut e,
        );
        assert_eq!(code, EXIT_RUNTIME);
        assert!(String::from_utf8(e).unwrap().contains("no keyring"));
    }
}
