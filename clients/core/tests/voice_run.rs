//! A spoken or Live run on the fakes, against a loopback brain: talking and
//! the wait for Live do not use up `--seconds`, the run still ends on time,
//! and audio that cannot work is refused before anything is sent.
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use freefall_client_core::backend::Backends;
use freefall_client_core::media::{self, MediaKind};
use freefall_client_core::protocol::{encode, ev};
use freefall_client_core::runner::{
    FAKE_TARGET, LIVE_LISTENING, RunHooks, TALK_LISTENING, parse_args, run_with_output,
};
use freefall_client_core::safety::{UserEvent, UserEventKind};
use freefall_client_core::{fakes, voice};
use serde_json::json;
use tungstenite::Message;

const LIMIT: Duration = Duration::from_secs(10);

/// A silent 24 kHz mono 16-bit WAV of `millis` milliseconds.
fn silent_wav(name: &str, millis: u32) -> PathBuf {
    let data = vec![0u8; (24 * millis * 2) as usize];
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + data.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(24_000u32.to_le_bytes());
    wav.extend(48_000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend((data.len() as u32).to_le_bytes());
    wav.extend(data);
    let path = std::env::temp_dir().join(format!("freefall-{name}-{}.wav", std::process::id()));
    std::fs::write(&path, wav).unwrap();
    path
}

/// What the loopback brain saw, sent as it happens.
#[derive(Debug, PartialEq)]
enum Seen {
    Connected,
    AudioEnd,
    Audio(Duration),
    Frame,
    /// The next picture after a click in Live, and how long it took.
    Shown(Duration),
    LiveStop,
}

/// A loopback brain. It finishes a spoken task 300 ms after the audio ends
/// if `finishes`. It turns Live on 1.2 s after it is asked, and says hello.
/// The provider "clicks" clicks once, on the first picture.
fn brain(finishes: bool) -> (String, Receiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let (seen, log) = channel();
    // Not joined: a run refused before it connects leaves it waiting.
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        seen.send(Seen::Connected).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        ws.read().unwrap();
        let say = |ws: &mut tungstenite::WebSocket<_>, kind: &str, data: serde_json::Value| {
            let _ = ws.send(Message::text(encode(kind, Some("s"), 1., 1, &data)));
        };
        say(
            &mut ws,
            ev::SESSION_CREATED,
            json!({"session": "s", "brain": "fixture"}),
        );
        let (mut clicks, mut clicked) = (false, None::<Instant>);
        while let Ok(message) = ws.read() {
            match message {
                Message::Binary(b) => {
                    let (kind, _, seq, payload) = media::decode(&b).unwrap();
                    if kind == MediaKind::ScreenFrame {
                        if let Some(t) = clicked.take() {
                            let _ = seen.send(Seen::Shown(t.elapsed()));
                        }
                        if std::mem::take(&mut clicks) {
                            let click = json!({"cmd_id": "c", "line": "click 44 44", "frame_seq": seq});
                            say(&mut ws, ev::COMMANDS, json!({"cmds": [click]}));
                        }
                    }
                    let what = if kind == MediaKind::AudioIn {
                        Seen::Audio(Duration::from_secs_f64(payload.len() as f64 / 2. / voice::RATE as f64))
                    } else {
                        Seen::Frame
                    };
                    let _ = seen.send(what);
                }
                Message::Text(t) if t.contains(ev::INPUT_AUDIO_END) => {
                    let _ = seen.send(Seen::AudioEnd);
                    if finishes {
                        let active = json!({"task_id": "t", "state": "active", "title": "fixture"});
                        say(&mut ws, ev::TASK_UPDATED, active);
                        std::thread::sleep(Duration::from_millis(300));
                        let done = json!({"task_id": "t", "state": "done", "title": "fixture"});
                        say(&mut ws, ev::TASK_UPDATED, done);
                    }
                }
                Message::Text(t) if t.contains(ev::COMMAND_RESULTS) => clicked = Some(Instant::now()),
                Message::Text(t) if t.contains(ev::LIVE_START) => {
                    clicks = t.contains("clicks");
                    std::thread::sleep(Duration::from_millis(1200));
                    say(&mut ws, ev::LIVE_STATE, json!({"on": true}));
                    say(&mut ws, ev::SAY, json!({"text": "hello"}));
                }
                Message::Text(t) if t.contains(ev::LIVE_STOP) => {
                    let _ = seen.send(Seen::LiveStop);
                    say(&mut ws, ev::LIVE_STATE, json!({"on": false}));
                }
                _ => {}
            }
        }
    });
    (url, log)
}

struct Run {
    result: Result<(), String>,
    lines: Vec<String>,
    /// How many times the screen was captured.
    grabs: u32,
    seen: Vec<Seen>,
    took: Duration,
}

