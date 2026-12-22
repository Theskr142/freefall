//! Freefall client for Windows.
//!
//! The session, protocol, safety and privacy rules come from
//! `freefall-client-core`. This crate adds the Windows backends:
//!
//! - capture: Windows.Graphics.Capture. Full screen (the default): one
//!   monitor item. Private mode (opt-in): one item per top-level window of
//!   the bound process (pid plus creation time), composited on black; no
//!   window, no frame ([`frame`], [`winlist`], `win::capture`).
//! - accessibility: UI Automation, one cache request on the target's own
//!   windows; password fields are never read ([`uia`], `win::ax`).
//! - input: UIA patterns (Invoke, Toggle, Select, Value, SetFocus) for
//!   element lines and posted window messages for raw lines in background
//!   mode, never moving the pointer ([`background`]); SendInput tagged with
//!   EVENT_TAG only in drive mode, refused while a modifier is held ([`keys`]).
//! - user monitor: low-level keyboard and mouse hooks; Esc twice stops
//!   everything, user input takes over ([`hooks`], `win::monitor`).
//!
//! Everything that decides something is OS-neutral and tested on any OS.
//! The `win` module only calls the Windows APIs and is compiled on Windows
//! (checked from a Mac with `make check-windows`).

pub mod apps;
pub mod background;
pub mod brain;
pub mod follow_up;
pub mod frame;
pub mod hooks;
pub mod keys;
pub mod open_app;
pub mod question;
pub mod runs;
pub mod starts;
pub mod tray;
pub mod uia;
pub mod winlist;

#[cfg(windows)]
pub mod win;

use freefall_client_core::consent::Gate;
use freefall_client_core::fakes;
use freefall_client_core::runner::{self, Args, FAKE_TARGET, RunHooks};

pub const CLIENT_NAME: &str = concat!(
    "freefall-windows/",
    env!("CARGO_PKG_VERSION_MAJOR"),
    ".",
    env!("CARGO_PKG_VERSION_MINOR")
);

/// Shown before the first frame: what is shared, with whom, and how to stop.
pub fn disclosure(a: &Args) -> String {
    let what = match &a.private {
        Some(name) => format!("only the windows of {name} (Private mode)"),
        None => "your full screen (display 1)".into(),
    };
    let what = if a.live {
        format!("{what} and your microphone (Live)")
    } else if a.voice == Some(freefall_client_core::runner::Voice::Mic) {
        format!("{what} and your microphone until you press Enter")
    } else {
        what
    };
    let what = if a.ask_aloud {
        format!("{what}, and your microphone while it waits for your answer to a question,")
    } else {
        what
    };
    format!(
        "Freefall is sharing {what} with the brain at {} until this run ends. \
         Windows draws a yellow border around what is shared. Press Esc twice to stop everything. \
         Esc twice may not reach Freefall while a window running as administrator has focus; \
         click another window first, or close this terminal to stop.",
        a.brain
    )
}

/// Client-only operations. Each runs on its own and never starts the brain;
/// as an option value each name is plain text.
const CHECK_CAPTURE: &str = "--check-capture";
const LIST_APPS: &str = "--list-apps";

fn parse_command(args: &[String]) -> Result<Option<Args>, String> {
    runner::parse_with_locals(args, &[CHECK_CAPTURE, LIST_APPS])
}

