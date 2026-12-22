//! `open` in Guide mode against a scripted brain in memory. The user's
//! computer is a fake too: it records what was asked and what opened.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use freefall_client_core::fakes;
use freefall_client_core::guide_apps::{GuideApps, NotOpened};
use freefall_client_core::lines::{self, Line};
use freefall_client_core::privacy::{CaptureScope, TargetBinding};
use freefall_client_core::protocol::*;
use freefall_client_core::safety::{UserEvent, UserEventKind};
use freefall_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use freefall_client_core::{Client, ClientConfig};
use serde_json::{Value, json};

const T: Duration = Duration::from_millis(200);

/// What the user answers, and what happened.
#[derive(Default)]
struct Computer {
    answer: Option<Result<(), NotOpened>>,
    asked: Vec<String>,
    opened: Vec<String>,
    called_off: usize,
}

#[derive(Clone, Default)]
struct Fake(Rc<RefCell<Computer>>);

impl GuideApps for Fake {
    fn begin(&mut self, name: &str) {
        self.0.borrow_mut().asked.push(name.into());
    }
    fn poll(&mut self) -> Option<Result<(), (NotOpened, String)>> {
        let mut c = self.0.borrow_mut();
        let answer = c.answer.take()?;
        if answer.is_ok() {
            let name = c.asked.last().unwrap().clone();
            c.opened.push(name);
        }
        Some(answer.map_err(|why| (why, r"C:\Users\someone\.freefall".into())))
    }
    fn call_off(&mut self) -> bool {
        let mut c = self.0.borrow_mut();
        c.answer = None;
        c.called_off += 1;
        true
    }
}

struct Brain(MemTransport);

impl Brain {
    fn say(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_b", "session": "s_1", "ts": 1.0, "data": data});
        self.0.send_text(env.to_string()).unwrap();
    }
    fn line(&mut self, id: &str, line: &str, mode: &str) {
        self.say(
            "computer.commands",
            json!({"cmds": [{"cmd_id": id, "line": line, "frame_seq": 1, "mode": mode}]}),
        );
    }
    /// Everything the client sent since the last call.
    fn heard(&mut self) -> Vec<(String, Value)> {
        let mut all = Vec::new();
        while let Some(Incoming::Text(t)) = self.0.recv(Duration::from_millis(5)).unwrap() {
            let v: Value = serde_json::from_str(&t).unwrap();
            all.push((v["type"].as_str().unwrap().to_string(), v["data"].clone()));
        }
        all
    }
    fn results(&mut self) -> Vec<Value> {
        let sent = self
            .heard()
            .into_iter()
            .filter(|(k, _)| k == "computer.command.results");
        sent.flat_map(|(_, d)| d["results"].as_array().unwrap().clone())
            .collect()
    }
}

fn session(mode: Mode, private: bool, can: bool) -> (Client<MemTransport>, Brain, Fake, Vec<String>) {
    let app = TargetBinding {
        pid: 4242,
        start_time: 1,
    };
    let (client_end, brain_end) = mem_pair();
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.mode = mode;
    if private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: app,
            name: "FixtureApp".into(),
        };
    }
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.3"}));
    let mut c = Client::new(cfg, client_end, fakes::backends(private.then_some(app)).0);
    let fake = Fake::default();
    if can {
        c.set_guide_apps(Box::new(fake.clone()));
    }
    c.start(Duration::from_secs(1)).unwrap();
    let (_, create) = brain.heard().remove(0);
    let capabilities = serde_json::from_value(create["capabilities"].clone()).unwrap();
    (c, brain, fake, capabilities)
}

/// The question is on screen and the answer has not come.
fn asked(line: &str) -> (Client<MemTransport>, Brain, Fake) {
    let (mut c, mut brain, fake, _) = session(Mode::Guide, false, true);
    brain.line("c1", line, "guide");
    c.pump(T).unwrap();
    c.pump(T).unwrap();
    assert!(brain.results().is_empty(), "answered before the user did");
    (c, brain, fake)
}

