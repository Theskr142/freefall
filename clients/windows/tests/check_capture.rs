//! These cases must return before a brain connection or a capture session.
use std::process::Command;

fn client(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_freefall-windows"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn capture_check_is_a_standalone_command() {
    for args in [
        &["--fake", "--check-capture"][..],
        &["--check-capture", "--text", "hello"],
        &["--text", "hello", "--check-capture"],
        &["--check-capture", "--yes"],
    ] {
        let out = client(args);
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("use --check-capture on its own"));
    }
}

#[test]
fn help_describes_the_local_check() {
    let out = client(&["--help"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("--check-capture"));
}

#[cfg(windows)]
#[test]
fn standalone_check_reports_local_support_or_a_local_error() {
    // A headless runner may lack capture support. Neither path needs a brain.
    let out = client(&["--check-capture"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    match out.status.code() {
        Some(0) => {
            assert!(
                stdout.contains("Windows.Graphics.Capture") && stdout.contains("No frame"),
                "{stdout}"
            );
            assert!(stderr.is_empty(), "{stderr}");
        }
        Some(1) => {
            assert!(stdout.is_empty());
            assert!(
                stderr.starts_with("error: capture:") || stderr.starts_with("error: COM:"),
                "{stderr}"
            );
        }
        code => panic!("unexpected exit {code:?}: {stderr}"),
    }
}

#[cfg(not(windows))]
#[test]
fn the_check_needs_windows() {
    let out = client(&["--check-capture"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("requires Windows"));
}