#[test]
fn check_capture_is_only_special_in_option_position() {
    let parse = |args: &[&str]| parse_command(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(parse(&["--check-capture"]), Ok(None));
    let request = parse(&["--text", "--check-capture"]).unwrap().unwrap();
    assert_eq!(request.text.as_deref(), Some("--check-capture"));
    let private = parse(&["--private", "--check-capture", "--fake"]).unwrap().unwrap();
    assert_eq!(private.private.as_deref(), Some("--check-capture"));
    assert_eq!(
        parse(&["--text", "--check-capture", "--help"]).unwrap_err(),
        runner::USAGE
    );
    for args in [["--fake", "--check-capture"], ["--check-capture", "--fake"]] {
        assert_eq!(parse(&args).unwrap_err(), "use --check-capture on its own");
    }
}

#[test]
fn list_apps_is_only_special_in_option_position() {
    let parse = |args: &[&str]| parse_command(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(parse(&["--list-apps"]), Ok(None));
    let request = parse(&["--text", "--list-apps"]).unwrap().unwrap();
    assert_eq!(request.text.as_deref(), Some("--list-apps"));
    let private = parse(&["--private", "--list-apps", "--fake"]).unwrap().unwrap();
    assert_eq!(private.private.as_deref(), Some("--list-apps"));
    assert_eq!(parse(&["--text", "--list-apps", "--help"]).unwrap_err(), runner::USAGE);
    for args in [["--fake", "--list-apps"], ["--list-apps", "--fake"]] {
        assert_eq!(parse(&args).unwrap_err(), "use --list-apps on its own");
    }
}

#[test]
fn each_local_operation_is_plain_text_for_the_other() {
    let parse = |args: &[&str]| parse_command(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    let request = parse(&["--text", "--list-apps", "--private", "--check-capture"])
        .unwrap()
        .unwrap();
    assert_eq!(request.text.as_deref(), Some("--list-apps"));
    assert_eq!(request.private.as_deref(), Some("--check-capture"));
    assert_eq!(
        parse(&["--check-capture", "--list-apps"]).unwrap_err(),
        "use --check-capture on its own"
    );
    assert_eq!(
        parse(&["--list-apps", "--check-capture"]).unwrap_err(),
        "use --list-apps on its own"
    );
}

/// Runs the client-only operation `args` names. A name without its own arm
/// here is refused, never run as another operation.
fn run_local(args: &[String]) -> i32 {
    match args {
        [arg] if arg == CHECK_CAPTURE => runner::exit_code(check_capture()),
        [arg] if arg == LIST_APPS => runner::exit_code(list_apps()),
        _ => {
            eprintln!("unknown local operation");
            2
        }
    }
}

#[test]
fn a_local_name_without_its_own_arm_exits_2() {
    assert_eq!(run_local(&["--third-local".to_string()]), 2);
}

/// The binary: `--fake` runs the fake backends on any OS; otherwise the real
/// Windows backends (Windows only).
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // One app from the Start menu: no brain, no capture session, no input hooks.
    if args.first().is_some_and(|a| a == open_app::OPEN) {
        let [_, name] = &args[..] else {
            eprintln!("--open takes the name of one app, on its own. Put a name with a space in quotes.");
            return 2;
        };
        return runner::exit_code(open(name));
    }
    if args == ["--version"] {
        println!("freefall-windows {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    // A local check or query only. Never start the brain, a capture
    // session, or input hooks.
    let a = match parse_command(&args) {
        Ok(None) => return run_local(&args),
        Ok(Some(a)) => a,
        Err(e) => {
            eprintln!("{e}");
            if e.ends_with(runner::USAGE) {
                eprintln!("       freefall-windows --check-capture    check support locally without taking a frame");
                eprintln!("       freefall-windows --list-apps    list local names for --private");
                eprintln!("       freefall-windows --open NAME    open one everyday app, after a yes");
            }
            return 2;
        }
    };
    let print = |line: String| println!("{line}");
    let result = if a.fake {
        // --fake never starts a brain: it is the Start menu entry's check
        // for one that already answers.
        let backends = fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0;
        runner::run_with_output(CLIENT_NAME, &a, backends, RunHooks::fake(), print).map_err(explain)
    } else {
        run_real(&a, print)
    };
    runner::exit_code(result)
}

#[cfg(windows)]
fn check_capture() -> Result<(), String> {
    win::init()?;
    win::capture::check_support()?;
    println!("Windows.Graphics.Capture reports support in this session. No frame was captured.");
    Ok(())
}

#[cfg(windows)]
fn list_apps() -> Result<(), String> {
    use std::io::Write;

    win::init()?;
    let names = winlist::private_app_names(
        &win::probe::raw_windows(),
        &win::probe::start_time,
        &win::probe::image_path,
    );
    if names.is_empty() {
        eprintln!("No apps found for --private. Open or restore an app window and try again.");
    }
    let mut out = std::io::stdout().lock();
    for name in names {
        writeln!(out, "{name}").map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn check_capture() -> Result<(), String> {
    Err("--check-capture requires Windows".into())
}

#[cfg(not(windows))]
fn list_apps() -> Result<(), String> {
    Err("--list-apps requires Windows".into())
}

#[cfg(windows)]
fn open(name: &str) -> Result<(), String> {
    win::init()?;
    let said = open_app::run(name, &open_app::added(), &win::apps::Real, ask_terminal)?;
    println!("{said}");
    Ok(())
}

/// The answer to `question` in the terminal; None when there is none.
#[cfg(windows)]
fn ask_terminal(question: &str) -> Option<bool> {
    use std::io::{BufRead, IsTerminal, Write};

    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return None;
    }
    eprint!("{question} Type y and press Enter to open it, or only press Enter to stop: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    matches!(stdin.lock().read_line(&mut line), Ok(n) if n > 0).then(|| open_app::is_yes(&line))
}

#[cfg(not(windows))]
fn open(_: &str) -> Result<(), String> {
    Err("--open requires Windows".into())
}

/// A real run, with the bundled brain started first when none listens
/// (public #1213), before anything is shared.
fn run_real(a: &Args, print: impl FnMut(String)) -> Result<(), String> {
    let exe = std::env::current_exe().unwrap_or_default();
    let ensured = brain::ensure(&a.brain, &exe, brain::START_WAIT)?;
    let mut started = ensured.started;
    if let Some(b) = &started {
        for note in b.notes() {
            eprintln!("brain: {note}");
        }
    }
    // The brain may listen on the next free port (another program held the asked one).
    let a = &Args {
        brain: ensured.url,
        ..a.clone()
    };
    let owner_token = ensured.owner_token;
    // A run without --text only checks the connection: no capture backend,
    // no input hooks; the fake ones stand in and no frame is sent. It still
    // proves the token of the brain this run started.
    let result = if a.text.is_none() && a.voice.is_none() && !a.live {
        let backends = fakes::backends(None).0;
        let hooks = RunHooks {
            owner_token,
            ..RunHooks::fake()
        };
        runner::run_with_output(CLIENT_NAME, a, backends, hooks, print)
    } else {
        real(a, owner_token, print)
    };
    match &mut started {
        // The brain this run started: if it died, its own output says why.
        Some(b) => result.map_err(|e| match b.exited() {
            Some(why) => format!("{e}\n{why}"),
            None => e,
        }),
        None => result.map_err(explain),
    }
}

/// "cannot reach the brain" and a handshake without an answer do not say what
/// to do: add it. Only for a brain this run did not start.
pub fn explain(error: String) -> String {
    if error.starts_with("cannot reach the brain:") {
        format!("{error}\n{}", brain::START_HINT)
    } else if error.starts_with("handshake failed:") && error.ends_with("timed out") {
        format!("{error}\n{}", brain::NO_ANSWER_HINT)
    } else {
        error
    }
}

#[cfg(windows)]
fn real(a: &Args, owner_token: Option<String>, output: impl FnMut(String)) -> Result<(), String> {
    win::init()?;
    let target = a.private.as_deref().map(win::find_target).transpose()?;
    let backends = win::backends(target, a.mode == freefall_client_core::protocol::Mode::Background)?;
    let monitor = win::monitor::Monitor::start()?;
    let live = a.live;
    let hooks = RunHooks {
        // Unused without --private (full screen binds nothing).
        target: target.unwrap_or(FAKE_TARGET),
        // The session owns the monitor; the hooks come off when it ends.
        user_events: Box::new(move || monitor.drain()),
        // What is shared, printed once the user said yes.
        consent: Some(Gate::terminal(a.yes).sharing(disclosure(a))),
        owner_token,
        // Opened by the runner after consent, and only for --voice and --live.
        mic: Some(Box::new(move || win::audio::open_mic(live))),
        // The Live model's voice, only with --live --speak.
        speaker: if a.live && a.speak {
            Some(win::audio::open_speaker()?)
        } else {
            None
        },
        control: None,
        // No launcher: Drive is refused in this build, and an `open` line
        // opens nothing there.
        opener: None,
        // Guide opens one app from the Start menu after a yes.
        guide_apps: (a.mode == freefall_client_core::protocol::Mode::Guide)
            .then(win::apps::for_guide)
            .flatten(),
        // The voice is made at the first question, the microphone opens after it.
        answers: a.ask_aloud.then(|| {
            let voice = Box::new(win::speak::Voice::default());
            // An answer with words missing is no answer: no second microphone takes over.
            let mic = || win::audio::open_mic(false);
            freefall_client_core::spoken::Answers::new(voice, Box::new(mic))
        }),
    };
    runner::run_with_output(CLIENT_NAME, a, backends, hooks, output)
}

#[cfg(not(windows))]
fn real(a: &Args, owner_token: Option<String>, _: impl FnMut(String)) -> Result<(), String> {
    let _ = RunHooks {
        target: FAKE_TARGET,
        user_events: Box::new(Vec::new),
        consent: Some(Gate::terminal(a.yes)),
        owner_token,
        ..RunHooks::fake()
    };
    Err("the real Windows backends run on Windows only; use --fake here".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_name_reports_the_package_release() {
        let release = CLIENT_NAME.strip_prefix("freefall-windows/").unwrap();
        assert!(release.split('.').eq(env!("CARGO_PKG_VERSION").split('.').take(2)));
    }

    #[test]
    fn the_disclosure_names_what_is_shared() {
        let full = runner::parse_args(&["--fake".to_string()]).unwrap();
        assert!(disclosure(&full).contains("full screen"));
        assert!(disclosure(&full).contains("Esc twice"));
        assert!(
            disclosure(&full).contains("running as administrator has focus"),
            "the hooks' known gap is said"
        );
        let private = runner::parse_args(&["--private".to_string(), "notepad".to_string()]).unwrap();
        assert!(disclosure(&private).contains("only the windows of notepad"));
        let talk = runner::parse_args(&["--voice".to_string()]).unwrap();
        assert!(disclosure(&talk).contains("your microphone until you press Enter"));
        let live = runner::parse_args(&["--live".to_string()]).unwrap();
        assert!(disclosure(&live).contains("your microphone (Live)"));
        assert!(!disclosure(&talk).contains("your answer"));
        let asks = [
            "--tray-asks",
            "--mode",
            "background",
            "--private",
            "notepad",
            "--text",
            "hi",
        ]
        .map(String::from);
        assert!(disclosure(&runner::parse_args(&asks).unwrap()).contains("while it waits for your answer"));
    }

    #[test]
    fn a_refused_brain_says_how_to_start_one() {
        let refused = "cannot reach the brain: connection refused (os error 10061)".to_string();
        let explained = explain(refused.clone());
        assert!(explained.starts_with(&refused));
        assert!(explained.contains("freefall-brain.cmd"), "{explained}");
        assert!(explained.contains("freefall serve"), "{explained}");
        assert!(explained.contains("--host ::1 --port"), "{explained}");
        let other = "handshake failed: bad response".to_string();
        assert_eq!(explain(other.clone()), other);
    }

    #[test]
    fn a_brain_that_does_not_answer_is_named_as_such() {
        let silent = "handshake failed: IO error: timed out".to_string();
        assert_eq!(explain(silent.clone()), format!("{silent}\n{}", brain::NO_ANSWER_HINT));
    }

    #[test]
    fn real_backends_say_where_they_run() {
        #[cfg(not(windows))]
        assert!(
            real(&runner::parse_args(&[]).unwrap(), None, |_| {})
                .unwrap_err()
                .contains("Windows only")
        );
    }
}
