//! Black-box tests of the built `openlink` binary.

use std::process::Command;

fn openlink(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_openlink"))
        .args(args)
        .env_remove("OPENLINK_LOG")
        .output()
        .expect("spawn openlink")
}

#[test]
fn version_and_help_succeed() {
    for flag in ["--version", "--help"] {
        let o = openlink(&[flag]);
        assert!(o.status.success(), "{flag}");
        assert!(String::from_utf8_lossy(&o.stdout).contains("openlink"));
    }
}

#[test]
fn unknown_command_is_a_usage_error() {
    let o = openlink(&["frobnicate"]);
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn bad_log_level_is_a_usage_error() {
    assert_eq!(
        openlink(&["--log-level", "loud", "status"]).status.code(),
        Some(2)
    );
}

#[test]
fn unimplemented_command_is_honest() {
    let o = openlink(&["devices"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(o.stdout.is_empty());
}

#[test]
fn unrecognized_store_choice_fails_clearly() {
    let o = Command::new(env!("CARGO_BIN_EXE_openlink"))
        .arg("status")
        .env("OPENLINK_STORE", "bogus")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(5));
    assert!(o.stdout.is_empty());
    assert!(String::from_utf8_lossy(&o.stderr).contains("not recognized"));
}

#[test]
fn inspect_frames_end_to_end() {
    let o = openlink(&["inspect-frames", "10 0a 01 00 11223344"]);
    assert!(o.status.success());
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("payload_bytes=4") && !out.contains("1122"));
}
