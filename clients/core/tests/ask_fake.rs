//! A question to the person that does not block the session: the answer by
//! ID, the one command it covers and the second look before that command.
//! A scripted brain in memory and the fake OS backends: nothing on this
//! machine is captured or touched.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use freefall_client_core::ask::{CHANGED, FAILED, Kind, OVER, Outcome};
use freefall_client_core::backend::{AxAction, Capture, Frame};
use freefall_client_core::fakes::{self, FakeHandles};
use freefall_client_core::privacy::{AxNode, CapturePlan, CaptureScope, TargetBinding, WindowInfo};
use freefall_client_core::protocol::*;
use freefall_client_core::safety::{ConfirmPolicy, UserEvent, UserEventKind};
use freefall_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use freefall_client_core::{Client, ClientConfig};
use serde_json::{Value, json};

const APP: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const T: Duration = Duration::from_millis(200);
const WINDOW: [f64; 4] = [100.0, 100.0, 800.0, 500.0];

/// The fake display, with app windows a test can move and a picture it can change.
struct Windows(fakes::FakeCapture, Rc<RefCell<Vec<[f64; 4]>>>, Rc<RefCell<u8>>);

impl Capture for Windows {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.0.displays()
    }
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        self.0.display_bounds(display)
    }
    fn windows(&self) -> Vec<WindowInfo> {
        let window = |&rect: &[f64; 4]| WindowInfo {
            owner: APP,
            rect,
            on_screen: true,
        };
        self.1.borrow().iter().map(window).collect()
    }
    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let mut frame = self.0.grab(display, plan)?;
        frame.jpeg.push(*self.2.borrow());
        Ok(frame)
    }
}

/// A Background session in one app, with a message box and a Send button.
struct Chat {
    c: Client<MemTransport>,
    brain: MemTransport,
    h: FakeHandles,
    windows: Rc<RefCell<Vec<[f64; 4]>>>,
    picture: Rc<RefCell<u8>>,
    esc: Rc<RefCell<Vec<UserEvent>>>,
    /// What `session.create` said.
    created: Value,
}

fn node(role: &str, title: &str, rect: [i64; 4]) -> AxNode {
    AxNode {
        role: role.into(),
        title: Some(title.into()),
        enabled: true,
        owner: Some(APP),
        rect,
        ..Default::default()
    }
}

/// `press #1` is Send, `#2` the message box.
fn chat() -> Vec<AxNode> {
    vec![
        node("button", "Send", [600, 300, 80, 30]),
        AxNode {
            value: Some("I am running late".into()),
            ..node("field", "Message Sarah", [100, 400, 400, 30])
        },
    ]
}

fn start(mode: Mode) -> Chat {
    start_with(mode, |_| {})
}

fn start_with(mode: Mode, set: impl FnOnce(&mut ClientConfig)) -> Chat {
    let (end, mut brain) = mem_pair();
    let (mut backends, h) = fakes::backends(Some(APP));
    let windows = Rc::new(RefCell::new(vec![WINDOW]));
    let picture = Rc::new(RefCell::new(0));
    let capture = fakes::FakeCapture {
        owner: Some(APP),
        ..Default::default()
    };
    backends.capture = Box::new(Windows(capture, windows.clone(), picture.clone()));
    *h.tree.borrow_mut() = chat();
    *h.focus.borrow_mut() = Some(7);
    *h.focused.borrow_mut() = Some("the message box".into());
    let mut cfg = ClientConfig::new("freefall-windows/0.1");
    cfg.mode = mode;
    cfg.confirm = ConfirmPolicy::Ask;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    set(&mut cfg);
    let created = json!({"session": "s_1", "brain": "freefall/0.2"});
    brain
        .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
        .unwrap();
    let mut c = Client::new(cfg, end, backends);
    let esc = Rc::new(RefCell::new(Vec::new()));
    let events = esc.clone();
    c.set_user_monitor(Box::new(move || events.borrow_mut().drain(..).collect()));
    c.start(T).unwrap();
    assert!(c.capture_once().unwrap());
    let mut chat = Chat {
        c,
        brain,
        h,
        windows,
        picture,
        esc,
        created: Value::Null,
    };
    let sent = chat.sent();
    chat.created = sent.into_iter().find(|(kind, _)| kind == ev::SESSION_CREATE).unwrap().1;
    chat
}

impl Chat {
    fn say(&mut self, kind: &str, data: Value) {
        self.brain.send_text(encode(kind, Some("s_1"), 0.0, 2, &data)).unwrap();
        self.c.pump(T).unwrap();
    }

    /// The brain asks about command `cmd`; the question's ID is `k<cmd>`.
    fn ask(&mut self, cmd: &str) {
        self.ask_for(cmd, 60.0);
    }

