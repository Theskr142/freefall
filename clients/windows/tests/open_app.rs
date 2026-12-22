#![cfg(windows)]

use std::process::{Command, Stdio};

/// `--open` as a user runs it. Neither line gets as far as a question.
#[test]
fn the_open_option_takes_one_everyday_app() {
    for (args, code, says) in [
        (&["--open"][..], 2, "takes the name of one app"),
        (&["--open", "Calculator", "now"], 2, "takes the name of one app"),
        (&["--open", "cmd"], 1, "does not open"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_freefall-windows"))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {said}");
        assert!(said.contains(says), "{args:?}: {said}");
    }
}