#[test]
fn a_yes_opens_the_app_once() {
    let (mut c, mut brain, fake) = asked(r#"open "Calculator""#);
    assert_eq!(fake.0.borrow().asked, ["Calculator"]);
    assert!(fake.0.borrow().opened.is_empty(), "opened before the answer");
    fake.0.borrow_mut().answer = Some(Ok(()));
    c.pump(T).unwrap();
    let r = brain.results();
    assert_eq!(
        (&r[0]["ok"], &r[0]["observed"]),
        (&json!(true), &json!({"open": "app"}))
    );
    assert_eq!(fake.0.borrow().opened, ["Calculator"]);

    // The same app or another one: no second question in this run.
    fake.0.borrow_mut().answer = Some(Ok(()));
    for name in ["Calculator", "Notepad"] {
        brain.line("c2", &format!("open {name:?}"), "guide");
        c.pump(T).unwrap();
        assert!(
            brain.results()[0]["error"]
                .as_str()
                .unwrap()
                .starts_with("open_refused")
        );
    }
    assert_eq!(fake.0.borrow().asked, ["Calculator"]);
    assert_eq!(fake.0.borrow().opened, ["Calculator"]);
}

#[test]
fn a_no_is_final_and_says_nothing_about_this_computer() {
    for (why, code) in [
        (NotOpened::Declined, "open_declined"),
        (NotOpened::NotFound, "open_not_found"),
        (NotOpened::Refused, "open_refused"),
        (NotOpened::Failed, "bad_command"),
    ] {
        let (mut c, mut brain, fake) = asked(r#"open "Calculator""#);
        fake.0.borrow_mut().answer = Some(Err(why));
        c.pump(T).unwrap();
        let error = brain.results()[0]["error"].as_str().unwrap().to_string();
        assert!(error.starts_with(code) && !error.contains("Users"), "{error}");
        assert!(c.log.iter().any(|l| l.contains("Users")), "the note stays here");
        fake.0.borrow_mut().answer = Some(Ok(()));
        brain.line("c2", r#"open "Calculator""#, "guide");
        c.pump(T).unwrap();
        assert_eq!(brain.results().len(), 1);
        assert!(fake.0.borrow().opened.is_empty() && fake.0.borrow().asked.len() == 1);
    }
}

#[test]
fn a_stop_during_the_question_takes_it_away() {
    // Esc twice on this computer.
    let (mut c, mut brain, fake) = asked(r#"open "Calculator""#);
    for t in [1.0, 1.2] {
        let kind = UserEventKind::KeyDown { escape: true };
        c.on_user_event(UserEvent { kind, tag: 0, t }).unwrap();
    }
    assert!(c.stopped());
    fake.0.borrow_mut().answer = Some(Ok(())); // a late yes
    c.pump(T).unwrap();
    brain.line("c2", r#"open "Calculator""#, "guide");
    c.pump(T).unwrap();
    assert!(brain.results().iter().all(|r| r["ok"] == json!(false)));
    assert!(fake.0.borrow().called_off == 1 && fake.0.borrow().opened.is_empty());

    // The brain's stop, and the end of the task.
    for label in ["Paused", "Listening"] {
        let (mut c, mut brain, fake) = asked(r#"open "Calculator""#);
        brain.say("computer.label.updated", json!({ "label": label }));
        c.pump(T).unwrap();
        fake.0.borrow_mut().answer = Some(Ok(()));
        c.pump(T).unwrap();
        assert!(fake.0.borrow().called_off == 1 && fake.0.borrow().opened.is_empty());
    }

    // The session ends.
    let (c, _brain, fake) = asked(r#"open "Calculator""#);
    drop(c);
    assert_eq!(fake.0.borrow().called_off, 1);
}

#[test]
fn the_session_goes_on_while_the_user_thinks() {
    let (mut c, mut brain, fake) = asked(r#"open "Calculator""#);
    assert!(c.capture_once().unwrap(), "frames go on");
    brain.line("c2", "wait 1", "guide");
    c.pump(T).unwrap();
    fake.0.borrow_mut().answer = Some(Ok(()));
    let mut done = Vec::new();
    for _ in 0..4 {
        c.pump(T).unwrap();
        done.extend(brain.results());
    }
    let ids: Vec<&str> = done.iter().map(|r| r["cmd_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["c1", "c2"], "in order");
}

#[test]
fn only_a_full_screen_guide_session_says_it_can() {
    let has = |mode, private, can| session(mode, private, can).3.contains(&CAP_APP_OPEN.to_string());
    assert!(has(Mode::Guide, false, true));
    assert!(!has(Mode::Guide, false, false), "no opener");
    assert!(!has(Mode::Guide, true, true), "one app is shared");
    for mode in [Mode::DryRun, Mode::Background, Mode::Drive] {
        assert!(!has(mode, false, true), "{mode:?}");
    }
}

/// Whatever the brain sends: nothing but an `open` line in a Guide session
/// that said it can gets as far as a question.
#[test]
fn everything_else_is_refused_without_a_question() {
    const ACTING: [&str; 18] = [
        "move 1 1",
        "click 1 1",
        "double 1 1",
        "drag 1 1 2 2",
        "scroll 1 1 0 10",
        r#"type "Calculator""#,
        "press return",
        "press cmd",
        "hold shift",
        "hold mouse",
        "release shift",
        "release mouse",
        "release all",
        "press #1",
        r#"type #1 "x""#,
        "focus #1",
        "copy 1 1 5 5",
        "launch Calculator",
    ];
    for line in ACTING {
        assert!(!matches!(lines::parse(line), Ok(Line::Open { .. })), "{line}");
        let (mut c, mut brain, fake, _) = session(Mode::Guide, false, true);
        brain.line("c1", line, "guide");
        c.pump(T).unwrap();
        assert_eq!(brain.results()[0]["ok"], json!(false), "{line}");
        assert!(fake.0.borrow().asked.is_empty(), "{line}");
    }
    let open = r#"open "Calculator""#;
    for (mode, sent, private, can) in [
        (Mode::Guide, "guide", false, false),
        (Mode::Guide, "guide", true, true),
        (Mode::Guide, "background", false, true),
        (Mode::Guide, "drive", false, true),
        (Mode::Background, "background", true, true),
        (Mode::Background, "guide", true, true),
        (Mode::Drive, "drive", false, true),
    ] {
        let (mut c, mut brain, fake, _) = session(mode, private, can);
        fake.0.borrow_mut().answer = Some(Ok(()));
        brain.line("c1", open, sent);
        c.pump(T).unwrap();
        assert_eq!(brain.results()[0]["ok"], json!(false), "{mode:?} {sent}");
        assert!(fake.0.borrow().asked.is_empty() && fake.0.borrow().opened.is_empty());
    }
}