    fn ask_for(&mut self, cmd: &str, countdown_s: f64) {
        self.ask_that(cmd, ASKS, countdown_s);
    }

    fn ask_as(&mut self, cmd: &str, more: Value) {
        let mut data = json!({"confirm_id": format!("k{cmd}"), "cmd_id": cmd, "summary": ASKS, "countdown_s": 60});
        data.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        self.say(ev::CONFIRM_REQUEST, data);
    }

    fn ask_that(&mut self, cmd: &str, summary: &str, countdown_s: f64) {
        self.say(
            ev::CONFIRM_REQUEST,
            json!({"confirm_id": format!("k{cmd}"), "cmd_id": cmd, "summary": summary, "countdown_s": countdown_s}),
        );
    }

    /// Everything the client sent since the last call, without the frames.
    fn sent(&mut self) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        while let Some(m) = self.brain.recv(Duration::from_millis(10)).unwrap() {
            if let Incoming::Text(t) = m {
                let v: Value = serde_json::from_str(&t).unwrap();
                let kind = v["type"].as_str().unwrap().to_string();
                if kind != ev::FRAME_META && kind != ev::AX_ELEMENTS {
                    out.push((kind, v["data"].clone()));
                }
            }
        }
        out
    }

    /// The answers the brain got since the last call.
    fn replies(&mut self) -> Vec<(String, bool)> {
        self.sent()
            .into_iter()
            .filter(|(kind, _)| kind == ev::CONFIRM_REPLY)
            .map(|(_, d)| (d["confirm_id"].as_str().unwrap().into(), d["approved"] == true))
            .collect()
    }

    /// Run `line` as command `cmd`, planned on frame 1: "ok" or the error.
    fn run(&mut self, cmd: &str, line: &str) -> String {
        self.sent();
        let mut item = json!({"cmd_id": cmd, "line": line, "frame_seq": 1, "mode": self.c.cfg.mode});
        if line.contains('#') {
            item["element"] = json!({"table": "t1", "n": 1});
        }
        self.say(ev::COMMANDS, json!({"cmds": [item]}));
        let sent = self.sent();
        let (_, d) = sent.iter().find(|(kind, _)| kind == ev::COMMAND_RESULTS).unwrap();
        d["results"][0]["error"].as_str().unwrap_or("ok").to_string()
    }

    /// Presses and posted events: what reached the app.
    fn done(&self) -> usize {
        self.h.acted.borrow().len() + self.h.posted.borrow().len()
    }

    fn lines(&mut self) -> Vec<String> {
        self.c.ask_events().iter().map(ToString::to_string).collect()
    }

    fn esc_twice(&mut self) {
        for t in [1.0, 1.2] {
            self.esc.borrow_mut().push(UserEvent {
                kind: UserEventKind::KeyDown { escape: true },
                tag: 0,
                t,
            });
        }
    }
}

/// The words in the box, so the other texts may change.
const ASKS: &str = "press #1 (button \"Send\") to Sarah: \"I am running late\"";
const NOT_YES: &str = "bad_command: the person did not say yes to this";

#[test]
fn a_yes_after_forty_screens_sends_the_one_command_once() {
    for line in ["press #1", "click 640 400", "press enter"] {
        let mut s = start(Mode::Background);
        s.ask("c1");
        let q = s.c.question().cloned().unwrap();
        assert_eq!((q.id.as_str(), q.seconds, q.kind), ("kc1", 55, Kind::Other));
        assert_eq!(s.lines(), [format!("ask kc1 55 {ASKS}")]);
        // The session goes on: screens go out and nothing is answered yet.
        for i in 0..40 {
            // A changing app gets a new table with every screen.
            s.h.tree.borrow_mut().truncate(2);
            s.h.tree
                .borrow_mut()
                .push(node("text", &format!("{i} s ago"), [100, 200, 90, 20]));
            assert!(s.c.capture_once().unwrap());
            s.c.pump(Duration::ZERO).unwrap();
        }
        assert_eq!(s.replies(), []);
        assert_eq!(s.done(), 0);

        assert!(s.c.answer("kc1", true).unwrap());
        assert_eq!(s.replies(), [("kc1".to_string(), true)]);
        assert_eq!(s.lines(), ["asked kc1 yes"]);
        assert_eq!(s.run("c1", line), "ok", "{line}");
        let done = s.done();
        assert!(done > 0);
        assert_eq!(s.lines(), [OVER], "nothing is left to stop");
        assert_eq!(s.run("c1", line), NOT_YES, "{line}: the yes is used up");
        assert_eq!(s.done(), done);
        // A command nobody was asked about runs as before.
        assert_eq!(s.run("c2", line), "ok");
        assert_eq!(s.lines(), [""; 0]);
    }
}