fn run(extra: &[&str], finishes: bool, hooks: RunHooks) -> Run {
    let (backends, handles) = fakes::backends(None);
    run_on(extra, finishes, hooks, backends, &handles)
}

fn run_on(extra: &[&str], finishes: bool, hooks: RunHooks, backends: Backends, handles: &fakes::FakeHandles) -> Run {
    let (url, log) = brain(finishes);
    let mut args = vec!["--fake".to_string(), "--brain".into(), url];
    args.extend(extra.iter().map(|s| s.to_string()));
    let args = parse_args(&args).unwrap();
    let mut lines = Vec::new();
    let start = Instant::now();
    let result = run_with_output("fixture", &args, backends, hooks, |l| lines.push(l));
    let took = start.elapsed();
    let grabs = *handles.grabs.borrow();
    let mut seen: Vec<Seen> = log.try_iter().collect();
    if seen.contains(&Seen::Connected) {
        // The connection is closed: the brain reads what is left and ends.
        seen.extend(log.iter());
    }
    Run {
        result,
        lines,
        grabs,
        seen,
        took,
    }
}

fn spoken(name: &str, millis: u32, seconds: &str, finishes: bool, hooks: RunHooks) -> Run {
    let wav = silent_wav(name, millis);
    let run = run(
        &["--voice-file", wav.to_str().unwrap(), "--seconds", seconds],
        finishes,
        hooks,
    );
    let _ = std::fs::remove_file(wav);
    run
}

#[test]
fn talking_longer_than_seconds_still_leaves_the_task_its_time() {
    // 1.5 s of talking, then a task that needs 0.3 s of its 1 s.
    let run = spoken("long-talk", 1500, "1", true, RunHooks::fake());
    assert_eq!(run.result, Ok(()), "{:?}", run.lines);
}

#[test]
fn a_spoken_task_with_time_to_spare_finishes() {
    let run = spoken("short-talk", 1500, "10", true, RunHooks::fake());
    assert_eq!(run.result, Ok(()), "{:?}", run.lines);
}

#[test]
fn a_spoken_task_that_never_ends_still_stops_after_seconds() {
    let run = spoken("no-answer", 1500, "1", false, RunHooks::fake());
    assert_eq!(run.result, Err("timed out before the task ended".into()));
    assert!(run.took >= Duration::from_millis(2400), "{:?}", run.took);
    assert!(run.took < Duration::from_secs(8), "{:?}", run.took);
    // The planner gets the screen as it is when the talking ends.
    let end = run.seen.iter().position(|s| *s == Seen::AudioEnd).unwrap();
    assert!(run.seen[end..].contains(&Seen::Frame), "{:?}", run.seen);
}

#[test]
fn escape_twice_cancels_while_talking() {
    let start = Instant::now();
    let mut pressed = false;
    let hooks = RunHooks {
        user_events: Box::new(move || {
            if pressed || start.elapsed() < Duration::from_millis(600) {
                return Vec::new();
            }
            pressed = true;
            let kind = UserEventKind::KeyDown { escape: true };
            [1.0, 1.4].map(|t| UserEvent { kind, tag: 0, t }).into()
        }),
        ..RunHooks::fake()
    };
    let run = spoken("escape", 6000, "5", true, hooks);
    assert_eq!(run.result, Ok(()), "{:?}", run.lines);
    assert!(
        run.lines.iter().any(|l| l.contains("nothing was transcribed")),
        "{:?}",
        run.lines
    );
    assert!(!run.seen.contains(&Seen::AudioEnd), "{:?}", run.seen);
    assert!(run.took < Duration::from_secs(5), "{:?}", run.took);
}

/// A microphone that gives 20 ms of sound `reads` times and then fails.
fn failing_mic(reads: u32) -> RunHooks {
    let mut left = reads;
    let source: voice::AudioSource = Box::new(move || {
        if left == 0 {
            return Err("microphone: unplugged.".into());
        }
        left -= 1;
        let samples = vec![1000; 480];
        Ok(voice::Chunk { samples, done: false })
    });
    let (_, nothing_typed) = channel();
    RunHooks {
        mic: Some(Box::new(move || Ok(source))),
        control: Some(voice::Control::from(nothing_typed)),
        ..RunHooks::fake()
    }
}

#[test]
fn a_microphone_that_fails_while_talking_starts_nothing_and_says_why() {
    let run = run(&["--voice", "--seconds", "2"], true, failing_mic(5));
    let error = run.result.unwrap_err();
    assert!(error.starts_with("microphone: unplugged."), "{error}");
    assert!(error.contains("nothing was started"), "{error}");
    assert!(run.seen.iter().any(|s| matches!(s, Seen::Audio(_))), "{:?}", run.seen);
    assert!(!run.seen.contains(&Seen::AudioEnd), "{:?}", run.seen);
}

