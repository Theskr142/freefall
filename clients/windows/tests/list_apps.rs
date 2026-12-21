//! Argument handling only. No app enumeration or connections in these tests.
use std::process::Command;

#[test]
fn list_apps_is_a_standalone_query() {
    for args in [
        &["--fake", "--list-apps"][..],
        &["--list-apps", "--private", "notepad"],
        &["--list-apps", "--text", "hello"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_freefall-windows"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("use --list-apps on its own"));
    }
}