#[test]
fn a_press_after_a_yes_reaches_the_button_by_name() {
    let mut s = start(Mode::Background);
    s.ask("c1");
    s.c.answer("kc1", true).unwrap();
    assert_eq!(s.run("c1", "press #1"), "ok");
    assert_eq!(*s.h.acted.borrow(), [("Send".to_string(), AxAction::Press)]);
}

#[test]
fn only_the_first_answer_to_the_open_question_counts() {
    let mut s = start(Mode::Background);
    assert!(!s.c.answer("kc1", true).unwrap(), "nothing was asked");
    s.ask("c1");
    assert!(!s.c.answer("kc0", true).unwrap(), "another question");
    assert_eq!(s.replies(), []);
    assert_eq!(s.run("c1", "press #1"), NOT_YES, "not answered yet");
    assert!(s.c.answer("kc1", false).unwrap());
    assert!(!s.c.answer("kc1", true).unwrap(), "already answered");
    assert_eq!(s.lines()[1..], ["asked kc1 no"]);
    assert_eq!(s.run("c1", "press #1"), NOT_YES);

    // A yes for the question before is no answer to this one.
    s.ask("c2");
    s.ask("c3");
    assert_eq!(s.replies(), [("kc2".to_string(), false)]);
    assert!(!s.c.answer("kc2", true).unwrap());
    assert!(s.c.answer("kc3", true).unwrap());
    assert_eq!(s.run("c2", "press #1"), NOT_YES);
    // Asked about once: the same command is not asked about again.
    s.ask("c3");
    assert_eq!(s.c.question(), None);
    assert_eq!(s.done(), 0);
}

#[test]
fn no_answer_in_time_is_a_no() {
    let mut s = start(Mode::Background);
    s.ask_for("c1", 6.0); // a second for the person
    let t = Instant::now();
    while s.c.question().is_some() && t.elapsed() < Duration::from_secs(10) {
        s.c.pump(Duration::from_secs(5)).unwrap();
    }
    assert!(t.elapsed() < Duration::from_secs(4), "the wait ends with the question");
    assert_eq!(s.replies(), [("kc1".to_string(), false)]);
    assert!(!s.c.answer("kc1", true).unwrap(), "too late");
    assert_eq!(s.lines()[1..], ["asked kc1 gone"]);
    assert_eq!(s.run("c1", "press #1"), NOT_YES);
    let waited = s.c.time_asked();
    assert!(
        waited >= Duration::from_millis(900) && waited < Duration::from_secs(4),
        "{waited:?}"
    );

    // Also when the yes itself comes late and nothing was read in between.
    s.ask_for("c2", 6.0);
    std::thread::sleep(Duration::from_millis(1100));
    assert!(!s.c.answer("kc2", true).unwrap());
    assert_eq!(s.replies(), [("kc2".to_string(), false)]);
    assert_eq!(s.done(), 0);
}

#[test]
fn a_stop_wins_over_a_yes() {
    // Esc twice before the yes is read.
    let mut s = start(Mode::Background);
    s.ask("c1");
    s.esc_twice();
    assert!(!s.c.answer("kc1", true).unwrap());
    assert!(s.c.stopped());
    assert_eq!(s.replies(), [("kc1".to_string(), false)]);
    assert_eq!(s.lines()[1..], ["asked kc1 gone"]);
    // And between the yes and the command.
    let mut s = start(Mode::Background);
    s.ask("c1");
    assert!(s.c.answer("kc1", true).unwrap());
    s.esc_twice();
    s.run("c1", "press #1");
    assert_eq!(s.done(), 0);
    s.ask("c2");
    assert_eq!(s.c.question(), None, "a stopped session asks nothing");
    assert_eq!(s.replies(), [("kc2".to_string(), false)]);
}

#[test]
fn the_end_of_the_task_ends_the_question_and_an_unused_yes() {
    for label in ["Paused", "Listening"] {
        let mut s = start(Mode::Background);
        s.ask("c1");
        s.say(ev::LABEL_UPDATED, json!({"label": label}));
        assert_eq!(s.lines()[1..], ["asked kc1 gone"]);
        assert!(!s.c.answer("kc1", true).unwrap());
        s.ask("c2");
        assert!(s.c.answer("kc2", true).unwrap());
        s.say(ev::LABEL_UPDATED, json!({"label": label}));
        assert_eq!(s.run("c2", "press #1"), NOT_YES);
        assert_eq!(s.done(), 0);
    }
    // The run ends, or the brain goes away.
    let mut s = start(Mode::Background);
    s.ask("c1");
    s.c.close_question(Outcome::Gone).unwrap();
    s.ask("c2");
    let Chat { mut c, brain, .. } = s;
    drop(brain);
    assert!(c.pump(T).is_err());
    let lines: Vec<String> = c.ask_events().iter().map(ToString::to_string).collect();
    assert_eq!(lines[1], "asked kc1 gone");
    assert_eq!(lines[3], "asked kc2 gone");
}