/// A talk that gets `line` on its input after 200 ms.
fn talk_until(line: &str) -> Run {
    let (tx, rx) = channel();
    let (start, mut line) = (Instant::now(), Some(line.to_string()));
    let source: voice::AudioSource = Box::new(move || {
        if start.elapsed() >= Duration::from_millis(200)
            && let Some(line) = line.take()
        {
            tx.send(line).unwrap();
        }
        let samples = vec![1000; 480];
        Ok(voice::Chunk { samples, done: false })
    });
    let hooks = RunHooks {
        mic: Some(Box::new(move || Ok(source))),
        control: Some(voice::Control::from(rx)),
        ..RunHooks::fake()
    };
    run(&["--voice", "--seconds", "5"], true, hooks)
}

#[test]
fn a_talk_the_user_sends_starts_a_task() {
    let run = talk_until("");
    assert_eq!(run.result, Ok(()), "{:?}", run.lines);
    assert!(run.seen.contains(&Seen::AudioEnd), "{:?}", run.seen);
}

#[test]
fn a_talk_whose_launcher_went_away_starts_nothing_and_says_why() {
    let run = talk_until(voice::END);
    let error = run.result.unwrap_err();
    assert!(error.contains("nothing was started"), "{error}");
    assert!(!run.seen.contains(&Seen::AudioEnd), "{:?}", run.seen);
}

#[test]
fn listening_is_said_only_once_the_microphone_is_on() {
    for (mode, listening) in [("--voice", TALK_LISTENING), ("--live", LIVE_LISTENING)] {
        let on = run(&[mode, "--seconds", "2"], true, failing_mic(5));
        assert!(
            on.lines.iter().any(|l| l.starts_with(listening)),
            "{mode}: {:?}",
            on.lines
        );
        let mut hooks = failing_mic(5);
        hooks.mic = Some(Box::new(|| Err("microphone: no device.".into())));
        let off = run(&[mode, "--seconds", "2"], true, hooks);
        assert_eq!(off.result, Err("microphone: no device.".into()));
        assert!(
            !off.lines.iter().any(|l| l.contains("listening")),
            "{mode}: {:?}",
            off.lines
        );
    }
}

#[test]
fn a_talk_without_a_microphone_takes_no_screen() {
    let mut hooks = failing_mic(5);
    hooks.mic = Some(Box::new(|| Err("microphone: no device.".into())));
    let run = run(&["--voice", "--seconds", "2"], true, hooks);
    assert_eq!(run.grabs, 0);
    assert!(!run.seen.contains(&Seen::Frame), "{:?}", run.seen);
}

#[test]
fn a_microphone_that_fails_ends_live_and_says_why() {
    let run = run(&["--live", "--seconds", "20"], true, failing_mic(5));
    assert_eq!(run.result, Err("microphone: unplugged.".into()), "{:?}", run.lines);
    assert!(run.took < LIMIT, "{:?}", run.took);
}

#[test]
fn live_ends_when_the_shared_app_has_closed() {
    let wav = silent_wav("closed", 15_000);
    let file = wav.to_str().unwrap();
    let args = ["--live", "--voice-file", file, "--private", "app", "--seconds", "20"];
    for (crashed, told) in [
        (false, "The app you shared has closed."),
        (true, "The app you shared crashed, so the request may not be finished."),
    ] {
        let (backends, handles) = fakes::backends(Some(FAKE_TARGET));
        handles.crashed.set(crashed);
        let (start, alive) = (Instant::now(), handles.alive.clone());
        let hooks = RunHooks {
            // Live is on after 1.2 s; then the app goes away.
            user_events: Box::new(move || {
                if start.elapsed() > Duration::from_millis(2500) {
                    alive.borrow_mut().clear();
                }
                Vec::new()
            }),
            ..RunHooks::fake()
        };
        let run = run_on(&args, true, hooks, backends, &handles);
        assert_eq!(run.result, Ok(()), "{:?}", run.lines);
        let at = |line: &str| run.lines.iter().position(|l| l == line);
        assert!(at(told).is_some() && at(told) < at("live: off"), "{:?}", run.lines);
        assert!(run.seen.contains(&Seen::Frame), "{:?}", run.seen);
        assert!(run.seen.contains(&Seen::LiveStop), "{:?}", run.seen);
        assert!(run.took < LIMIT, "{:?}", run.took);
    }
    let _ = std::fs::remove_file(wav);
}

