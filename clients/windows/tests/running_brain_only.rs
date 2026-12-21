//! A client the tray starts never starts a brain of its own: that one would
//! not have the planner the user chose. With the tray's brain gone the run
//! ends before any screen, microphone or connection. Loopback only.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Install(PathBuf);

impl Install {
    /// The client in an install's layout. This client, copied, stands in for
    /// the bundled Python: it starts, and refuses the brain's arguments.
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("freefall-running-only-{name}-{}", std::process::id()));
        let client = Path::new(env!("CARGO_BIN_EXE_freefall-windows"));
        for (dir, file) in [
            (root.join("bin"), "freefall-windows.exe"),
            (root.join("brain").join("python"), "python.exe"),
        ] {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::copy(client, dir.join(file)).unwrap();
        }
        Install(root)
    }

    /// A real run's error output, with the launcher's `env`.
    fn run(&self, url: &str, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String) {
        let mut cmd = Command::new(self.0.join("bin").join("freefall-windows.exe"));
        cmd.args(["--brain", url]).args(args);
        for name in [
            "FREEFALL_OWNER_TOKEN",
            "FREEFALL_OWNER_BRAIN",
            "FREEFALL_RUNNING_BRAIN_ONLY",
        ] {
            cmd.env_remove(name);
        }
        let output = cmd.envs(env.iter().copied()).output().unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An address nothing listens at.
fn gone() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("ws://{}/v1/session", listener.local_addr().unwrap())
}

const TASK: [&str; 5] = ["--text", "synthetic", "--yes", "--seconds", "5"];

#[test]
fn with_the_trays_brain_gone_neither_the_check_nor_a_task_starts_one() {
    let install = Install::new("gone");
    let token = "a".repeat(64);
    for args in [&[][..], &TASK[..]] {
        let url = gone();
        let env = [
            ("FREEFALL_OWNER_TOKEN", token.as_str()),
            ("FREEFALL_OWNER_BRAIN", url.as_str()),
            ("FREEFALL_RUNNING_BRAIN_ONLY", "1"),
        ];
        let (code, error) = install.run(&url, args, &env);
        assert_eq!(code, Some(1), "{error}");
        assert!(error.contains("no longer runs"), "{error}");
        assert!(error.contains("nothing was shared"), "{error}");
        assert!(!error.contains("Starting the bundled brain"), "{error}");
        assert!(!error.contains("Freefall is sharing"), "{error}");
    }
}

/// The control: the same client in the same install, started by hand or by
/// the Start menu entry, still starts the bundled brain.
#[test]
fn without_the_trays_word_the_bundled_brain_is_started() {
    let install = Install::new("control");
    let (code, error) = install.run(&gone(), &[], &[]);
    assert_eq!(code, Some(1), "{error}");
    assert!(error.contains("Starting the bundled brain"), "{error}");
    assert!(error.contains("the brain exited (exit code 2)"), "{error}");
}

#[test]
fn a_token_for_another_address_is_refused_without_a_connection() {
    let install = Install::new("token");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let token = "a".repeat(64);
    let env = [
        ("FREEFALL_OWNER_TOKEN", token.as_str()),
        ("FREEFALL_OWNER_BRAIN", "ws://127.0.0.1:1/v1/session"),
        ("FREEFALL_RUNNING_BRAIN_ONLY", "1"),
    ];
    let (code, error) = install.run(&url, &TASK, &env);
    assert_eq!(code, Some(1), "{error}");
    assert!(error.contains("is not for the brain at"), "{error}");
    assert!(listener.accept().is_err(), "nothing connected");
}