#[test]
fn a_question_the_brain_closed_is_a_yes_only_where_the_brain_listens() {
    // The brain's label leaves "Waiting for you", or the command just comes.
    for label in [true, false] {
        for listens in [true, false] {
            for changed in [false, true] {
                let mut s = start(Mode::Background);
                s.c.cfg.voice_answers = listens;
                s.say(ev::LABEL_UPDATED, json!({"label": "Waiting for you"}));
                s.ask("c1");
                s.say(ev::LABEL_UPDATED, json!({"label": "Waiting for you"}));
                assert!(s.c.question().is_some());
                if label {
                    s.say(ev::LABEL_UPDATED, json!({"label": "Working"}));
                    assert_eq!(s.c.question(), None);
                    assert!(!s.c.answer("kc1", true).unwrap());
                }
                if changed {
                    s.h.tree.borrow_mut()[1].value = Some("I quit".into());
                }
                let want = match (listens, changed) {
                    (false, _) => NOT_YES,
                    (true, true) => "stale_target",
                    (true, false) => "ok",
                };
                assert_eq!(s.replies(), [], "the brain knows");
                assert_eq!(s.run("c1", "press #1"), want, "{label} {listens} {changed}");
                assert_eq!(s.run("c1", "press #1"), NOT_YES);
                assert_eq!(s.done(), usize::from(want == "ok"));
                if listens || label {
                    let told: &[&str] = match want {
                        "ok" => &[OVER],
                        "stale_target" => &[CHANGED],
                        _ => &[],
                    };
                    assert_eq!(s.lines()[1..], [&["asked kc1 gone"][..], told].concat());
                }
            }
        }
    }
    // The end of the task ends that yes too, and Esc twice still wins.
    let mut s = start(Mode::Background);
    s.c.cfg.voice_answers = true;
    s.ask("c1");
    s.say(ev::LABEL_UPDATED, json!({"label": "Working"}));
    s.say(ev::LABEL_UPDATED, json!({"label": "Paused"}));
    assert_eq!(s.run("c1", "press #1"), NOT_YES);
    s.ask("c2");
    s.esc_twice();
    s.run("c2", "press #1");
    assert_eq!(s.done(), 0);
}

#[test]
fn a_spoken_yes_that_has_to_be_asked_again_opens_the_second_question() {
    // The brain heard the yes, read the app again and found it changed or slow.
    let again = json!({"confirm_id": "k_2", "cmd_id": "c1", "summary": ASKS, "countdown_s": 60, "about": "send"});
    for (listens, goes) in [(true, true), (true, false), (false, true)] {
        let mut s = start_with(Mode::Background, |cfg| {
            cfg.sends_as_asked = true;
            cfg.voice_answers = listens;
        });
        s.say(ev::LABEL_UPDATED, json!({"label": "Waiting for you"}));
        let more = if goes {
            json!({"about": "send", "goes_ahead_s": 3.0})
        } else {
            json!({"about": "send"})
        };
        s.ask_as("c1", more);
        assert_eq!(s.c.question().unwrap().goes_ahead.is_some(), goes);
        s.say(ev::CONFIRM_REQUEST, again.clone());
        if listens && goes {
            assert_eq!(s.c.question().unwrap().id, "k_2");
            assert_eq!(s.replies(), [], "nobody said no");
            assert!(s.c.answer("k_2", true).unwrap());
            assert_eq!(s.replies(), [("k_2".to_string(), true)]);
            assert_eq!(s.run("c1", "press #1"), "ok");
        } else {
            // Nothing else is ever asked about twice.
            assert_eq!(s.c.question(), None);
            assert_eq!(s.replies().last().unwrap(), &("k_2".to_string(), false));
            assert_eq!(s.run("c1", "press #1"), NOT_YES);
        }
    }
}