#[test]
fn a_click_in_live_is_seen_before_the_next_regular_picture() {
    let wav = silent_wav("seen", 10_000);
    let args = [
        "--live",
        "--live-provider",
        "clicks",
        "--voice-file",
        wav.to_str().unwrap(),
        "--mode",
        "background",
        "--private",
        "app",
        "--seconds",
        "3",
    ];
    let (backends, handles) = fakes::backends(Some(FAKE_TARGET));
    let run = run_on(&args, true, RunHooks::fake(), backends, &handles);
    let _ = std::fs::remove_file(wav);
    assert_eq!(run.result, Ok(()), "{:?}", run.lines);
    let shown = run.seen.iter().find_map(|s| match s {
        Seen::Shown(took) => Some(*took),
        _ => None,
    });
    // A repaint after the click, not the rest of the second.
    let in_time = Duration::from_millis(200)..Duration::from_millis(800);
    assert!(
        shown.is_some_and(|t| in_time.contains(&t)),
        "{shown:?}: {:?}",
        run.lines
    );
    // The regular pictures go on.
    let pictures = run.seen.iter().filter(|s| **s == Seen::Frame).count();
    assert!(pictures >= 3, "{:?}", run.seen);
}

#[test]
fn live_says_when_the_microphone_was_gone_for_a_moment() {
    // Another microphone took over after 700 ms, or the same one was only read late.
    for (lost, told) in [(true, 1), (false, 0)] {
        let (mut start, mut read) = (None, Duration::ZERO);
        let (gone, back) = (Duration::from_millis(500), Duration::from_millis(1200));
        let source: voice::AudioSource = Box::new(move || {
            let now = start.get_or_insert_with(Instant::now).elapsed();
            let away = (gone..back).contains(&now);
            let mut samples = Vec::new();
            if !away {
                let gap = lost && read < gone && now >= back;
                let sound = if gap { Duration::from_millis(20) } else { now - read };
                samples = vec![1000; (sound.as_millis() * 24) as usize];
                read = now;
            }
            Ok(voice::Chunk { samples, done: false })
        });
        let (_typing, typed) = channel();
        let hooks = RunHooks {
            mic: Some(Box::new(move || Ok(source))),
            control: Some(voice::Control::from(typed)),
            ..RunHooks::fake()
        };
        let run = run(&["--live", "--seconds", "3"], true, hooks);
        assert_eq!(run.result, Ok(()), "{:?}", run.lines);
        let lines = run.lines.iter().filter(|l| l.contains("microphone was gone")).count();
        assert_eq!(lines, told, "{:?}", run.lines);
    }
}

#[test]
fn a_live_message_is_shown_once() {
    let wav = silent_wav("say", 8000);
    let args = ["--live", "--voice-file", wav.to_str().unwrap(), "--seconds", "1"];
    let run = run(&args, true, RunHooks::fake());
    let _ = std::fs::remove_file(wav);
    let said = run.lines.iter().filter(|l| *l == "say: hello").count();
    assert_eq!(said, 1, "{:?}", run.lines);
}

#[test]
fn the_wait_for_live_does_not_use_up_its_time() {
    // Live is on after 1.2 s, then streams for its 1 s of an 8 s file.
    let wav = silent_wav("live", 8000);
    let args = ["--live", "--voice-file", wav.to_str().unwrap(), "--seconds", "1"];
    let run = run(&args, true, RunHooks::fake());
    let _ = std::fs::remove_file(wav);
    assert_eq!(run.result, Ok(()), "{:?}", run.lines);
    let audio: Duration = run
        .seen
        .iter()
        .map(|s| if let Seen::Audio(d) = s { *d } else { Duration::ZERO })
        .sum();
    assert!(audio >= Duration::from_millis(400), "{audio:?}");
    assert!(audio < Duration::from_secs(3), "{audio:?}");
    assert!(run.took < Duration::from_secs(7), "{:?}", run.took);
}

#[test]
fn audio_that_cannot_work_is_refused_before_connecting() {
    let missing = std::env::temp_dir().join("freefall-no-such-recording.wav");
    let missing = missing.to_str().unwrap();
    let long = silent_wav("too-long", 110_000);
    let long = long.to_str().unwrap();
    let no_mic = "this client has no microphone backend";
    for (args, why) in [
        (vec!["--voice-file", missing], "cannot read"),
        (vec!["--live", "--voice-file", missing], "cannot read"),
        (vec!["--voice-file", long], "is too long"),
        (vec!["--voice"], no_mic),
        (vec!["--live"], no_mic),
    ] {
        // RunHooks::fake() has no microphone.
        let run = run(&args, true, RunHooks::fake());
        let error = run.result.unwrap_err();
        assert!(error.contains(why), "{args:?}: {error}");
        assert_eq!(run.grabs, 0, "{args:?} captured the screen");
        assert!(!run.seen.contains(&Seen::Connected), "{args:?} connected");
    }
    let _ = std::fs::remove_file(long);
}
