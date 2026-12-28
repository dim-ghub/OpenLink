//! OpenLink server: the `openlink` command and the session code behind it (the Disco protocol,
//! `docs/protocol/08-disco.md`).

#[cfg(not(target_os = "linux"))]
compile_error!("OpenLink currently supports Linux only.");

pub mod cli;
pub mod commands;
pub mod console;
pub mod disco_encoder;
pub mod disco_server;
pub mod discovery;
pub mod driver_feed;
pub mod driver_link_io;
pub mod identity;
pub mod keystore;
pub mod mdns_io;
pub mod server;
pub mod service;
pub mod steamvr_launch;
pub mod virtual_mic;

use std::process::ExitCode;

use clap::Parser;

/// Process entry point, kept out of `main.rs` so it stays testable.
pub fn main_entry() -> ExitCode {
    let cli = match cli::Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            return ExitCode::from(if e.use_stderr() {
                commands::EXIT_USAGE
            } else {
                0
            });
        }
    };
    init_logging(cli.log_level);
    let stdout = std::io::stdout();
    let mut out = console::Detached::new(stdout);
    // Not locked: background threads print to stderr while a command runs.
    commands::run(&cli.command, &mut out, &mut std::io::stderr())
}

/// Logs go to stderr only; nothing is written to disk. The default level is
/// `warn`; `RUST_LOG`-style filters are intentionally not honored so a stray
/// environment variable cannot enable verbose output unnoticed.
fn init_logging(level: cli::LogLevel) {
    let _ = tracing_subscriber::fmt()
        .with_max_level(level.as_tracing())
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();
}