#[test]
fn the_microphone_stays_with_a_send_that_went_ahead_until_the_brain_goes_on() {
    type Next = fn(&mut Chat);
    let heard = |s: &Chat| s.c.heard_question().map(|q| q.id.clone());
    let went = |more: Value, yes: bool| {
        let mut s = start_with(Mode::Background, |cfg| {
            cfg.sends_as_asked = true;
            cfg.voice_answers = true;
        });
        s.say(ev::LABEL_UPDATED, json!({"label": "Waiting for you"}));
        s.ask_as("c1", more);
        assert_eq!(heard(&s).as_deref(), Some("kc1"));
        s.c.answer("kc1", yes).unwrap();
        assert_eq!(s.c.question(), None);
        s
    };
    let goes = json!({"about": "send", "goes_ahead_s": 3.0});
    let next: [(&str, Next); 4] = [
        ("Working", |s| s.say(ev::LABEL_UPDATED, json!({"label": "Working"}))),
        ("Paused", |s| s.say(ev::LABEL_UPDATED, json!({"label": "Paused"}))),
        ("the command", |s| assert_eq!(s.run("c1", "press #1"), "ok")),
        ("the end of the run", |s| s.c.close_question(Outcome::Gone).unwrap()),
    ];
    for (what, next) in next {
        let mut s = went(goes.clone(), true);
        s.say(ev::LABEL_UPDATED, json!({"label": "Waiting for you"}));
        assert_eq!(heard(&s).as_deref(), Some("kc1"), "{what}: not yet");
        next(&mut s);
        assert_eq!(heard(&s), None, "{what}");
    }
    let mut s = went(goes.clone(), true);
    s.say(
        ev::CONFIRM_REQUEST,
        json!({"confirm_id": "k_2", "cmd_id": "c1", "summary": ASKS, "countdown_s": 60, "about": "send"}),
    );
    assert_eq!(heard(&s).as_deref(), Some("k_2"), "the second question has it now");
    // After a no, or an answer to a question that waits for one, it closes at once.
    assert_eq!(heard(&went(goes, false)), None);
    assert_eq!(heard(&went(json!({"about": "send"}), true)), None);
}

#[test]
fn an_app_that_changed_after_the_question_gets_nothing() {
    type Change = fn(&Chat);
    let changes: [(&str, Change, &[&str]); 10] = [
        (
            "other words in the box",
            |s| s.h.tree.borrow_mut()[1].value = Some("I quit".into()),
            &["press #1", "click 640 400", "press enter"],
        ),
        (
            "other words past what the list shows",
            |s| s.h.more_text.borrow_mut().push_str(" and I quit"),
            &["press #1", "click 640 400", "press enter"],
        ),
        (
            "the box of another chat",
            |s| s.h.tree.borrow_mut()[1].title = Some("Message Dana".into()),
            &["press #1", "click 640 400", "press enter"],
        ),
        (
            "a dialog around the button",
            |s| {
                let button = s.h.tree.borrow_mut().remove(0);
                s.h.tree.borrow_mut().insert(
                    0,
                    AxNode {
                        dialog: true,
                        children: vec![button],
                        ..node("window", "Delete everything?", [500, 200, 300, 200])
                    },
                );
            },
            &["press #1", "click 640 400", "press enter"],
        ),
        (
            "the keys go to another control",
            |s| *s.h.focus.borrow_mut() = Some(8),
            &["press enter"],
        ),
        (
            "nobody knows where the keys go",
            |s| *s.h.focus.borrow_mut() = None,
            &["press enter"],
        ),
        (
            "another button in the same control",
            |s| *s.h.focused.borrow_mut() = Some("Delete".into()),
            &["press enter"],
        ),
        (
            "nobody knows which element in it",
            |s| *s.h.focused.borrow_mut() = None,
            &["press enter"],
        ),
        (
            "a window with another title",
            |s| {
                let chat = s.h.tree.borrow_mut().split_off(0);
                s.h.tree.borrow_mut().push(AxNode {
                    children: chat,
                    ..node("window", "Dana - Chat", [100, 100, 800, 500])
                });
            },
            &["press #1", "click 640 400", "press enter"],
        ),
        (
            "another window of the app over it",
            |s| s.windows.borrow_mut().insert(0, [300.0, 200.0, 500.0, 300.0]),
            &["press #1", "click 640 400"],
        ),
    ];
    for (what, change, lines) in changes {
        for line in lines {
            let mut s = start(Mode::Background);
            s.ask("c1");
            assert!(s.c.answer("kc1", true).unwrap());
            s.lines();
            change(&s);
            assert_eq!(s.run("c1", line), "stale_target", "{what}: {line}");
            assert_eq!(s.lines(), [CHANGED], "{what}: {line}, and the person is told");
            assert_eq!(s.run("c1", line), NOT_YES, "{what}: {line}, used up all the same");
            assert_eq!(s.lines(), [""; 0], "{what}: {line}, told once");
            assert_eq!(s.done(), 0, "{what}: {line}");
        }
    }
    // No window at all.
    let mut s = start(Mode::Background);
    s.ask("c1");
    s.c.answer("kc1", true).unwrap();
    s.windows.borrow_mut().clear();
    assert_eq!(s.run("c1", "press #1"), "stale_target");
    assert_eq!(s.done(), 0);
    // Its window is on another display: refused, and not called done.
    let mut s = start(Mode::Background);
    s.ask("c1");
    s.c.answer("kc1", true).unwrap();
    s.lines();
    *s.windows.borrow_mut() = vec![[9000.0, 9000.0, 800.0, 500.0]];
    assert_eq!(s.run("c1", "press #1"), "off_target_window");
    assert_eq!((s.lines(), s.done()), (vec![FAILED.to_string()], 0));
    *s.windows.borrow_mut() = vec![WINDOW];
    assert_eq!(s.run("c1", "press #1"), NOT_YES, "that yes is used up");
    assert_eq!((s.lines(), s.done()), (vec![], 0));
    // Nobody was asked about this one: the brain looks again, as before.
    let mut s = start(Mode::Background);
    s.h.tree.borrow_mut().clear();
    assert_eq!(s.run("c1", "press #1"), "stale_target");
    assert_eq!(s.lines(), [""; 0]);
}

#[test]
fn a_busy_window_hides_no_box_and_no_row_from_the_second_look() {
    // More buttons than the brain's list holds, then the box and a row.
    let busy = |typed: &str, to: &str, name: &str| {
        let mut tree: Vec<AxNode> = (0..200).map(|i| node("button", "Send", [5 * i, 100, 4, 20])).collect();
        tree.push(AxNode {
            value: Some(typed.into()),
            ..node("field", to, [100, 700, 400, 30])
        });
        tree.push(node("text", name, [100, 105, 300, 10]));
        tree
    };
    for (typed, to, name, want) in [
        ("I am late", "Sarah", "Report 1", "ok"),
        ("I quit", "Sarah", "Report 1", "stale_target"),
        ("I am late", "Dana", "Report 1", "stale_target"),
        ("I am late", "Sarah", "Report 2", "stale_target"),
    ] {
        for line in ["press #1", "click 2 110"] {
            let mut s = start(Mode::Background);
            *s.h.tree.borrow_mut() = busy("I am late", "Sarah", "Report 1");
            assert!(s.c.capture_once().unwrap());
            s.ask("c1");
            s.c.answer("kc1", true).unwrap();
            *s.h.tree.borrow_mut() = busy(typed, to, name);
            s.sent();
            s.say(
                ev::COMMANDS,
                json!({"cmds": [{"cmd_id": "c1", "line": line, "frame_seq": 2, "mode": "background",
                                 "element": {"table": "t2", "n": 1}}]}),
            );
            let sent = s.sent();
            assert_eq!(
                sent[0].1["results"][0]["error"].as_str().unwrap_or("ok"),
                want,
                "{typed} {to} {name} {line}"
            );
            assert_eq!(s.done() > 0, want == "ok");
        }
    }
    // More than can be read: nobody can say what is missing.
    let mut s = start(Mode::Background);
    *s.h.cut.borrow_mut() = true;
    s.ask("c1");
    assert_eq!(s.c.question(), None);
    assert_eq!(s.replies(), [("kc1".to_string(), false)]);
    // The person hears why nothing happens.
    let told = |step| format!("told Freefall cannot check this window well enough to ask you. Please {step} yourself.");
    assert_eq!(s.lines(), [told("do this step")]);
    assert!(
        s.c.log.iter().any(|l| l.contains("only a part was read")),
        "{:?}",
        s.c.log
    );
    s.ask_as("c2", json!({"about": "send"}));
    assert_eq!(s.lines(), [told("press Send")]);
}

#[test]
fn a_send_the_user_asked_for_goes_ahead_only_where_the_launcher_shows_it() {
    let goes = json!({"about": "send", "goes_ahead_s": 3.0});
    let on = |cfg: &mut ClientConfig| cfg.sends_as_asked = true;
    let mut s = start_with(Mode::Background, on);
    s.ask_as("c1", goes.clone());
    assert_eq!(s.lines(), [format!("goes kc1 55 3 {ASKS}")]);
    // Nothing goes ahead here: the launcher answers after it was seen.
    assert_eq!((s.replies(), s.done()), (vec![], 0));
    s.c.answer("kc1", true).unwrap();
    assert_eq!(s.run("c1", "press #1"), "ok");
    // Another text in the box by then: nothing is sent.
    s.ask_as("c2", goes.clone());
    s.c.answer("kc2", true).unwrap();
    s.h.tree.borrow_mut()[1].value = Some("I quit".into());
    let done = s.done();
    assert_eq!((s.run("c2", "press #1").as_str(), s.done()), ("stale_target", done));
    // The brain may ask once more, for a real answer. The first yes is gone.
    *s.h.tree.borrow_mut() = chat();
    s.ask_as("c4", goes.clone());
    s.c.answer("kc4", true).unwrap();
    s.lines();
    s.ask_as("c4", goes.clone());
    assert_eq!(s.c.question(), None, "not to go ahead a second time");
    s.ask_as("c5", goes.clone());
    s.c.answer("kc5", true).unwrap();
    s.lines();
    s.ask_as("c5", json!({"about": "send"}));
    assert_eq!(s.lines(), [format!("ask kc5 55 {ASKS}")]);
    assert_eq!((s.run("c5", "press #1").as_str(), s.done()), (NOT_YES, done));
    s.c.answer("kc5", true).unwrap();
    s.ask_as("c5", json!({"about": "send"}));
    assert_eq!(s.c.question(), None, "and not a third time");
    s.ask_as("c6", goes.clone());
    s.c.answer("kc6", false).unwrap();
    s.ask_as("c6", json!({"about": "send"}));
    assert_eq!(s.c.question(), None, "a no is a no");
    // The question does not say the words in the box: the person has to answer.
    s.h.tree.borrow_mut()[1].value = Some("I quit".into());
    s.lines();
    s.ask_as("c3", goes.clone());
    assert_eq!(s.lines(), [format!("ask kc3 55 {ASKS}")]);
    // It may be asked once more too: the app changed after the yes.
    s.c.answer("kc3", true).unwrap();
    s.lines();
    s.ask_as("c3", json!({"about": "send"}));
    assert_eq!(s.lines(), [format!("ask kc3 55 {ASKS}")]);
    assert_eq!(s.run("c3", "press #1"), NOT_YES);
    // A launcher that did not say it shows this.
    let mut s = start(Mode::Background);
    s.ask_as("c1", goes);
    assert_eq!(s.lines(), [format!("ask kc1 55 {ASKS}")]);
}

#[test]
fn the_brain_hears_of_it_only_from_a_background_session_that_asks() {
    let caps = |mode, set: fn(&mut ClientConfig)| {
        let s = start_with(mode, set);
        s.created["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("send.asked"))
    };
    assert!(caps(Mode::Background, |c| c.sends_as_asked = true));
    assert!(!caps(Mode::Background, |_| {}));
    assert!(!caps(Mode::DryRun, |c| c.sends_as_asked = true));
    assert!(!caps(Mode::Background, |c| {
        c.sends_as_asked = true;
        c.confirm = ConfirmPolicy::Deny;
    }));
}

#[test]
fn whom_it_goes_to_is_read_from_the_title_and_without_words_in_a_box_from_all_texts() {
    let app = |title: &str, heading: &str, typed: Option<&str>| {
        let mut children = chat();
        children[1].value = typed.map(str::to_string);
        children.push(node("text", heading, [100, 120, 300, 20]));
        vec![AxNode {
            children,
            ..node("window", title, [100, 100, 800, 500])
        }]
    };
    let late = Some("I am late");
    for (typed, title, heading, want) in [
        (late, "(3) Sarah - Chat", "Sarah", "ok"),
        (late, "(2) Dana - Chat", "Sarah", "stale_target"),
        // The person heard the words in the box, and they are still there.
        (late, "(2) Sarah - Chat", "typing", "ok"),
        // The words of another box, such as a search, tell nothing.
        (Some("Sarah"), "(2) Sarah - Chat", "Dana", "stale_target"),
        (None, "(2) Sarah - Chat", "Sarah", "ok"),
        (None, "(2) Sarah - Chat", "Dana", "stale_target"),
        (Some(" "), "(2) Sarah - Chat", "Dana", "stale_target"),
    ] {
        let mut s = start(Mode::Background);
        *s.h.tree.borrow_mut() = app("(2) Sarah - Chat", "Sarah", typed);
        s.ask_that("c1", "press #1 (button \"Send\") to Sarah: \"I am late\"", 60.0);
        assert_eq!(
            s.c.question().unwrap().text,
            "In \"Sarah - Chat\": press #1 (button \"Send\") to Sarah: \"I am late\""
        );
        s.c.answer("kc1", true).unwrap();
        *s.h.tree.borrow_mut() = app(title, heading, typed);
        assert_eq!(s.run("c1", "press #1"), want, "{typed:?} {title} {heading}");
    }
}

#[test]
fn a_click_by_position_needs_its_row_or_the_picture_as_the_model_saw_them() {
    // A bin icon without a name in every row of a list.
    let list = |names: [&str; 3]| -> Vec<AxNode> {
        (0..3)
            .flat_map(|i| {
                let y = 100 + 100 * i as i64;
                let icon = AxNode {
                    title: None,
                    ..node("button", "", [900, y, 30, 30])
                };
                [node("text", names[i], [100, y, 400, 30]), icon]
            })
            .collect()
    };
    let bin = "click 915 215";
    type Case<'a> = (&'a str, [&'a str; 3], &'a str, bool, &'a str);
    let cases: [Case; 7] = [
        ("nothing changed", ["a", "b", "c"], bin, false, "ok"),
        ("only the picture: the row is read", ["a", "b", "c"], bin, true, "ok"),
        ("another row", ["a", "b", "d"], bin, false, "ok"),
        ("this row", ["a", "c", "d"], bin, false, "stale_target"),
        // Nothing has a name or a place there: the whole picture counts.
        ("no element", ["a", "b", "c"], "click 700 700", false, "ok"),
        (
            "no element, new picture",
            ["a", "b", "c"],
            "click 700 700",
            true,
            "stale_target",
        ),
        (
            "a drag into the changed row",
            ["a", "c", "d"],
            "drag 915 115 915 215",
            false,
            "stale_target",
        ),
    ];
    for (what, names, line, new_picture, want) in cases {
        let mut s = start(Mode::Background);
        *s.h.tree.borrow_mut() = list(["a", "b", "c"]);
        assert!(s.c.capture_once().unwrap());
        // It changes while the model thinks, so the person already sees it.
        *s.h.tree.borrow_mut() = list(names);
        *s.picture.borrow_mut() = u8::from(new_picture);
        assert!(s.c.capture_once().unwrap());
        s.ask("c1");
        s.c.answer("kc1", true).unwrap();
        s.sent();
        s.say(
            ev::COMMANDS,
            json!({"cmds": [{"cmd_id": "c1", "line": line, "frame_seq": 2, "mode": "background"}]}),
        );
        let sent = s.sent();
        assert_eq!(
            sent[0].1["results"][0]["error"].as_str().unwrap_or("ok"),
            want,
            "{what}"
        );
        assert_eq!(s.done() > 0, want == "ok", "{what}");
    }
}

#[test]
fn a_numbered_press_needs_its_row_as_the_model_saw_it() {
    for (name, want) in [("Report 1", "ok"), ("Report 2", "stale_target")] {
        let mut s = start(Mode::Background);
        // On the row of Send, which is `#1` in both tables.
        let row = |name: &str| node("text", name, [100, 305, 300, 20]);
        s.h.tree.borrow_mut().push(row("Report 1"));
        assert!(s.c.capture_once().unwrap());
        *s.h.tree.borrow_mut().last_mut().unwrap() = row(name);
        s.ask("c1");
        s.c.answer("kc1", true).unwrap();
        s.sent();
        s.say(
            ev::COMMANDS,
            json!({"cmds": [{"cmd_id": "c1", "line": "press #1", "frame_seq": 2, "mode": "background",
                             "element": {"table": "t2", "n": 1}}]}),
        );
        let sent = s.sent();
        assert_eq!(sent[0].1["results"][0]["error"].as_str().unwrap_or("ok"), want);
        assert_eq!(s.done(), usize::from(want == "ok"));
    }
}

#[test]
fn a_dialog_that_changed_before_the_question_was_seen_gets_no_press() {
    // The brain read "Delete Report 1?"; the person saw "Delete Report 2?".
    let dialog = |title: &str| {
        vec![AxNode {
            dialog: true,
            children: vec![node("button", "OK", [600, 300, 80, 30])],
            ..node("window", title, [500, 200, 300, 200])
        }]
    };
    for (second, want) in [("Delete Report 1?", "ok"), ("Delete Report 2?", "stale_target")] {
        let mut s = start(Mode::Background);
        *s.h.tree.borrow_mut() = dialog("Delete Report 1?");
        assert!(s.c.capture_once().unwrap());
        *s.h.tree.borrow_mut() = dialog(second);
        s.ask("c1");
        s.c.answer("kc1", true).unwrap();
        s.sent();
        s.say(
            ev::COMMANDS,
            json!({"cmds": [{"cmd_id": "c1", "line": "press #1", "frame_seq": 2, "mode": "background",
                             "element": {"table": "t2", "n": 1}}]}),
        );
        let sent = s.sent();
        assert_eq!(sent[0].1["results"][0]["error"].as_str().unwrap_or("ok"), want);
        assert_eq!(s.done(), usize::from(want == "ok"));
    }
}

#[test]
fn only_background_in_one_app_asks() {
    for mode in [Mode::DryRun, Mode::Drive] {
        let mut s = start(mode);
        s.ask("c1");
        assert_eq!(s.c.question(), None);
        assert_eq!(s.replies(), [("kc1".to_string(), false)]);
        assert_eq!(s.lines(), [""; 0]);
    }
    // No command named, or no window to look at: no, at once.
    let mut s = start(Mode::Background);
    s.say(
        ev::CONFIRM_REQUEST,
        json!({"confirm_id": "k1", "summary": "send", "countdown_s": 60}),
    );
    let windows = s.windows.replace(Vec::new());
    s.ask("c1");
    assert_eq!(s.c.question(), None);
    assert_eq!(s.replies(), [("k1".to_string(), false), ("kc1".to_string(), false)]);
    // That was a no, so the command does not run when the window is back.
    *s.windows.borrow_mut() = windows;
    assert_eq!(s.run("c1", "press #1"), NOT_YES);
    // Asked about again before its yes was used: the last answer is no.
    s.ask("c2");
    s.c.answer("kc2", true).unwrap();
    s.ask("c2");
    assert_eq!(s.run("c2", "press #1"), NOT_YES);
    assert_eq!(s.done(), 0);
}
