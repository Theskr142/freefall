//! A whole client session against a scripted brain in memory, with the fake
//! OS backends. Nothing on this machine is captured or touched.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use freefall_client_core::backend::{AxAction, Capture, Frame, Input};
use freefall_client_core::fakes::{self, FakeHandles};
use freefall_client_core::media;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::{AxNode, CapturePlan, CaptureScope, MAX_VALUE_CHARS, TargetBinding, WindowInfo};
use freefall_client_core::protocol::*;
use freefall_client_core::safety::{ConfirmPolicy, Decision, UserEvent, UserEventKind};
use freefall_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use freefall_client_core::voice::Sound;
use freefall_client_core::{Client, ClientConfig};
use serde_json::{Value, json};

const APP: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const T: Duration = Duration::from_millis(200);

struct Brain(MemTransport);

impl Brain {
    fn say(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_b", "session": "s_1", "ts": 1.0, "data": data});
        self.0.send_text(env.to_string()).unwrap();
    }
    /// The next text event from the client (binary frames are returned as `media`).
    fn next(&mut self) -> (String, Value) {
        match self.0.recv(T).unwrap().expect("client sent nothing") {
            Incoming::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                (v["type"].as_str().unwrap().to_string(), v["data"].clone())
            }
            Incoming::Binary(b) => {
                let (kind, ts, seq, _) = media::decode(&b).unwrap();
                ("media".into(), json!({"kind": kind as u8, "ts": ts, "seq": seq}))
            }
            Incoming::Closed => panic!("closed"),
        }
    }
    fn expect(&mut self, kind: &str) -> Value {
        let (k, d) = self.next();
        assert_eq!(k, kind, "{d}");
        d
    }
    fn idle(&mut self) -> bool {
        self.0.recv(Duration::from_millis(20)).unwrap().is_none()
    }
}

fn session(mode: Mode, private: bool) -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(private.then_some(APP));
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.mode = mode;
    if private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
    }
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    assert_eq!(create["mode"], json!(mode.as_str()));
    (c, brain, handles)
}

fn command(brain: &mut Brain, c: &mut Client<MemTransport>, cmds: Value) -> Vec<Value> {
    brain.say("computer.commands", json!({ "cmds": cmds }));
    c.pump(T).unwrap();
    brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone()
}

fn button(title: &str, rect: [i64; 4], enabled: bool) -> AxNode {
    AxNode {
        role: "button".into(),
        title: Some(title.into()),
        enabled,
        owner: Some(APP),
        rect,
        ..Default::default()
    }
}

#[test]
fn frames_say_they_were_captured_after_the_inputs_before_them() {
    // The brain's settle counts a frame captured after a command's `at` as
    // showing that command, even when the frame beats the acknowledgement.
    let (mut c, mut brain, _h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let first = brain.expect("media.frame.meta")["captured"].as_f64().unwrap();
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "click 640 360", "frame_seq": 1, "mode": "dry-run"}]),
    );
    let at = r[0]["at"].as_f64().unwrap();
    assert!(first <= at);
    std::thread::sleep(Duration::from_millis(2));
    assert!(c.capture_once().unwrap());
    let ts = brain.expect("media")["ts"].as_f64().unwrap();
    let captured = brain.expect("media.frame.meta")["captured"].as_f64().unwrap();
    assert!(at < captured && captured <= ts, "{at} < {captured} <= {ts}");
}

#[test]
fn commands_inherit_the_batch_frame_unless_they_name_their_own() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    assert_eq!(brain.expect("media")["seq"], 1);
    brain.expect(ev::FRAME_META);
    let mut send = |batch| {
        brain.say(ev::COMMANDS, batch);
        c.pump(T).unwrap();
        brain.expect(ev::COMMAND_RESULTS)["results"].take()
    };

    let results = send(json!({"frame_seq": 1, "cmds": [
        {"cmd_id": "batch", "line": "click 10 20"},
        {"cmd_id": "legacy", "line": "click 10 20", "seq": 99},
        {"cmd_id": "own", "line": "click 10 20", "frame_seq": 0, "seq": 1}
    ]}));
    assert_eq!(results[0]["ok"], true, "{results}");
    assert_eq!(results[0]["observed"]["planned"][0], "mouse_move 10.5 20.5");
    assert_eq!(results[1]["ok"], true);
    assert_eq!(results[2]["error"], "no_frame_mapping");

    let results = send(json!({"frame_seq": 99, "cmds": [
        {"cmd_id": "override", "line": "click 10 20", "frame_seq": 1},
        {"cmd_id": "unavailable", "line": "click 10 20", "seq": 1}
    ]}));
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["error"], "no_frame_mapping");

    let results = send(json!({"cmds": [
        {"cmd_id": "legacy", "line": "click 10 20", "seq": 1},
        {"cmd_id": "missing", "line": "click 10 20"}
    ]}));
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["error"], "no_frame_mapping");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn dry_run_explains_takeover_without_logging_the_command() {
    let movement = |t| UserEvent {
        kind: UserEventKind::MouseMove,
        t,
        tag: 0,
    };
    for (events, reason) in [
        (vec![movement(1.0), movement(1.05), movement(1.1)], "mouse movement"),
        (vec![CLICK], "a mouse click"),
        (vec![esc(1.0)], "a key press"),
        (
            vec![UserEvent {
                kind: UserEventKind::Scroll,
                ..CLICK
            }],
            "scrolling",
        ),
    ] {
        let (mut c, mut brain, h) = session(Mode::DryRun, false);
        c.set_user_monitor(monitor(vec![events]));
        brain.say(
            ev::COMMANDS,
            json!({"cmds": [{"cmd_id": "c4", "line": "type \"private words\"", "frame_seq": 1, "mode": "dry-run"}]}),
        );
        c.pump(T).unwrap();
        assert_eq!(brain.expect(ev::INPUT_NACK)["scope"], "user-input");
        let result = &brain.expect(ev::COMMAND_RESULTS)["results"][0];
        assert_eq!(result["cmd_id"], "c4");
        assert_eq!(result["error"], "bad_command: interrupted by the user");
        assert!(h.posted.borrow().is_empty());
        assert_eq!(
            c.log,
            [format!(
                "dry-run: {reason} interrupted the preview. Queued commands were cancelled."
            )]
        );
    }
}

#[test]
fn full_screen_dry_run_plans_and_posts_nothing() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    assert_eq!(brain.expect("media")["seq"], json!(1));
    let meta = brain.expect("media.frame.meta");
    assert_eq!((meta["width"].clone(), meta.get("region")), (json!(1280), None));
    assert!(brain.idle(), "no element table without a bound target");
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 640 360", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c2", "line": "type \"hello\"", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c3", "line": "say \"hi\"", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c4", "line": "click 640 360", "frame_seq": 99, "mode": "dry-run"},
            {"cmd_id": "c5", "line": "click 640 360", "frame_seq": 1, "mode": "drive"},
            {"cmd_id": "c6", "line": "press #1", "frame_seq": 1, "mode": "dry-run", "element": {"table": "t1", "n": 1}},
        ]),
    );
    assert_eq!(r[0]["observed"]["via"], json!("dry-run"));
    assert_eq!(
        r[0]["observed"]["planned"],
        json!(["mouse_move 640.5 360.5", "mouse_down left", "mouse_up left"])
    );
    assert_eq!(r[1]["observed"]["planned"], json!(["unicode 5 chars"]));
    assert_eq!(r[2]["observed"]["via"], json!("noop"));
    assert_eq!(r[3]["error"], json!("no_frame_mapping"));
    assert!(r[4]["error"].as_str().unwrap().starts_with("bad_command: mode drive"));
    assert_eq!(r[5]["error"], json!("no_target_app"));
    assert!(h.posted.borrow().is_empty(), "dry-run never posts");
    assert!(h.ax_reads.borrow().is_empty(), "no app is read without a target");
}

#[test]
fn every_session_plans_a_dry_run_and_posts_nothing_for_it() {
    // An agent can ask for a dry-run task while the app runs in Background or Drive.
    let field = AxNode {
        role: "field".into(),
        ..button("Name", [100, 400, 300, 30], true)
    };
    let lines = [
        "click 640 360",
        "drag 10 10 20 20",
        "press ctrl+w",
        "type \"hello\"",
        "hold shift",
        "release shift",
        "release all",
        "open \"FixtureApp\"",
        "press #1",
        "type #2 \"Jev\"",
        "press #2",
        "focus #2",
    ];
    let run = |mode: Mode, consent: bool, cmd_mode: &str| {
        let (mut c, mut brain, h) = session(mode, true);
        c.cfg.drive_consent = consent;
        h.tree
            .borrow_mut()
            .extend([button("Search", [600, 300, 80, 30], true), field.clone()]);
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        brain.expect("ax.elements");
        let cmds: Vec<Value> = lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let mut cmd = json!({"cmd_id": format!("c{i}"), "line": line, "frame_seq": 1, "mode": cmd_mode});
                if let Some((_, n)) = line.split_once('#') {
                    cmd["element"] = json!({"table": "t1", "n": n[..1].parse::<u32>().unwrap()});
                }
                cmd
            })
            .collect();
        let results = command(&mut brain, &mut c, json!(cmds));
        let results: Vec<Value> = results
            .iter()
            .map(|r| r.get("error").unwrap_or(&r["observed"]).clone())
            .collect();
        (results, h.posted.borrow().len() + h.acted.borrow().len())
    };
    let (planned, done) = run(Mode::DryRun, false, "dry-run");
    assert!(planned.iter().all(|r| r["via"] == "dry-run"), "{planned:?}");
    assert_eq!(done, 0);
    for (mode, consent) in [(Mode::Background, false), (Mode::Drive, true), (Mode::Drive, false)] {
        assert_eq!(
            run(mode, consent, "dry-run"),
            (planned.clone(), 0),
            "{mode:?} {consent}"
        );
    }
    // A session acts only in its own mode, as before.
    for (mode, cmd_mode) in [
        (Mode::DryRun, "background"),
        (Mode::DryRun, "drive"),
        (Mode::Background, "drive"),
        (Mode::Drive, "background"),
    ] {
        let (refused, done) = run(mode, true, cmd_mode);
        let why = format!("bad_command: mode {cmd_mode} in a {} session", mode.as_str());
        assert!(refused.iter().all(|r| *r == why), "{refused:?}");
        assert_eq!(done, 0);
    }
}

#[test]
fn a_dry_run_release_leaves_what_the_agent_holds() {
    let (mut c, mut brain, h) = session(Mode::Drive, false);
    c.cfg.drive_consent = true;
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let line = |id: &str, line: &str, mode: &str| json!([{"cmd_id": id, "line": line, "frame_seq": 1, "mode": mode}]);
    command(&mut brain, &mut c, line("c1", "hold shift", "drive"));
    for (id, dry) in [("c2", "release all"), ("c3", "release shift")] {
        command(&mut brain, &mut c, line(id, dry, "dry-run"));
        assert_eq!(h.held.borrow().keys(), ["shift"], "{dry}");
    }
    command(&mut brain, &mut c, line("c4", "release all", "drive"));
    assert!(h.held.borrow().is_empty());
}

#[test]
fn confirmations_are_denied_and_queries_never_read_other_apps() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert_eq!(c.cfg.confirm, ConfirmPolicy::Deny);
    brain.say(
        "confirm.request",
        json!({"confirm_id": "k1", "cmd_id": "c1", "summary": "press return (send)", "countdown_s": 60}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("confirm.reply"),
        json!({"confirm_id": "k1", "approved": false})
    );
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("ax.result"),
        json!({"query_id": "q1", "app": null, "elements": []})
    );
    assert!(h.ax_reads.borrow().is_empty());
}

#[test]
fn typing_requires_a_fresh_table_after_a_field_value_changes() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    h.tree.borrow_mut().push(AxNode {
        role: "field".into(),
        value: Some("1".into()),
        ..button("Quantity", [20, 20, 80, 30], true)
    });
    for (seq, value) in [(1, "1"), (2, "10")] {
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        let table = brain.expect("ax.elements");
        assert_eq!(table["elements"][0]["value"], value);
        // Only the value changes between capture and the first insert.
        h.tree.borrow_mut()[0].value = Some("10".into());
        let r = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id": format!("c{seq}"), "line": "type #1 \"0\"", "frame_seq": seq,
                    "mode": "background", "element": {"table": table["table"], "n": 1}}]),
        );
        if seq == 1 {
            assert_eq!(r[0]["error"], "stale_target");
            assert!(h.acted.borrow().is_empty());
        } else {
            assert_eq!(r[0]["observed"]["via"], "ax-insert");
            assert_eq!(h.acted.borrow().len(), 1);
        }
    }
}

#[test]
fn several_lines_of_one_turn_add_to_the_same_field() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    h.tree.borrow_mut().push(AxNode {
        role: "field".into(),
        value: Some("".into()),
        ..button("Comment", [20, 20, 80, 30], true)
    });
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let table = brain.expect("ax.elements");
    // The brain sends the next line once the last one is done, always with the list from the start of the turn.
    let mut add = |id: &str, text: &str, now: &str| {
        let line = format!("type #1 {}", json!(text));
        let cmd = json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background",
                         "element": {"table": table["table"], "n": 1}});
        let r = command(&mut brain, &mut c, json!([cmd]));
        h.tree.borrow_mut()[0].value = Some(now.into());
        r[0]["error"].clone()
    };
    let long = "x".repeat(MAX_VALUE_CHARS);
    assert_eq!(add("c1", "Dear team,\n", "Dear team,\r\n"), json!(null));
    assert_eq!(add("c2", "all is well.", "Dear team,\r\nall is well."), json!(null));
    // The list holds only the start of a long text.
    let clipped: String = format!("Dear team,\nall is well.{long}")
        .chars()
        .take(MAX_VALUE_CHARS)
        .collect();
    assert_eq!(add("c3", &long, &clipped), json!(null));
    assert_eq!(add("c4", "Bye", "changed by somebody else"), json!(null));
    assert_eq!(add("c5", "!", "changed by somebody else"), "stale_target");
    assert_eq!(h.acted.borrow().len(), 4);
}

#[test]
fn a_field_that_a_button_empties_takes_the_next_text() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let field = |text: &str| AxNode {
        role: "field".into(),
        value: Some(text.into()),
        ..button("Item", [20, 20, 80, 30], true)
    };
    h.tree
        .borrow_mut()
        .extend([field(""), button("Add", [120, 20, 40, 30], true)]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let table = brain.expect("ax.elements");
    // A line, and what the field holds once the app has taken it.
    for (id, line, n, now, error) in [
        ("c1", "type #1 \"Milk\"", 1, "", json!(null)),
        // The app may still be at it: the next text would replace the first.
        ("c2", "type #1 \"!\"", 1, "Milk", json!("stale_target")),
        ("c3", "press #2", 2, "", json!(null)),
        ("c4", "type #1 \"Eggs\"", 1, "Eggs", json!(null)),
    ] {
        let cmd = json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background",
                         "element": {"table": table["table"], "n": n}});
        let r = command(&mut brain, &mut c, json!([cmd]));
        assert_eq!(r[0]["error"], error, "{line}");
        h.tree.borrow_mut()[0] = field(now);
    }
}

#[test]
fn a_long_field_that_lost_its_end_is_not_typed_into() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let field = |n: usize| AxNode {
        role: "field".into(),
        value: Some("x".repeat(n)),
        ..button("Notes", [20, 20, 80, 30], true)
    };
    h.tree.borrow_mut().push(field(MAX_VALUE_CHARS - 50));
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let table = brain.expect("ax.elements");
    for (id, now, error) in [
        ("c1", MAX_VALUE_CHARS - 50, json!(null)),
        ("c2", MAX_VALUE_CHARS - 60, json!("stale_target")),
        ("c3", MAX_VALUE_CHARS - 1, json!("stale_target")),
    ] {
        h.tree.borrow_mut()[0] = field(now);
        let text = "x".repeat(40);
        let cmd = json!({"cmd_id": id, "line": format!("type #1 {}", json!(text)), "frame_seq": 1,
                         "mode": "background", "element": {"table": table["table"], "n": 1}});
        assert_eq!(command(&mut brain, &mut c, json!([cmd]))[0]["error"], error, "{now}");
    }
}

#[test]
fn a_field_that_goes_back_to_its_old_text_can_be_typed_into_again() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    h.tree.borrow_mut().push(AxNode {
        role: "field".into(),
        value: Some("1".into()),
        ..button("Quantity", [20, 20, 80, 30], true)
    });
    let mut table = json!(null);
    for (id, unchanged) in [("c1", false), ("c2", true)] {
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        let sent = brain.expect("ax.elements");
        assert_eq!(sent["unchanged"] == true, unchanged);
        table = sent["table"].clone();
        // The app takes the text back at once.
        let r = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id": id, "line": "type #1 \"0\"", "frame_seq": 1, "mode": "background",
                    "element": {"table": table, "n": 1}}]),
        );
        assert_eq!(r[0]["observed"]["via"], "ax-insert", "{id}");
    }
    assert_eq!(table, "t1");
}

#[test]
fn typing_rejects_a_lost_value_but_allows_an_initially_unknown_one() {
    for (listed, refreshed, stale) in [
        (None, None, false),
        (None, Some(""), false),
        (None, Some("10"), false),
        (Some(""), Some(""), false),
        (Some(""), Some("10"), true),
        (Some("1"), Some("1"), false),
        (Some("1"), Some(""), true),
        (Some(""), None, true),
        (Some("1"), None, true),
    ] {
        let (mut c, mut brain, h) = session(Mode::Background, true);
        h.tree.borrow_mut().push(AxNode {
            role: "field".into(),
            value: listed.map(String::from),
            ..button("Quantity", [20, 20, 80, 30], true)
        });
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        let table = brain.expect("ax.elements");
        assert_eq!(h.ax_reads.borrow().as_slice(), &[APP]);
        h.tree.borrow_mut()[0].value = refreshed.map(String::from);
        let r = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id": "c1", "line": "type #1 \"0\"", "frame_seq": 1,
                    "mode": "background", "element": {"table": table["table"], "n": 1}}]),
        );
        assert_eq!(h.ax_reads.borrow().as_slice(), &[APP, APP]);
        if stale {
            assert_eq!(r[0]["error"], "stale_target");
            assert!(h.acted.borrow().is_empty());
        } else {
            assert_eq!(r[0]["observed"]["via"], "ax-insert");
            assert_eq!(h.acted.borrow().len(), 1);
        }
    }
}

#[test]
fn a_press_goes_to_the_window_it_was_listed_in() {
    // Two chats of one app, one exactly behind the other.
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let chat = |other: Option<&str>| AxNode {
        role: "window".into(),
        owner: Some(APP),
        rect: [0, 0, 700, 500],
        other_window: other.map(Into::into),
        window: Some(if other.is_some() { 0xA } else { 0xB }),
        children: vec![AxNode {
            window: Some(if other.is_some() { 0xA } else { 0xB }),
            ..button("Send", [600, 300, 80, 30], true)
        }],
        ..Default::default()
    };
    *h.tree.borrow_mut() = vec![chat(None), chat(Some("Ann - Chat"))];
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let table = brain.expect("ax.elements");
    assert_eq!(table["elements"][0]["other_window"], json!(null));
    assert_eq!(table["elements"][1]["other_window"], json!("Ann - Chat"));
    let mut press = |line: &str, n: u32| {
        let line = json!([{"cmd_id": "c1", "line": line, "frame_seq": 1, "mode": "background",
            "element": {"table": "t1", "n": n}}]);
        command(&mut brain, &mut c, line)[0]["error"].take()
    };
    assert_eq!(press("press #2", 2), json!(null));
    assert_eq!(press("press #1", 1), json!(null));
    // Her title changes: still found. Another window in its place: not hers.
    *h.tree.borrow_mut() = vec![chat(Some("(1) Ann - Chat"))];
    assert_eq!(press("press #2", 2), json!(null));
    *h.tree.borrow_mut() = vec![chat(None)];
    assert_eq!(press("press #2", 2), json!("stale_target"));
    let windows: Vec<_> = h.acted_windows.borrow().clone();
    let hers = [Some("Ann - Chat"), None, Some("(1) Ann - Chat")];
    assert_eq!(windows, hers.map(|w| w.map(String::from)));
}

#[test]
fn private_background_session_acts_on_the_target_without_the_pointer() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    h.tree.borrow_mut().extend([
        button("Search", [600, 300, 80, 30], true),
        button("Later", [100, 100, 80, 30], false),
    ]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let meta = brain.expect("media.frame.meta");
    assert_eq!(meta["region"], json!([92.0, 92.0, 816.0, 516.0]));
    assert_eq!(meta["windows"], json!(1));
    let table = brain.expect("ax.elements");
    assert_eq!(table["table"], json!("t1"));
    assert_eq!(table["elements"][0]["title"], json!("Search"));
    assert_eq!(table["elements"][1]["enabled"], json!(false));
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    assert_eq!(brain.expect("ax.elements")["unchanged"], json!(true));

    let el = |n| json!({"table": "t1", "n": n});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "press #1", "frame_seq": 2, "mode": "background", "element": el(1)},
            {"cmd_id": "c2", "line": "type #1 \"Jev\"", "frame_seq": 2, "mode": "background", "element": el(1)},
            {"cmd_id": "c3", "line": "press #2", "frame_seq": 2, "mode": "background", "element": el(2)},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 2, "mode": "background", "element": {"table": "t9", "n": 1}},
            {"cmd_id": "c5", "line": "click 10 10", "frame_seq": 2, "mode": "background"},
        ]),
    );
    assert_eq!(r[0]["observed"]["via"], json!("ax-press"));
    assert_eq!(r[1]["observed"]["via"], json!("ax-insert"));
    assert_eq!(r[2]["error"], json!("element_disabled"));
    assert_eq!(r[3]["error"], json!("stale_target"));
    assert_eq!(r[4]["observed"]["via"], json!("pid-events"));
    assert_eq!(h.acted.borrow().len(), 2);
    assert!(h.posted.borrow().iter().all(|(m, _)| *m == Mode::Background));

    // The element moved: the old table no longer holds.
    h.tree.borrow_mut()[0].rect = [10, 10, 80, 30];
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c6", "line": "press #1", "frame_seq": 2, "mode": "background", "element": el(1)}]),
    );
    assert_eq!(r[0]["error"], json!("stale_target"));
    // Queries answer with the target's elements only.
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    let res = brain.expect("ax.result");
    assert_eq!(res["app"], json!("FixtureApp"));
    assert_eq!(res["elements"].as_array().unwrap().len(), 2);
    assert!(h.ax_reads.borrow().iter().all(|b| *b == APP));
}

fn item_row(id: Option<&str>) -> AxNode {
    let mut remove = button("Remove", [450, 120, 100, 26], true);
    remove.id = Some("remove".into());
    AxNode {
        role: "row".into(),
        owner: Some(APP),
        enabled: true,
        title: Some("Item".into()),
        id: id.map(str::to_owned),
        rect: [20, 100, 550, 60],
        children: vec![remove],
        ..Default::default()
    }
}

#[test]
fn numbered_button_rechecks_its_enclosing_row() {
    for (before, after, child_id, stale) in [
        (Some("A"), Some("B"), "remove", true),
        (Some("A"), None, "remove", true),
        (Some("A"), Some("A"), "remove", false),
        (Some("A"), Some("A"), "other", true),
        (None, Some("B"), "remove", false),
    ] {
        let (mut c, mut brain, h) = session(Mode::Background, true);
        h.tree.borrow_mut().push(item_row(before));
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        let table = brain.expect("ax.elements");
        assert_eq!(table["elements"][0]["id"], json!(before));
        assert_eq!(table["elements"][1]["title"], "Remove");

        let mut row = item_row(after);
        row.children[0].id = Some(child_id.into());
        h.tree.borrow_mut()[0] = row;
        let result = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id":"c1", "line":"press #2", "frame_seq":1, "mode":"background", "element":{"table":"t1","n":2}}]),
        );
        assert_eq!(h.ax_reads.borrow().len(), 2);
        if stale {
            assert_eq!(result[0]["error"], "stale_target", "{before:?} -> {after:?}");
            assert!(h.acted.borrow().is_empty());
        } else {
            assert_eq!(result[0]["observed"]["via"], "ax-press");
            assert_eq!(h.acted.borrow().len(), 1);
        }
    }
}

#[test]
fn nested_button_rechecks_the_rows_around_it() {
    // An inner row's ID can be the same in every outer row.
    for inner_id in [Some("child"), None, Some("")] {
        let (mut c, mut brain, h) = session(Mode::Background, true);
        let mut outer = item_row(Some("A"));
        outer.rect = [10, 80, 580, 100];
        outer.children = vec![item_row(inner_id)];
        h.tree.borrow_mut().push(outer);
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        let table = brain.expect("ax.elements");
        assert_eq!(table["elements"][2]["title"], "Remove");

        h.tree.borrow_mut()[0].id = Some("B".into());
        let result = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id":"c1", "line":"press #3", "frame_seq":1, "mode":"background", "element":{"table":"t1","n":3}}]),
        );
        assert_eq!(h.ax_reads.borrow().len(), 2);
        assert_eq!(result[0]["error"], "stale_target", "inner ID {inner_id:?}");
        assert!(h.acted.borrow().is_empty());
    }
}

/// Items from the top down, each `(name, text in it)` with the same Remove button.
fn items(role: &str, list: &[(&str, &str)]) -> Vec<AxNode> {
    let part = |role: &str, title: &str, rect: [i64; 4]| AxNode {
        role: role.into(),
        ..button(title, rect, true)
    };
    let rows = list.iter().enumerate().map(|(i, (name, text))| {
        let y = 100 + 40 * i as i64;
        AxNode {
            children: vec![
                part("text", text, [30, y + 5, 200, 30]),
                // A table's own cells are "cell" too, named after what is in them.
                AxNode {
                    children: vec![part("button", "Remove", [450, y + 5, 90, 30])],
                    ..part("cell", "Remove", [440, y, 110, 40])
                },
            ],
            ..part(role, name, [20, y, 550, 40])
        }
    });
    rows.collect()
}

#[test]
fn a_numbered_press_stays_with_the_item_it_was_planned_for() {
    let (bob, ada) = (("Bob: invoice", ""), ("Ada: lunch", ""));
    let (one, two, three) = (("Invoice 1", ""), ("Invoice 2", ""), ("Invoice 3", ""));
    // Cut inside a word, one letter earlier with "10%".
    let long = ["9%", "10%"].map(|n| format!("{n} {}", "word ".repeat(45)));
    let one_more = [("Invoice 0", ""), one, two, three];
    // The press is planned for the first item before; `pressed`: it still lands.
    for (before, after, pressed) in [
        (vec![bob, ada], vec![bob, ada], true),
        (vec![bob], vec![ada, bob], false),
        (vec![bob, ada], vec![ada], false),
        (vec![bob], vec![ada], false),
        // An item without a name of its own: the text in it tells.
        (vec![("", "Bob")], vec![("", "Ada")], false),
        (vec![("App.Mail", "Bob")], vec![("App.Mail", "Ada")], false),
        // Only numbers changed: a count or a clock in the same item.
        (vec![("file.zip", "43%")], vec![("file.zip", "44.5%")], true),
        (vec![(&long[0], "")], vec![(&long[1], "")], true),
        (
            vec![("Bob, 2 min ago", ""), ada],
            vec![("Bob, 3 min ago", ""), ada],
            true,
        ),
        // Not so when the numbers tell the items apart and the list moved.
        (vec![one, two, three], one_more.to_vec(), false),
        (vec![one, two, three], vec![two, three], false),
        // Nothing was known about the item: as before.
        (vec![("", "")], vec![ada], true),
    ] {
        for role in ["row", "cell"] {
            let (mut c, mut brain, h) = session(Mode::Background, true);
            *h.tree.borrow_mut() = items(role, &before);
            assert!(c.capture_once().unwrap());
            brain.expect("media");
            brain.expect("media.frame.meta");
            let table = brain.expect("ax.elements");
            let elements = table["elements"].as_array().unwrap();
            let remove = elements.iter().find(|e| e["role"] == "button").unwrap();
            assert_eq!(remove["y"], 105);
            let n = &remove["n"];
            *h.tree.borrow_mut() = items(role, &after);
            let result = command(
                &mut brain,
                &mut c,
                json!([{"cmd_id": "c1", "line": format!("press #{n}"), "frame_seq": 1, "mode": "background",
                        "element": {"table": "t1", "n": n}}]),
            );
            let error = if pressed { Value::Null } else { json!("stale_target") };
            assert_eq!(result[0]["error"], error, "{role}: {before:?} -> {after:?}");
            assert_eq!(h.acted.borrow().len(), usize::from(pressed));
        }
    }
}

#[test]
fn a_numbered_press_lands_while_a_number_in_its_item_keeps_changing() {
    let other: Vec<AxNode> = (0..160)
        .map(|i| {
            let mut text = button(&format!("line {i}"), [10, 1 + i / 2, 5, 5], true);
            text.role = "text".into();
            text
        })
        .collect();
    // With and without the count among the elements the model is given.
    for more in [vec![], other] {
        let screen = |n: usize| [items("row", &[("Bob", &format!("{n} unread"))]), more.clone()].concat();
        let (mut c, mut brain, h) = session(Mode::Background, true);
        *h.tree.borrow_mut() = screen(9);
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        let table = brain.expect("ax.elements");
        let elements = table["elements"].as_array().unwrap();
        let n = &elements.iter().find(|e| e["role"] == "button").unwrap()["n"];
        // The model needs 20 pictures to answer.
        for i in 10..30 {
            *h.tree.borrow_mut() = screen(i);
            assert!(c.capture_once().unwrap());
            brain.expect("media");
            brain.expect("media.frame.meta");
            brain.expect("ax.elements");
        }
        let result = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id": "c1", "line": format!("press #{n}"), "frame_seq": 21, "mode": "background",
                    "element": {"table": table["table"], "n": n}}]),
        );
        assert_eq!(result[0]["error"], Value::Null, "{} elements", elements.len());
        assert_eq!(h.acted.borrow().len(), 1);
    }
}

#[test]
fn a_numbered_press_is_refused_when_the_button_left_its_item() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let row = item_row(Some("A"));
    h.tree.borrow_mut().push(row.clone());
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    brain.expect("ax.elements");
    // The same button, in no item any more.
    *h.tree.borrow_mut() = row.children;
    let result = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id":"c1", "line":"press #2", "frame_seq":1, "mode":"background", "element":{"table":"t1","n":2}}]),
    );
    assert_eq!(result[0]["error"], "stale_target");
    assert!(h.acted.borrow().is_empty());
}

#[test]
fn a_branch_that_opens_does_not_change_the_tree_item_above_it() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let mut branch = item_row(None);
    h.tree.borrow_mut().push(branch.clone());
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    brain.expect("ax.elements");
    let mut inner = items("row", &[("Inner", "text")]);
    branch.children.append(&mut inner);
    h.tree.borrow_mut()[0] = branch;
    let result = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id":"c1", "line":"press #2", "frame_seq":1, "mode":"background", "element":{"table":"t1","n":2}}]),
    );
    assert_eq!(result[0]["observed"]["via"], "ax-press");
}

#[test]
fn changing_only_a_local_row_id_issues_a_fresh_table() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let mut row = item_row(Some("A"));
    // Only the button is in frame. Its row's centre is outside the capture.
    row.rect = [20, 100, 4000, 60];
    h.tree.borrow_mut().push(row);
    let mut capture = || {
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        brain.expect("ax.elements")
    };
    let first = capture();
    assert_eq!(first["elements"].as_array().unwrap().len(), 1);
    assert_eq!(first["elements"][0]["title"], "Remove");
    assert_eq!(capture()["unchanged"], true);
    h.tree.borrow_mut()[0].id = Some("B".into());
    let next = capture();
    assert_ne!(first["table"], next["table"]);
    assert_eq!(first["elements"], next["elements"]);
    assert_eq!(capture()["unchanged"], true);
}

#[test]
fn a_press_planned_on_an_old_list_still_lands_while_a_song_plays() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    for second in 0..=60 {
        let mut position = button("Position", [100, 400, 400, 20], true);
        position.value = Some(format!("0:{second:02}"));
        *h.tree.borrow_mut() = vec![button("Pause", [600, 300, 80, 30], true), position];
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        assert_eq!(brain.expect("ax.elements")["table"], json!(format!("t{}", second + 1)));
    }
    let press = json!([{"cmd_id": "c1", "line": "press #1", "frame_seq": 60, "mode": "background",
        "element": {"table": "t1", "n": 1}}]);
    assert_eq!(
        command(&mut brain, &mut c, press.clone())[0]["observed"]["via"],
        "ax-press"
    );
    // Gone from the app: refused, however new the list.
    h.tree.borrow_mut().remove(0);
    assert_eq!(command(&mut brain, &mut c, press)[0]["error"], "stale_target");
    assert_eq!(h.acted.borrow().len(), 1);
}

#[test]
fn a_frozen_app_keeps_its_controls_for_the_same_picture_only() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    h.tree.borrow_mut().push(button("Search", [600, 300, 80, 30], true));
    let look = |c: &mut _, brain: &mut Brain| {
        assert!(Client::capture_once(c).unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
    };
    let table = |c: &mut _, brain: &mut Brain| {
        look(c, brain);
        brain.expect("ax.elements")
    };
    // Frozen from the start: no list, which is not the same as no controls.
    *h.frozen.borrow_mut() = true;
    look(&mut c, &mut brain);
    assert!(brain.idle());
    *h.frozen.borrow_mut() = false;
    assert_eq!(table(&mut c, &mut brain)["elements"][0]["title"], json!("Search"));
    let line = json!([{"cmd_id": "c1", "line": "press #1", "frame_seq": 1, "mode": "background",
        "element": {"table": "t1", "n": 1}}]);

    *h.frozen.borrow_mut() = true;
    assert_eq!(table(&mut c, &mut brain)["unchanged"], json!(true));
    let r = command(&mut brain, &mut c, line.clone());
    assert_eq!(r[0]["error"], json!("app_not_responding: the app does not answer"));
    assert!(h.acted.borrow().is_empty());

    // It still paints: the old names must not lie on the new picture.
    let old = std::mem::replace(&mut *h.jpeg.borrow_mut(), b"another picture".to_vec());
    look(&mut c, &mut brain);
    assert!(brain.idle());
    *h.jpeg.borrow_mut() = old;
    assert_eq!(table(&mut c, &mut brain)["unchanged"], json!(true));

    *h.frozen.borrow_mut() = false;
    assert_eq!(table(&mut c, &mut brain)["unchanged"], json!(true));
    let r = command(&mut brain, &mut c, line);
    assert_eq!(r[0]["observed"]["via"], json!("ax-press"));
}

#[test]
fn an_element_command_cannot_follow_an_ok_button_into_another_dialog() {
    let tree = |dialog: Option<&str>, x| {
        let ok = button("OK", [x, 300, 80, 30], true);
        match dialog {
            Some(title) => AxNode {
                role: "window".into(),
                title: Some(title.into()),
                owner: Some(APP),
                rect: [0, 0, 800, 480],
                dialog: true,
                children: vec![ok],
                ..Default::default()
            },
            None => ok,
        }
    };
    let open = Some("Open document?");
    let discard = Some("Discard changes?");
    for (before, after, x, stale) in [
        (open, open, 600, false),
        (open, open, 605, true),
        (open, discard, 600, true),
        (None, discard, 600, true),
        (open, None, 600, true),
    ] {
        let (mut c, mut brain, h) = session(Mode::Background, true);
        h.tree.borrow_mut().push(tree(before, 600));
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        let table = brain.expect("ax.elements");
        assert_eq!(table["elements"][0]["dialog"], json!(before));

        h.tree.borrow_mut()[0] = tree(after, x);
        let result = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id": "c1", "line": "press #1", "frame_seq": 1, "mode": "background",
                    "element": {"table": table["table"], "n": 1}}]),
        );
        if stale {
            assert_eq!(result[0]["error"], "stale_target", "{before:?} -> {after:?}");
            assert!(h.acted.borrow().is_empty());
            assert!(h.posted.borrow().is_empty());
            assert!(!c.stopped());
        } else {
            assert_eq!(result[0]["observed"]["via"], "ax-press");
            assert_eq!(h.acted.borrow().len(), 1);
        }
    }
}

#[test]
fn background_refuses_focus_stealing_element_lines_and_says_why() {
    // #747: in Background mode a focus line, or a press on a text field (which
    // focuses it), would pull the target to the front. The client refuses it
    // before the backend is called, and the refusal goes back to the brain as
    // a failed result with a reason, never dropped.
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let field = AxNode {
        role: "field".into(),
        title: Some("Name".into()),
        enabled: true,
        owner: Some(APP),
        rect: [300, 400, 200, 30],
        ..Default::default()
    };
    h.tree
        .borrow_mut()
        .extend([button("Search", [600, 300, 80, 30], true), field]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let table = brain.expect("ax.elements");
    assert_eq!(table["elements"][0]["title"], json!("Search"));
    assert_eq!(table["elements"][1]["role"], json!("field"));

    let el = |n| json!({"table": "t1", "n": n});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "focus #1", "frame_seq": 1, "mode": "background", "element": el(1)},
            {"cmd_id": "c2", "line": "press #2", "frame_seq": 1, "mode": "background", "element": el(2)},
            {"cmd_id": "c3", "line": "focus #2", "frame_seq": 1, "mode": "background", "element": el(2)},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 1, "mode": "background", "element": el(1)},
            {"cmd_id": "c5", "line": "type #2 \"Ada\"", "frame_seq": 1, "mode": "background", "element": el(2)},
        ]),
    );
    assert_eq!(r.len(), 5, "every line gets a result: {r:?}");
    for (i, id) in ["c1", "c2", "c3"].iter().enumerate() {
        assert_eq!(r[i]["cmd_id"], json!(id));
        assert_eq!(r[i]["ok"], json!(false), "{id} is refused: {}", r[i]);
        let why = r[i]["error"].as_str().expect("a refusal carries its reason");
        assert!(why.starts_with("background_focus: "), "{why}");
        assert!(why.contains("Drive mode"), "the reason says what to do instead: {why}");
    }
    // Pressing a button and typing into a field still run in Background.
    assert_eq!(r[3]["observed"]["via"], json!("ax-press"));
    assert_eq!(r[4]["observed"]["via"], json!("ax-insert"));
    let acted = h.acted.borrow();
    assert_eq!(acted.len(), 2, "the refused lines never reached the backend: {acted:?}");
    assert!(acted.iter().all(|(_, a)| *a != AxAction::Focus));
}

/// Element lines when two controls share a role, names and frame: the row
/// cannot say which one it means, so nothing is acted on.
mod twin_elements {
    use super::*;
    use freefall_client_core::backend::Accessibility;
    use std::{cell::RefCell, rc::Rc};

    const TWINS: &str = "off_target_element: more than one element matches";

    type Tree = Rc<RefCell<Vec<AxNode>>>;
    type Acted = Rc<RefCell<Vec<AxElement>>>;

    /// A scripted tree that keeps the whole element each action was given,
    /// so a test can tell which of two same-named controls was reached.
    struct Ax(Tree, Acted);

    impl Accessibility for Ax {
        fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
            Ok(self.0.borrow().clone())
        }
        fn act(&mut self, _: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
            self.1.borrow_mut().push(element.clone());
            Ok(match action {
                AxAction::Press => "ax-press",
                AxAction::Focus => "ax-focus",
                AxAction::Insert(_) => "ax-insert",
                AxAction::Replace(_) => "ax-value",
            })
        }
    }

    struct Outcome {
        result: Value,
        error: String,
        acted: Vec<AxElement>,
        posted: usize,
        hints: usize,
    }

    /// Sends the table for `before`, swaps in `after`, then runs one element
    /// line against row `n` of the table the brain was sent.
    fn run(mode: Mode, before: Vec<AxNode>, after: Option<Vec<AxNode>>, line: &str, n: u32) -> Outcome {
        let tree: Tree = Rc::new(RefCell::new(before));
        let acted = Acted::default();
        let (client_end, brain_end) = mem_pair();
        let (mut backends, h) = fakes::backends(Some(APP));
        backends.ax = Box::new(Ax(tree.clone(), acted.clone()));
        let mut cfg = ClientConfig::new("freefall-test/0.1");
        cfg.mode = mode;
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
        let mut brain = Brain(brain_end);
        brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
        let mut c = Client::new(cfg, client_end, backends);
        c.start(T).unwrap();
        brain.expect("session.create");
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        let table = brain.expect("ax.elements");
        if let Some(after) = after {
            *tree.borrow_mut() = after;
        }
        let r = command(
            &mut brain,
            &mut c,
            json!([{
                "cmd_id": "c1",
                "line": line,
                "frame_seq": 1,
                "mode": mode.as_str(),
                "element": {"table": table["table"], "n": n},
            }]),
        );
        assert_eq!(r.len(), 1, "the line gets one result: {r:?}");
        Outcome {
            error: r[0]["error"].as_str().unwrap_or_default().to_string(),
            result: r[0].clone(),
            acted: acted.borrow().clone(),
            posted: h.posted.borrow().len(),
            hints: c.refusal_hints().count(),
        }
    }

    fn node(role: &str, x: i64) -> AxNode {
        AxNode {
            role: role.into(),
            title: Some("Search".into()),
            enabled: true,
            owner: Some(APP),
            rect: [x, 300, 80, 30],
            ..Default::default()
        }
    }

    fn edit(mut n: AxNode, change: impl FnOnce(&mut AxNode)) -> AxNode {
        change(&mut n);
        n
    }

    fn window(child: AxNode) -> AxNode {
        AxNode {
            role: "window".into(),
            title: Some("Notes".into()),
            enabled: true,
            owner: Some(APP),
            rect: [0, 0, 800, 500],
            children: vec![child],
            ..Default::default()
        }
    }

    fn refused(o: &Outcome, error: &str, what: &str) {
        assert_eq!(o.result["ok"], json!(false), "{what}: {}", o.result);
        assert_eq!(o.error, error, "{what}");
        assert!(o.result.get("observed").is_none(), "{what}: {}", o.result);
        assert!(o.acted.is_empty(), "{what}: acted on {:?}", o.acted);
        assert_eq!((o.posted, o.hints), (0, 0), "{what}");
    }

    #[test]
    fn a_row_with_a_twin_is_refused_and_nothing_is_acted_on() {
        for (role, verb) in [("button", "press"), ("field", "type"), ("button", "focus")] {
            let one = || node(role, 600);
            let layouts = [
                ("the same frame", vec![one(), one()]),
                ("one pixel apart", vec![one(), node(role, 601)]),
                // Two windows alike in every way are still two controls.
                ("in two windows", vec![window(one()), window(one())]),
                (
                    "the second one disabled",
                    vec![one(), edit(one(), |n| n.enabled = false)],
                ),
                (
                    "the first one disabled",
                    vec![edit(one(), |n| n.enabled = false), one()],
                ),
            ];
            for (layout, tree) in layouts {
                for n in [1, 2] {
                    let line = match verb {
                        "type" => format!("type #{n} \"X\""),
                        _ => format!("{verb} #{n}"),
                    };
                    let o = run(Mode::Background, tree.clone(), None, &line, n);
                    refused(&o, TWINS, &format!("{role} twins, {layout}: {line}"));
                }
            }
        }
    }

    #[test]
    fn a_twin_that_came_or_went_since_the_table_is_refused() {
        let one = || node("button", 600);
        let inside = edit(one(), |n| n.children.push(one()));
        let cases = [
            ("a twin appeared", vec![one()], vec![one(), one()], 1, TWINS),
            (
                "a twin appeared inside the control",
                vec![one()],
                vec![inside],
                1,
                TWINS,
            ),
            // The control that is left may be either of the two rows.
            ("the second row's twin left", vec![one(), one()], vec![one()], 2, TWINS),
            ("the first row's twin left", vec![one(), one()], vec![one()], 1, TWINS),
            ("both left", vec![one(), one()], vec![], 2, "stale_target"),
            (
                "both moved away",
                vec![one(), one()],
                vec![node("button", 640), node("button", 640)],
                1,
                "stale_target",
            ),
        ];
        for (what, before, after, n, error) in cases {
            let o = run(Mode::Background, before, Some(after), &format!("press #{n}"), n);
            refused(&o, error, what);
        }
    }

    #[test]
    fn dry_run_refuses_a_twin_and_still_plans_a_lone_control() {
        let one = || node("button", 600);
        let o = run(Mode::DryRun, vec![one(), one()], None, "press #2", 2);
        refused(&o, TWINS, "dry-run on a twin");
        let o = run(Mode::DryRun, vec![one()], None, "press #1", 1);
        assert_eq!(o.result["observed"]["via"], json!("dry-run"), "{}", o.result);
        assert_eq!(o.result["observed"]["planned"], json!(["ax press #1"]));
        assert!(o.acted.is_empty() && o.posted == 0);
    }

    #[test]
    fn controls_that_can_be_told_apart_still_act_on_the_right_one() {
        let one = || node("button", 600);
        let other_app = TargetBinding {
            pid: APP.pid + 1,
            start_time: 1,
        };
        // (what tells them apart, the second control, the row to press)
        let cases: [(&str, AxNode, u32); 9] = [
            ("two pixels apart", node("button", 602), 2),
            ("two pixels apart, asking for the first", node("button", 602), 1),
            ("another id", edit(one(), |n| n.id = Some("go".into())), 2),
            ("another title", edit(one(), |n| n.title = Some("Filter".into())), 2),
            ("another label", edit(one(), |n| n.label = Some("Find".into())), 2),
            (
                "another placeholder",
                edit(one(), |n| n.placeholder = Some("Words".into())),
                2,
            ),
            ("another role", node("checkbox", 600), 2),
            // Neither of these is listed, so the table has the one row.
            ("in another app", edit(one(), |n| n.owner = Some(other_app)), 1),
            ("a secure field", edit(one(), |n| n.secure = true), 1),
        ];
        for (what, second, n) in cases {
            let want = if n == 2 { second.clone() } else { one() };
            let o = run(Mode::Background, vec![one(), second], None, &format!("press #{n}"), n);
            assert_eq!(o.result["observed"]["via"], json!("ax-press"), "{what}: {}", o.result);
            assert_eq!(o.acted.len(), 1, "{what}");
            let got = &o.acted[0];
            assert_eq!(
                (&got.role, &got.title, &got.label, &got.placeholder, &got.id, got.x),
                (
                    &want.role,
                    &want.title,
                    &want.label,
                    &want.placeholder,
                    &want.id,
                    want.rect[0]
                ),
                "{what}"
            );
            assert_eq!(got.n, Some(n), "{what}");
        }
    }

    #[test]
    fn a_lone_control_keeps_its_one_pixel_tolerance_and_its_other_refusals() {
        let one = || node("button", 600);
        let filter = |x| edit(node("button", x), |n| n.title = Some("Filter".into()));
        // A neighbour with another name does not make the target a twin.
        let o = run(
            Mode::Background,
            vec![one(), filter(600)],
            Some(vec![node("button", 601), filter(601)]),
            "press #1",
            1,
        );
        assert_eq!(o.result["observed"]["via"], json!("ax-press"), "{}", o.result);
        assert_eq!(
            (o.acted.len(), o.acted[0].title.as_deref(), o.acted[0].x),
            (1, Some("Search"), 601)
        );
        let o = run(
            Mode::Background,
            vec![one()],
            Some(vec![node("button", 602)]),
            "press #1",
            1,
        );
        refused(&o, "stale_target", "moved two pixels");
        let disabled = edit(node("button", 602), |n| n.enabled = false);
        let o = run(Mode::Background, vec![one(), disabled], None, "press #2", 2);
        refused(
            &o,
            "element_disabled",
            "a disabled control two pixels from an enabled one",
        );
        let o = run(Mode::Background, vec![node("field", 600)], None, "focus #1", 1);
        assert!(o.error.starts_with("background_focus: "), "{}", o.error);
        assert!(o.acted.is_empty());
    }
}

#[test]
fn private_capture_stops_for_good_when_the_pid_is_reused() {
    let (mut c, mut brain, h) = session(Mode::DryRun, true);
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    h.alive.borrow_mut().insert(APP.pid, 999); // same pid, another process
    assert!(!c.capture_once().unwrap());
    h.alive.borrow_mut().insert(APP.pid, APP.start_time);
    assert!(!c.capture_once().unwrap(), "latched");
    assert!(brain.idle(), "nothing sent after the guard tripped");
    assert_eq!(*h.grabs.borrow(), 2);
    assert!(c.log.iter().any(|l| l.contains("pid was reused")));
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "type \"hello\"", "seq": 1, "mode": "dry-run"}]),
    );
    assert_eq!(r[0]["error"], json!("stale_target"));
}

#[test]
fn escape_twice_silences_the_live_voice_at_once() {
    // The speaker sink owns its stream and queue: dropping it stops both.
    struct Dropped(std::rc::Rc<std::cell::Cell<bool>>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }
    let (mut c, mut brain, _h) = session(Mode::DryRun, false);
    let gone = std::rc::Rc::new(std::cell::Cell::new(false));
    let played = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let (flag, count) = (Dropped(gone.clone()), played.clone());
    c.set_speaker(Box::new(move |sound: Sound<'_>| {
        let _keep = &flag;
        if let Sound::Play(pcm) = sound {
            count.set(count.get() + pcm.len());
        }
    }));
    let voice = |c: &mut Client<MemTransport>, brain: &mut Brain| {
        brain
            .0
            .send_binary(media::encode(media::MediaKind::VoiceOut, 0.0, 1, &[1, 0, 2, 0]))
            .unwrap();
        c.pump(T).unwrap();
    };
    voice(&mut c, &mut brain);
    assert_eq!(played.get(), 4, "voice plays before the stop");
    assert_eq!(c.on_user_event(esc(1.0)).unwrap(), Decision::Ignore);
    assert!(!gone.get());
    assert_eq!(c.on_user_event(esc(1.4)).unwrap(), Decision::KillAll);
    assert!(gone.get(), "Esc twice lets go of the speaker and what it had queued");
    voice(&mut c, &mut brain);
    assert_eq!(played.get(), 4, "nothing is played after the stop");
}

/// What a speaker was asked, in order.
type Asked = std::rc::Rc<std::cell::RefCell<Vec<i32>>>;

/// A session whose speaker writes down what it is asked: the first byte of
/// each voice frame, or -1 for a hush. -2: the speaker was let go.
fn heard() -> (Client<MemTransport>, Brain, Asked) {
    struct Speaker(Asked);
    impl Drop for Speaker {
        fn drop(&mut self) {
            self.0.borrow_mut().push(-2);
        }
    }
    let (mut c, brain, _h) = session(Mode::DryRun, false);
    let asked = Asked::default();
    let speaker = Speaker(asked.clone());
    c.set_speaker(Box::new(move |sound: Sound<'_>| {
        speaker.0.borrow_mut().push(match sound {
            Sound::Play(pcm) => pcm[0].into(),
            Sound::Hush => -1,
        });
    }));
    (c, brain, asked)
}

fn voice(c: &mut Client<MemTransport>, brain: &mut Brain, first: u8) {
    let frame = media::encode(media::MediaKind::VoiceOut, 0.0, 1, &[first, 0]);
    brain.0.send_binary(frame).unwrap();
    c.pump(T).unwrap();
}

#[test]
fn talking_over_the_live_voice_drops_the_rest_of_that_reply_only() {
    let (mut c, mut brain, asked) = heard();
    voice(&mut c, &mut brain, 1);
    // The user makes a sound while nothing was interrupted: it plays on.
    brain.say("live.activity", json!({"who": "user", "active": true}));
    c.pump(T).unwrap();
    voice(&mut c, &mut brain, 2);
    assert_eq!(*asked.borrow(), [1, 2]);
    brain.say(
        "live.activity",
        json!({"who": "agent", "active": false, "interrupted": true}),
    );
    c.pump(T).unwrap();
    voice(&mut c, &mut brain, 3);
    assert_eq!(*asked.borrow(), [1, 2, -1, 3], "the next reply is heard");
}

#[test]
fn stopping_live_silences_it_before_the_brain_answers() {
    let (mut c, mut brain, asked) = heard();
    voice(&mut c, &mut brain, 1);
    c.live_stop().unwrap();
    assert_eq!(*asked.borrow(), [1, -2]);
    brain.expect("live.stop");
    voice(&mut c, &mut brain, 2);
    assert_eq!(*asked.borrow(), [1, -2], "a late frame is not played");
}

#[test]
fn escape_twice_nacks_and_stops_every_later_command() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    let esc = |t| UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    assert_eq!(c.on_user_event(esc(1.0)).unwrap(), Decision::Ignore);
    assert_eq!(c.on_user_event(esc(1.4)).unwrap(), Decision::KillAll);
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "escape", "cmd_ids": [], "released": []})
    );
    assert!(c.stopped());
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1, "mode": "background"}]),
    );
    assert_eq!(r[0]["ok"], json!(false));
    assert!(h.posted.borrow().is_empty());
    assert!(!c.capture_once().unwrap());
}

#[test]
fn guide_mode_refuses_every_acting_command_and_posts_nothing() {
    let (mut c, mut brain, h) = session(Mode::Guide, true);
    h.tree.borrow_mut().push(button("Search", [600, 300, 80, 30], true));
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    let el = json!({"table": "t1", "n": 1});
    // A brain (buggy or compromised) sending acting lines in guide: every one refused here.
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c2", "line": "press return", "frame_seq": 1},
            {"cmd_id": "c3", "line": "type \"hi\"", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 1, "mode": "guide", "element": el},
            {"cmd_id": "c5", "line": "focus #1", "frame_seq": 1, "mode": "guide", "element": el},
            {"cmd_id": "c6", "line": "scroll 10 10 0 3", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c7", "line": "say \"It is the blue button\"", "frame_seq": 1, "mode": "guide"},
        ]),
    );
    for res in &r[..6] {
        assert_eq!(res["ok"], json!(false), "{res}");
        assert_eq!(res["error"], json!("bad_command: guide mode never acts"), "{res}");
    }
    assert_eq!(r[6]["observed"]["via"], json!("noop"), "say is not input");
    assert!(h.posted.borrow().is_empty(), "nothing posted in guide");
    assert!(h.acted.borrow().is_empty(), "no accessibility action in guide");
}

#[test]
fn windows_private_session_announces_the_selected_display_before_the_first_frame() {
    use freefall_client_core::backend::{Capture, Frame};
    use freefall_client_core::privacy::{CapturePlan, WindowInfo};

    struct Screens(fakes::FakeCapture);

    impl Capture for Screens {
        fn displays(&self) -> Vec<DisplayInfo> {
            let screen = |id, origin| DisplayInfo {
                id,
                origin,
                ..self.0.display.clone()
            };
            vec![
                screen(1, [0.0, 0.0]),
                screen(3, [1280.0, 0.0]),
                screen(7, [-1280.0, -200.0]),
            ]
        }
        fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
            let d = self.displays().into_iter().find(|d| d.id == display)?;
            Some([d.origin[0], d.origin[1], d.width_pt, d.height_pt])
        }
        fn windows(&self) -> Vec<WindowInfo> {
            vec![WindowInfo {
                owner: APP,
                rect: [-1280.0, -200.0, 1280.0, 800.0],
                on_screen: true,
            }]
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.0.grab(display, plan)
        }
    }

    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "test"}));
    let (mut backends, h) = fakes::backends(Some(APP));
    backends.capture = Box::new(Screens(fakes::FakeCapture {
        owner: Some(APP),
        ..Default::default()
    }));
    let mut cfg = ClientConfig::new("freefall-windows/0.1");
    cfg.scope = CaptureScope::Private {
        display: 7,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    let create: SessionCreate = serde_json::from_value(brain.expect("session.create")).unwrap();
    assert_eq!(create.displays.iter().map(|d| d.id).collect::<Vec<_>>(), [7, 1, 3]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let meta = brain.expect("media.frame.meta");
    assert_eq!(meta["display"], 7);
    assert_eq!(meta["region"], json!([-1280.0, -200.0, 1280.0, 800.0]));
    brain.expect("ax.elements");
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "p", "line": "click 10 10", "frame_seq": 1, "mode": "dry-run"}]),
    );
    assert_eq!(r[0]["observed"]["planned"][0], "mouse_move -1269.5 -189.5");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn each_capture_cycle_reads_the_live_display_layout() {
    // Public #748: a monitor moved after startup. The session refreshes the
    // layout before it reads bounds, so the frame's region follows the
    // monitor instead of the startup coordinates (Private mode found no
    // target window there before).
    use freefall_client_core::backend::{Capture, Frame};
    use freefall_client_core::privacy::{CapturePlan, WindowInfo};
    use std::cell::Cell;
    use std::rc::Rc;

    struct Moving {
        inner: fakes::FakeCapture,
        /// Where the OS has the monitor now; `live` catches up on refresh.
        os: Rc<Cell<[f64; 2]>>,
        live: [f64; 2],
    }

    impl Capture for Moving {
        fn refresh(&mut self) {
            self.live = self.os.get();
        }
        fn displays(&self) -> Vec<DisplayInfo> {
            vec![DisplayInfo {
                origin: self.live,
                ..self.inner.display.clone()
            }]
        }
        fn display_bounds(&self, _display: u32) -> Option<[f64; 4]> {
            let d = &self.inner.display;
            Some([self.live[0], self.live[1], d.width_pt, d.height_pt])
        }
        fn windows(&self) -> Vec<WindowInfo> {
            // Windows are always read live, as on Windows.
            let o = self.os.get();
            vec![WindowInfo {
                owner: APP,
                rect: [o[0] + 10.0, o[1] + 10.0, 400.0, 300.0],
                on_screen: true,
            }]
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.inner.grab(display, plan)
        }
    }

    let os = Rc::new(Cell::new([0.0, 0.0]));
    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "test"}));
    let (mut backends, _h) = fakes::backends(Some(APP));
    backends.capture = Box::new(Moving {
        inner: fakes::FakeCapture {
            owner: Some(APP),
            ..Default::default()
        },
        os: os.clone(),
        live: [0.0, 0.0],
    });
    let mut cfg = ClientConfig::new("freefall-windows/0.1");
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    assert_eq!(
        brain.expect("media.frame.meta")["region"],
        json!([2.0, 2.0, 416.0, 316.0])
    );
    brain.expect("ax.elements");

    // The user moves the monitor 1280 points right and 200 down. The
    // window keeps its place on it; the region (8 points of padding)
    // follows.
    os.set([1280.0, 200.0]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    assert_eq!(
        brain.expect("media.frame.meta")["region"],
        json!([1282.0, 202.0, 416.0, 316.0])
    );
}

/// A display that moves between the frame a pointer line names and the line
/// itself. A frame's pixels map to the screen through the display bounds it
/// was captured with; once the live layout differs, the same pixels are
/// another place, so the line is refused whole. Keys, holds and releases
/// carry no point and go on.
mod moved_display {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use freefall_client_core::backend::{Capture, Frame};
    use freefall_client_core::privacy::{CapturePlan, WindowInfo};

    use super::*;

    /// Where the display starts (the left monitor of public #748) and where
    /// the user moves it: 156 points up.
    const BEFORE: [f64; 2] = [-1280.0, 156.0];
    const AFTER: [f64; 2] = [-1280.0, 0.0];
    /// Private mode's app window, from the display's corner.
    const WINDOW: [f64; 4] = [10.0, 10.0, 400.0, 300.0];

    /// One 1280x800 display. `os` is where the OS has it now; `live` catches
    /// up on `refresh`, like the Windows backend's layout. `reads` counts
    /// every look at the layout.
    struct Display {
        inner: fakes::FakeCapture,
        os: Rc<Cell<[f64; 2]>>,
        live: [f64; 2],
        /// The target's windows from the display's corner, topmost first.
        windows: Rc<RefCell<Vec<[f64; 4]>>>,
        reads: Rc<Cell<u32>>,
    }

    impl Display {
        fn read(&self) {
            self.reads.set(self.reads.get() + 1);
        }
    }

    impl Capture for Display {
        fn refresh(&mut self) {
            self.read();
            self.live = self.os.get();
        }
        fn displays(&self) -> Vec<DisplayInfo> {
            self.read();
            vec![DisplayInfo {
                origin: self.live,
                ..self.inner.display.clone()
            }]
        }
        fn display_bounds(&self, _display: u32) -> Option<[f64; 4]> {
            self.read();
            let d = &self.inner.display;
            Some([self.live[0], self.live[1], d.width_pt, d.height_pt])
        }
        fn windows(&self) -> Vec<WindowInfo> {
            // Read live, as on Windows; the target's window moves with its display.
            let o = self.os.get();
            let Some(owner) = self.inner.owner else {
                return Vec::new();
            };
            let window = |r: &[f64; 4]| WindowInfo {
                owner,
                rect: [o[0] + r[0], o[1] + r[1], r[2], r[3]],
                on_screen: true,
            };
            self.windows.borrow().iter().map(window).collect()
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.inner.grab(display, plan)
        }
    }

    struct Moved {
        c: Client<MemTransport>,
        brain: Brain,
        h: FakeHandles,
        os: Rc<Cell<[f64; 2]>>,
        windows: Rc<RefCell<Vec<[f64; 4]>>>,
        reads: Rc<Cell<u32>>,
    }

    /// A session on that display: full screen, or Private on `APP`.
    fn session(mode: Mode, private: bool) -> Moved {
        let os = Rc::new(Cell::new(BEFORE));
        let windows = Rc::new(RefCell::new(vec![WINDOW]));
        let reads = Rc::new(Cell::new(0));
        let (client_end, brain_end) = mem_pair();
        let (mut backends, h) = fakes::backends(private.then_some(APP));
        backends.capture = Box::new(Display {
            inner: fakes::FakeCapture {
                owner: private.then_some(APP),
                ..Default::default()
            },
            os: os.clone(),
            live: BEFORE,
            windows: windows.clone(),
            reads: reads.clone(),
        });
        let mut cfg = ClientConfig::new("freefall-windows/0.1");
        cfg.mode = mode;
        cfg.drive_consent = true;
        if private {
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: APP,
                name: "FixtureApp".into(),
            };
        }
        let mut brain = Brain(brain_end);
        brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
        let mut c = Client::new(cfg, client_end, backends);
        c.start(T).unwrap();
        brain.expect("session.create");
        Moved {
            c,
            brain,
            h,
            os,
            windows,
            reads,
        }
    }

    impl Moved {
        /// Capture one frame; its seq.
        fn frame(&mut self) -> u64 {
            assert!(self.c.capture_once().unwrap());
            self.brain.expect("media");
            let seq = self.brain.expect(ev::FRAME_META)["seq"].as_u64().unwrap();
            while !self.brain.idle() {}
            seq
        }

        /// Run `lines` as one batch that names frame `seq`; the results.
        fn run(&mut self, seq: u64, lines: &[&str]) -> Vec<Value> {
            let cmds: Vec<Value> = lines
                .iter()
                .enumerate()
                .map(|(i, line)| json!({"cmd_id": format!("c{i}"), "line": line, "frame_seq": seq}))
                .collect();
            command(&mut self.brain, &mut self.c, json!(cmds))
        }

        fn posted(&self) -> Vec<String> {
            self.h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect()
        }
    }

    const POINTER_LINES: [&str; 5] = [
        "move 640 400",
        "click 640 400",
        "double 640 400",
        "drag 100 100 900 600",
        "scroll 640 400 0 -3",
    ];

    #[test]
    fn a_pointer_line_on_a_frame_from_before_the_move_is_refused_whole() {
        // Before: `click 640 400` on frame 1 went to y 556.5, where frame 1's
        // pixel used to be, 156 points below it now, and was acknowledged.
        for newer_frame in [false, true] {
            for line in POINTER_LINES {
                let mut s = session(Mode::Drive, false);
                let seq = s.frame();
                s.os.set(AFTER);
                if newer_frame {
                    s.frame();
                }
                let r = s.run(seq, &[line]);
                // The exact code the brain answers with a newer frame and a new plan.
                assert_eq!(
                    r[0],
                    json!({"cmd_id": "c0", "ok": false, "at": r[0]["at"], "error": "stale_target"}),
                    "{line}, newer frame: {newer_frame}"
                );
                assert!(s.posted().is_empty(), "{line}: not even the first move");
                assert!(s.h.held.borrow().is_empty());
            }
        }
    }

    /// `click 640 400` on frame `seq`: the events it posted.
    fn click(s: &mut Moved, seq: u64) -> String {
        let before = s.posted().len();
        let r = s.run(seq, &["click 640 400"]);
        assert_eq!(r[0]["ok"], true, "{r:?}");
        s.posted()[before..].join(", ")
    }

    const AT_BEFORE: &str = "mouse_move -639.5 556.5, mouse_down left, mouse_up left";
    const AT_AFTER: &str = "mouse_move -639.5 400.5, mouse_down left, mouse_up left";

    #[test]
    fn a_pointer_line_lands_where_its_frame_says_while_the_layout_holds() {
        // Nothing moved; an older frame under the same layout is as good.
        let mut s = session(Mode::Drive, false);
        let first = s.frame();
        assert_eq!(click(&mut s, first), AT_BEFORE);
        s.frame();
        s.frame();
        assert_eq!(click(&mut s, first), AT_BEFORE);
        // A frame captured after the move maps through the new bounds.
        s.os.set(AFTER);
        let after = s.frame();
        assert_eq!(click(&mut s, after), AT_AFTER);
    }

    #[test]
    fn the_layout_is_compared_not_its_history() {
        let mut s = session(Mode::Drive, false);
        let first = s.frame();
        s.os.set(AFTER);
        let after = s.frame();
        assert_eq!(s.run(first, &["click 640 400"])[0]["error"], "stale_target");
        // Back in place, frame 1 holds again and the frame from the other layout does not.
        s.os.set(BEFORE);
        assert_eq!(click(&mut s, first), AT_BEFORE);
        assert_eq!(s.run(after, &["click 640 400"])[0]["error"], "stale_target");
        assert_eq!(s.posted().len(), 3, "the refusals posted nothing");
    }

    #[test]
    fn a_held_key_or_button_is_released_after_the_display_moved() {
        // A release names a frame like every line, and carries no point. A
        // refusal here would leave Shift or a mouse button held.
        for newer_frame in [false, true] {
            for (key, down, up) in [
                ("shift", "key_down shift", "key_up shift"),
                ("mouse", "mouse_down left", "mouse_up left"),
                ("mouse right", "mouse_down right", "mouse_up right"),
            ] {
                let (hold, release) = (format!("hold {key}"), format!("release {key}"));
                let mut s = session(Mode::Drive, false);
                let seq = s.frame();
                assert_eq!(s.run(seq, &[hold.as_str()])[0]["ok"], true);
                assert!(!s.h.held.borrow().is_empty());
                s.os.set(AFTER);
                if newer_frame {
                    s.frame();
                }
                let reads = s.reads.get();
                let r = s.run(seq, &[release.as_str()]);
                assert_eq!(r[0]["ok"], true, "release {key}, newer frame: {newer_frame}: {r:?}");
                assert_eq!(s.posted(), [down, up]);
                assert!(s.h.held.borrow().is_empty());
                assert_eq!(s.reads.get(), reads, "a release never reads the display layout");
            }
        }
    }

    #[test]
    fn keys_go_on_after_the_display_moved() {
        let mut s = session(Mode::Drive, false);
        let seq = s.frame();
        s.os.set(AFTER);
        let lines = [
            "press enter",
            "type \"hi\"",
            "hold shift",
            "release shift",
            "hold mouse",
            "release mouse",
        ];
        let r = s.run(seq, &lines);
        assert!(r.iter().all(|r| r["ok"] == true), "{r:?}");
        assert_eq!(
            s.posted(),
            [
                "key_down enter",
                "key_up enter",
                "unicode 2 chars",
                "key_down shift",
                "key_up shift",
                "mouse_down left",
                "mouse_up left"
            ]
        );
    }

    #[test]
    fn a_refused_click_does_not_stop_the_key_after_it() {
        let mut s = session(Mode::Drive, false);
        let seq = s.frame();
        s.os.set(AFTER);
        let r = s.run(seq, &["click 640 400", "press tab"]);
        assert_eq!(r[0]["error"], "stale_target", "{r:?}");
        assert_eq!(r[1]["ok"], true, "{r:?}");
        assert_eq!(s.posted(), ["key_down tab", "key_up tab"]);
    }

    #[test]
    fn release_all_and_a_stop_let_go_after_the_display_moved() {
        let held = |s: &mut Moved| {
            let seq = s.frame();
            let r = s.run(seq, &["hold shift", "hold mouse"]);
            assert!(r.iter().all(|r| r["ok"] == true), "{r:?}");
            s.os.set(AFTER);
            (seq, s.reads.get())
        };
        // The brain's own `release all`.
        let mut s = session(Mode::Drive, false);
        let (seq, reads) = held(&mut s);
        let r = s.run(seq, &["release all"]);
        assert_eq!(r[0]["observed"]["released"], json!(["shift", "mouse_left"]), "{r:?}");
        assert_eq!(s.posted()[2..], ["mouse_up left", "key_up shift"]);
        assert!(s.h.held.borrow().is_empty());
        assert_eq!(s.reads.get(), reads);
        // Esc while the agent holds: a takeover, which lets go.
        let mut s = session(Mode::Drive, false);
        let (_, reads) = held(&mut s);
        s.c.on_user_event(esc(1.0)).unwrap();
        assert_eq!(
            s.brain.expect("computer.input.nack")["released"],
            json!(["shift", "mouse_left"])
        );
        assert!(s.h.held.borrow().is_empty());
        assert_eq!(s.reads.get(), reads);
    }

    #[test]
    fn dry_run_plans_as_before_and_reads_no_layout() {
        let mut s = session(Mode::DryRun, false);
        let seq = s.frame();
        s.os.set(AFTER);
        let reads = s.reads.get();
        let r = s.run(seq, &["click 640 400"]);
        assert_eq!(r[0]["observed"]["via"], "dry-run", "{r:?}");
        assert_eq!(r[0]["observed"]["planned"][0], "mouse_move -639.5 556.5");
        assert!(s.posted().is_empty());
        assert_eq!(s.reads.get(), reads);
    }

    #[test]
    fn every_kept_frame_keeps_its_own_bounds_as_older_ones_drop_out() {
        // 132 frames, the last 128 kept: 5 to 10 from before the move, 11 to 132 after.
        let mut s = session(Mode::Drive, false);
        for _ in 0..10 {
            s.frame();
        }
        s.os.set(AFTER);
        for _ in 0..122 {
            s.frame();
        }
        // The refusal, or the first event the click posted.
        let click = |s: &mut Moved, seq: u64| {
            let before = s.posted().len();
            let r = s.run(seq, &["click 640 400"]).remove(0);
            let posted = s.posted().get(before).cloned();
            (r["error"].as_str().map(str::to_string), posted)
        };
        let lands = |at: &str| (None, Some(format!("mouse_move -639.5 {at}")));
        let refused = |code: &str| (Some(code.to_string()), None);
        assert_eq!(click(&mut s, 4), refused("no_frame_mapping"), "dropped");
        for seq in [5, 10] {
            assert_eq!(click(&mut s, seq), refused("stale_target"), "frame {seq}");
        }
        for seq in [11, 132] {
            assert_eq!(click(&mut s, seq), lands("400.5"), "frame {seq}");
        }
        // Back where frames 5 to 10 saw it: their own bounds, not the newest frame's.
        s.os.set(BEFORE);
        for seq in [5, 10] {
            assert_eq!(click(&mut s, seq), lands("556.5"), "frame {seq}");
        }
        for seq in [11, 132] {
            assert_eq!(click(&mut s, seq), refused("stale_target"), "frame {seq}");
        }
    }

    #[test]
    fn a_private_background_click_is_refused_after_the_display_moved() {
        // Private mode maps through the window's region; the display it is
        // on still decides whether the frame's pixels are where they were.
        let mut s = session(Mode::Background, true);
        let seq = s.frame();
        let r = s.run(seq, &["click 640 400"]);
        assert_eq!(r[0]["observed"]["via"], "pid-events", "{r:?}");
        assert_eq!(s.posted().len(), 3);
        s.os.set(AFTER);
        let r = s.run(seq, &["click 640 400"]);
        assert_eq!(r[0]["error"], "stale_target", "{r:?}");
        assert_eq!(s.posted().len(), 3, "nothing more posted");
        // Refused before the input backend was asked: no Windows input refusal to explain.
        assert!(s.c.refusal_hints().next().is_none());
    }

    #[test]
    fn a_private_pointer_line_is_refused_after_its_window_moved_or_changed_size() {
        // The picture is cut to the app's window, so it looks the same after
        // a move and the brain cannot tell. The old place on the screen may
        // still be that window, at another spot in it.
        let [x, y, w, h] = WINDOW;
        for now in [[x + 60.0, y, w, h], [x, y + 60.0, w, h], [x, y, w + 60.0, h]] {
            for newer_frame in [false, true] {
                for line in POINTER_LINES {
                    let mut s = session(Mode::Background, true);
                    let seq = s.frame();
                    *s.windows.borrow_mut() = vec![now];
                    if newer_frame {
                        s.frame();
                    }
                    let r = s.run(seq, &[line]);
                    assert_eq!(
                        r[0]["error"], "stale_target",
                        "{line} {now:?} newer: {newer_frame}: {r:?}"
                    );
                    assert!(s.posted().is_empty(), "{line}: not even the first move");
                }
            }
        }
        // A frame from after the move is right, and so is the old one once
        // the window is back.
        let mut s = session(Mode::Background, true);
        let first = s.frame();
        *s.windows.borrow_mut() = vec![[x + 60.0, y, w, h]];
        let after = s.frame();
        assert_eq!(s.run(after, &["click 640 400"])[0]["ok"], true);
        *s.windows.borrow_mut() = vec![WINDOW];
        assert_eq!(s.run(first, &["click 640 400"])[0]["ok"], true);
        assert_eq!(s.run(after, &["click 640 400"])[0]["error"], "stale_target");
    }

    #[test]
    fn a_line_planned_40_frames_ago_still_runs_once() {
        // A frame goes out every second, so that is a model that took 40 s.
        for line in ["click 640 400", "press tab"] {
            let mut s = session(Mode::Background, true);
            let seq = s.frame();
            for _ in 0..40 {
                s.frame();
            }
            assert_eq!(s.run(seq, &[line])[0]["ok"], true, "{line}");
            let once = if line == "press tab" { 2 } else { 3 };
            assert_eq!(s.posted().len(), once, "{line}");
        }
    }

    #[test]
    fn only_the_window_under_the_line_has_to_stay() {
        // The app has a second window. A line on the first one goes on while
        // the other moves, and stops once that one covers the point.
        let [x, y, w, h] = WINDOW;
        let other = |dx: f64| [x + w + dx, y, 200.0, h];
        let mut s = session(Mode::Background, true);
        *s.windows.borrow_mut() = vec![WINDOW, other(20.0)];
        let seq = s.frame();
        let left = "click 200 400";
        assert_eq!(s.run(seq, &[left])[0]["ok"], true);
        *s.windows.borrow_mut() = vec![WINDOW, other(50.0)];
        assert_eq!(s.run(seq, &[left])[0]["ok"], true, "the other window moved");
        // From one window to the other: both ends count.
        assert_eq!(s.run(seq, &["drag 200 400 1200 400"])[0]["error"], "stale_target");
        let before = s.posted().len();
        *s.windows.borrow_mut() = vec![[x, y, 200.0, h], WINDOW];
        assert_eq!(s.run(seq, &[left])[0]["error"], "stale_target", "covered now");
        assert_eq!(s.posted().len(), before);
        // Keys have no place in the picture.
        assert_eq!(s.run(seq, &["press tab"])[0]["ok"], true);
    }
}

#[test]
fn a_read_that_stopped_at_its_limit_says_more_is_not_listed() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    h.tree.borrow_mut().push(button("Delete", [600, 300, 80, 30], true));
    let mut table = |cut: bool| {
        h.cut_short.set(cut);
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        brain.expect("ax.elements")
    };
    assert_eq!(table(false)["truncated"], json!(null));
    // The same single button, but now it need not be the only "Delete".
    let cut = table(true);
    assert_eq!((&cut["truncated"], &cut["unchanged"]), (&json!(true), &json!(null)));
    assert_eq!(cut["elements"][0]["title"], json!("Delete"));
    assert_eq!(table(true)["unchanged"], json!(true));
    let whole = table(false);
    assert_eq!((&whole["truncated"], &whole["unchanged"]), (&json!(null), &json!(null)));
}

#[test]
fn session_create_carries_the_platform() {
    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(
        ClientConfig::new("freefall-windows/0.1"),
        client_end,
        fakes::backends(None).0,
    );
    c.start(Duration::from_secs(1)).unwrap();
    assert_eq!(brain.expect("session.create")["platform"], json!("windows"));
    let (_, mut brain2) = {
        let (client_end, brain_end) = mem_pair();
        let mut b = Brain(brain_end);
        b.say("session.created", json!({"session": "s_2", "brain": "freefall/0.2"}));
        let mut c = Client::new(
            ClientConfig::new("freefall-test/0.1"),
            client_end,
            fakes::backends(None).0,
        );
        c.start(Duration::from_secs(1)).unwrap();
        (c, b)
    };
    assert_eq!(
        brain2.expect("session.create").get("platform"),
        None,
        "absent means macos"
    );
}

fn drive_session() -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(None);
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    (c, brain, handles)
}

fn cmd(id: &str, line: &str) -> Value {
    json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "drive"})
}

/// A monitor that hands out one batch of user events per poll, in order.
fn monitor(polls: Vec<Vec<UserEvent>>) -> Box<dyn FnMut() -> Vec<UserEvent>> {
    let mut polls = polls.into_iter();
    Box::new(move || polls.next().unwrap_or_default())
}

const CLICK: UserEvent = UserEvent {
    kind: UserEventKind::MouseDown,
    tag: 0,
    t: 1.0,
};

fn esc(t: f64) -> UserEvent {
    UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    }
}

#[test]
fn escape_twice_releases_what_the_agent_holds() {
    let (mut c, mut brain, h) = drive_session();
    let r = command(
        &mut brain,
        &mut c,
        json!([cmd("c1", "hold control"), cmd("c2", "hold mouse")]),
    );
    assert!(r.iter().all(|r| r["ok"] == json!(true)), "{r:?}");
    assert_eq!(h.held.borrow().names(), ["control", "mouse_left"]);
    c.on_user_event(esc(1.0)).unwrap();
    // The first Esc while the agent holds keys is already a takeover: it lets go.
    let first = brain.expect("computer.input.nack");
    assert_eq!(first["scope"], json!("user-input"));
    assert_eq!(first["released"], json!(["control", "mouse_left"]));
    assert_eq!(c.on_user_event(esc(1.3)).unwrap(), Decision::KillAll);
    assert_eq!(brain.expect("computer.input.nack")["scope"], json!("escape"));
    assert!(h.held.borrow().is_empty());
    let posted = h.posted.borrow();
    let tail: Vec<String> = posted.iter().rev().take(2).map(|(_, e)| e.to_string()).collect();
    assert_eq!(
        tail,
        ["key_up control", "mouse_up left"],
        "button up, then the key, actually posted"
    );
}

#[test]
fn a_stop_mid_drag_lets_go_where_the_button_went_down() {
    // Esc twice, a takeover or exit while the agent drags: letting go over
    // whatever the pointer was dragged onto would fire it.
    let lines = ["move 10 72", "hold mouse", "move 640 360"];
    for stop in ["esc", "exit"] {
        let (mut c, mut brain, h) = drive_session();
        let batch: Vec<Value> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| cmd(&format!("c{i}"), l))
            .collect();
        let r = command(&mut brain, &mut c, json!(batch));
        assert!(r.iter().all(|r| r["ok"] == json!(true)), "{r:?}");
        let down = h.posted.borrow()[0].1.to_string(); // the move before the button went down
        if stop == "esc" {
            c.on_user_event(esc(1.0)).unwrap();
        } else {
            drop(c);
        }
        let posted = h.posted.borrow();
        let tail: Vec<String> = posted.iter().rev().take(2).rev().map(|(_, e)| e.to_string()).collect();
        assert_eq!(tail, [down.as_str(), "mouse_up left"], "{stop}");
        assert!(h.held.borrow().is_empty());
    }
    // The brain's own `release all` ends the drag where the pointer is.
    let (mut c, mut brain, h) = drive_session();
    let mut batch: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| cmd(&format!("c{i}"), l))
        .collect();
    batch.push(cmd("c9", "release all"));
    command(&mut brain, &mut c, json!(batch));
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert_eq!(posted.len(), 4, "{posted:?}"); // no move back
    assert_eq!(posted[3], "mouse_up left");
}

#[test]
fn windows_preview_plans_typing_during_pointer_motion_but_escape_twice_still_stops() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    c.cfg.platform = Some("windows".into());
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect(ev::FRAME_META);
    let typing = json!([{"cmd_id": "c1", "line": "type \"olá do freefall\"", "frame_seq": 1, "mode": "dry-run"}]);
    let motion = |t| UserEvent {
        kind: UserEventKind::MouseMove,
        tag: 0,
        t,
    };
    c.set_user_monitor(monitor(vec![vec![motion(1.0), motion(1.05), motion(1.1)]]));
    let result = command(&mut brain, &mut c, typing);
    assert_eq!(result[0]["observed"]["planned"], json!(["unicode 15 chars"]));

    c.set_user_monitor(monitor(vec![vec![esc(2.0)]]));
    brain.say(ev::COMMANDS, json!({"cmds": [{"cmd_id": "c2", "line": "wait 5000"}]}));
    c.pump(T).unwrap();
    assert_eq!(brain.expect(ev::INPUT_NACK)["scope"], "user-input");
    assert_eq!(brain.expect(ev::COMMAND_RESULTS)["results"][0]["ok"], false);
    assert_eq!(c.on_user_event(esc(2.1)).unwrap(), Decision::KillAll);
    assert_eq!(brain.expect(ev::INPUT_NACK)["scope"], "escape");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn takeover_fires_while_a_batch_runs_and_the_rest_never_runs() {
    let (mut c, mut brain, h) = drive_session();
    // Nothing before c1; the user clicks before c2.
    c.set_user_monitor(monitor(vec![vec![], vec![CLICK]]));
    brain.say(
        "computer.commands",
        json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "press a"), cmd("c3", "press b")]}),
    );
    c.pump(T).unwrap();
    let nack = brain.expect("computer.input.nack");
    assert_eq!(
        nack,
        json!({"scope": "user-input", "cmd_ids": ["c2", "c3"], "released": ["shift"]})
    );
    let results = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(results[0]["ok"], json!(true));
    for r in &results[1..] {
        assert_eq!(r["error"], json!("bad_command: interrupted by the user"));
    }
    let keys: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert_eq!(
        keys,
        ["key_down shift", "key_up shift"],
        "c2 and c3 never posted, shift let go"
    );
}

#[test]
fn escape_twice_mid_batch_stops_before_the_next_command_in_any_mode() {
    // Background: takeover is off, Esc twice still stops the batch at once.
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    c.set_user_monitor(monitor(vec![vec![], vec![esc(1.0), esc(1.2)]]));
    let bg = |id: &str, n: u32| json!({"cmd_id": id, "line": format!("click {n} {n}"), "frame_seq": 1, "mode": "background"});
    brain.say(
        "computer.commands",
        json!({"cmds": [bg("c1", 10), bg("c2", 20), bg("c3", 30)]}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "escape", "cmd_ids": ["c2", "c3"], "released": []})
    );
    let results = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        results.iter().map(|r| r["ok"].as_bool().unwrap()).collect::<Vec<_>>(),
        [true, false, false]
    );
    assert!(c.stopped());
    assert_eq!(h.posted.borrow().len(), 3, "only c1's move, down and up");
    // Every later batch is refused.
    let r = command(&mut brain, &mut c, json!([bg("c4", 40)]));
    assert_eq!(r[0]["error"], json!("bad_command: stopped by the user"));
    assert_eq!(h.posted.borrow().len(), 3);
}

#[test]
fn the_runner_loop_sees_takeover_while_the_agent_holds_a_key() {
    // Between brain messages nothing is in flight; a held key still makes the agent busy.
    let (mut c, mut brain, h) = drive_session();
    command(&mut brain, &mut c, json!([cmd("c1", "hold control")]));
    c.set_user_monitor(monitor(vec![vec![CLICK]]));
    assert_eq!(c.poll_user().unwrap(), Decision::Interrupt);
    assert_eq!(brain.expect("computer.input.nack")["released"], json!(["control"]));
    assert!(h.held.borrow().is_empty());
    // Nothing held, nothing in flight: a click is the user's own business.
    c.set_user_monitor(monitor(vec![vec![CLICK]]));
    assert_eq!(c.poll_user().unwrap(), Decision::Ignore);
}

#[test]
fn background_mode_never_takes_over_but_esc_twice_still_stops() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    c.set_user_monitor(monitor(vec![vec![], vec![CLICK], vec![CLICK]]));
    let bg = |id: &str, line: &str| json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background"});
    let r = command(
        &mut brain,
        &mut c,
        json!([bg("c1", "click 10 10"), bg("c2", "click 20 20")]),
    );
    assert!(
        r.iter().all(|r| r["ok"] == json!(true)),
        "the user keeps working elsewhere: {r:?}"
    );
    assert_eq!(h.posted.borrow().len(), 6);
    c.set_user_monitor(monitor(vec![vec![esc(2.0), esc(2.2)]]));
    assert_eq!(c.poll_user().unwrap(), Decision::KillAll);
    assert!(c.stopped());
}

#[test]
fn a_failed_post_releases_and_so_do_release_all_and_exit() {
    let (mut c, mut brain, h) = drive_session();
    // Windows cuts the post short after the first event of `press control+c`.
    *h.fail_after.borrow_mut() = Some(1);
    let r = command(&mut brain, &mut c, json!([cmd("c1", "press control+c")]));
    assert_eq!(r[0]["ok"], json!(false));
    assert!(h.held.borrow().is_empty(), "control was let go");
    assert!(
        h.released.borrow().contains(&vec!["control".to_string()]),
        "{:?}",
        h.released.borrow()
    );
    assert_eq!(h.posted.borrow().last().unwrap().1.to_string(), "key_up control");
    // `release all` lets go of everything.
    command(&mut brain, &mut c, json!([cmd("c2", "hold shift")]));
    let r = command(&mut brain, &mut c, json!([cmd("c3", "release all")]));
    assert_eq!(r[0]["observed"]["released"], json!(["shift"]));
    // Exit (or an error unwinding the client) lets go too.
    command(&mut brain, &mut c, json!([cmd("c4", "hold option")]));
    drop(c);
    assert_eq!(h.released.borrow().last().unwrap(), &vec!["option".to_string()]);
    assert!(h.held.borrow().is_empty());
}

#[test]
fn open_is_planned_in_dry_run_and_never_leaves_the_target() {
    let open = |name: &str, mode: &str| json!([{"cmd_id": "c1", "line": format!("open \"{name}\""), "frame_seq": 1, "mode": mode}]);
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    let r = command(&mut brain, &mut c, open("Notepad", "dry-run"));
    assert_eq!(r[0]["observed"], json!({"via": "dry-run", "planned": ["open"]}));
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let r = command(&mut brain, &mut c, open("Notepad", "background"));
    assert_eq!(r[0]["error"], json!("off_target_app"));
    let r = command(&mut brain, &mut c, open("fixtureapp.exe", "background"));
    assert_eq!(
        r[0]["error"],
        json!("background_focus: opening an app takes the foreground; use Drive mode")
    );
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn drive_opens_through_the_launcher_and_only_the_target_in_private_mode() {
    let open =
        |name: &str| json!([{"cmd_id": "c1", "line": format!("open \"{name}\""), "frame_seq": 1, "mode": "drive"}]);
    let drive = |private: bool| {
        let (client_end, brain_end) = mem_pair();
        let (backends, _) = fakes::backends(private.then_some(APP));
        let mut cfg = ClientConfig::new("freefall-test/0.1");
        cfg.mode = Mode::Drive;
        cfg.drive_consent = true;
        if private {
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: APP,
                name: "FixtureApp".into(),
            };
        }
        let mut brain = Brain(brain_end);
        brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
        let mut c = Client::new(cfg, client_end, backends);
        c.start(Duration::from_secs(1)).unwrap();
        brain.expect("session.create");
        (c, brain)
    };
    // No launcher: said plainly.
    let (mut c, mut brain) = drive(false);
    let r = command(&mut brain, &mut c, open("Notepad"));
    assert_eq!(
        r[0]["error"],
        json!("bad_command: this client cannot open apps or folders yet")
    );
    // A launcher: it gets the name and its answer is the result.
    let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = opened.clone();
    let (mut c, mut brain) = drive(false);
    c.set_opener(Box::new(move |name| {
        log.borrow_mut().push(name.to_string());
        Ok("shell-open".into())
    }));
    let r = command(&mut brain, &mut c, open("Notepad"));
    assert_eq!(r[0]["observed"], json!({"via": "shell-open"}));
    assert_eq!(*opened.borrow(), ["Notepad"]);
    // Private mode: another app is never opened.
    let (mut c, mut brain) = drive(true);
    c.set_opener(Box::new(|_| panic!("must not open another app")));
    let r = command(&mut brain, &mut c, open("Notepad"));
    assert_eq!(r[0]["error"], json!("off_target_app"));
}

#[test]
fn client_state_never_names_another_app() {
    let (mut c, mut brain, _) = session(Mode::DryRun, true);
    let other = TargetBinding { pid: 7, start_time: 7 };
    c.send_state(vec![], Point { x: 1.0, y: 2.0 }, Some(other)).unwrap();
    assert_eq!(brain.expect("client.state")["frontmost_app"], Value::Null);
    c.send_state(vec![], Point { x: 1.0, y: 2.0 }, Some(APP)).unwrap();
    assert_eq!(brain.expect("client.state")["frontmost_app"], json!("FixtureApp"));
}

#[test]
fn a_wait_holds_back_later_commands_and_the_session_stays_responsive() {
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    let ids = |v: Value| -> Vec<Value> {
        let results = v["results"].as_array().unwrap();
        results.iter().map(|r| r["cmd_id"].clone()).collect()
    };
    let start = Instant::now();
    let line = |id: &str, line: &str| json!({"cmd_id": id, "line": line});
    brain.say(
        "computer.commands",
        json!({"cmds": [line("c1", "say \"a\""), line("c2", "wait 150"), line("c3", "say \"b\"")]}),
    );
    c.pump(T).unwrap();
    assert_eq!(ids(brain.expect("computer.command.results")), ["c1"]);
    // Frames, queries and more commands are handled while it waits.
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    brain.expect("ax.result");
    brain.say("computer.commands", json!({"cmds": [line("c4", "say \"c\"")]}));
    c.pump(T).unwrap();
    assert!(brain.idle(), "c4 keeps its place in the queue");
    while c.results.len() < 4 {
        c.pump(Duration::from_secs(5)).unwrap(); // returns when the wait is over, not after 5 s
    }
    let took = start.elapsed();
    assert!(
        took >= Duration::from_millis(150) && took < Duration::from_secs(3),
        "{took:?}"
    );
    assert_eq!(ids(brain.expect("computer.command.results")), ["c2", "c3", "c4"]);
}

#[test]
fn stop_cuts_a_wait_short_and_drops_what_follows() {
    let batch = json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "wait 60"), cmd("c3", "press a")]});
    let (mut c, mut brain, h) = drive_session();
    brain.say("computer.commands", batch.clone());
    c.pump(T).unwrap();
    brain.expect("computer.command.results");
    assert_eq!(c.on_user_event(CLICK).unwrap(), Decision::Interrupt);
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "user-input", "cmd_ids": ["c2", "c3"], "released": ["shift"]})
    );
    let refused = brain.expect("computer.command.results")["results"].clone();
    assert_eq!(refused[1]["error"], json!("bad_command: interrupted by the user"));

    // The brain ends the task: nothing is sent back, and Shift comes up.
    brain.say("computer.commands", batch);
    c.pump(T).unwrap();
    brain.expect("computer.command.results");
    brain.say("computer.label.updated", json!({"label": "Paused"}));
    std::thread::sleep(Duration::from_millis(80)); // the wait is over too, but the task ended first
    c.pump(T).unwrap();
    c.pump(Duration::ZERO).unwrap();
    assert!(brain.idle());
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    let once = ["key_down shift", "key_up shift"];
    assert_eq!(posted, [once, once].concat(), "never `press a`");
}

/// Accept a move between refusals. Leave input classification to the session.
struct OffTargetInput {
    inner: Box<dyn Input>,
    error: &'static str,
}

impl Input for OffTargetInput {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if matches!(events, [PlannedEvent::MouseMove { .. }]) {
            self.inner.post(events, mode, target)
        } else {
            Err(self.error.into())
        }
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.inner.release_all()
    }
}

fn off_target_session(client: &str, mode: Mode, error: &'static str) -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (mut backends, h) = fakes::backends(Some(APP));
    backends.input = Box::new(OffTargetInput {
        inner: backends.input,
        error,
    });
    let mut cfg = ClientConfig::new(client);
    cfg.mode = mode;
    cfg.drive_consent = mode == Mode::Drive;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    (c, brain, h)
}

#[test]
fn a_batch_ahead_of_stop_cannot_resume_an_expired_wait() {
    for label in ["Paused", "Listening"] {
        let (mut c, mut brain, h) = drive_session();
        brain.say(
            "computer.commands",
            json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "wait 1"), cmd("c3", "press a")]}),
        );
        c.pump(T).unwrap();
        brain.expect("computer.command.results");
        // Both messages are waiting when the client gets back to reading.
        brain.say("computer.commands", json!({"cmds": [cmd("c4", "press b")]}));
        brain.say("computer.label.updated", json!({"label": label}));
        std::thread::sleep(Duration::from_millis(2));
        c.pump(T).unwrap();
        c.pump(T).unwrap();
        c.pump(Duration::ZERO).unwrap();
        let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
        assert_eq!(posted, ["key_down shift", "key_up shift"], "{label}");
        assert!(brain.idle(), "the cancelled commands have no results");
    }
}

#[test]
fn takeover_while_waiting_includes_the_incoming_batch() {
    let (mut c, mut brain, h) = drive_session();
    brain.say(
        "computer.commands",
        json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "wait 500"), cmd("c3", "press a")]}),
    );
    c.pump(T).unwrap();
    brain.expect("computer.command.results");
    c.set_user_monitor(monitor(vec![vec![CLICK]]));
    brain.say("computer.commands", json!({"cmds": [cmd("c4", "press b")]}));
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "user-input", "cmd_ids": ["c2", "c3", "c4"], "released": ["shift"]})
    );
    let results = brain.expect("computer.command.results");
    let refused = results["results"].as_array().unwrap();
    assert_eq!(refused.len(), 3);
    for (r, id) in refused.iter().zip(["c2", "c3", "c4"]) {
        assert_eq!(r["cmd_id"], id);
        assert_eq!(r["ok"], json!(false));
    }
    assert!(h.held.borrow().is_empty());
}

#[test]
fn background_off_target_window_refusals_get_distinct_local_hints() {
    let (mut c, mut brain, h) = off_target_session("freefall-windows/0.1", Mode::Background, "off_target_window");
    let bg = |id: &str, line: &str| json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background"});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            bg("p1", "click 10 20"),
            bg("ok", "move 30 40"),
            bg("k1", r#"type "search words""#),
            bg("k2", "press return"),
            bg("p2", "scroll 20 30 0 1"),
        ]),
    );
    assert_eq!(r.len(), 5);
    for (res, id) in r.iter().zip(["p1", "ok", "k1", "k2", "p2"]) {
        assert_eq!(res["cmd_id"], id);
        assert_eq!(res["ok"], id == "ok");
        if id == "ok" {
            assert_eq!(res["observed"]["via"], "pid-events");
        } else {
            assert_eq!(res["error"], "off_target_window");
            assert!(res.get("observed").is_none());
        }
    }
    let pointer = "Background pointer input refused. Check that the requested point is inside the target window and unobstructed.";
    let keyboard = "Background keyboard/text input refused. Check that the target window is still open and the intended field is selected.";
    assert_eq!(
        c.refusal_hints().collect::<Vec<_>>(),
        [
            format!("p1: {pointer}"),
            format!("k1: {keyboard}"),
            format!("k2: {keyboard}"),
            format!("p2: {pointer}")
        ]
    );
    assert!(c.log.is_empty() && c.said.is_empty());
    assert_eq!(h.posted.borrow().len(), 1);
    assert_eq!(h.released.borrow().len(), 4);
}

#[test]
fn off_target_window_hints_stay_gated_to_exact_windows_background_post_failures() {
    let windows = "freefall-windows/0.1";
    for (client, mode, error) in [
        ("freefall-linux/0.1", Mode::Background, "off_target_window"),
        (windows, Mode::Drive, "off_target_window"),
        (
            windows,
            Mode::Background,
            "off_target_window: the target app is not in front",
        ),
        (windows, Mode::Background, "input: blocked part way (fake)"),
    ] {
        let (mut c, mut brain, _) = off_target_session(client, mode, error);
        let r = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1}]),
        );
        assert_eq!(r[0]["error"], error);
        assert!(c.refusal_hints().next().is_none());
    }

    let (mut c, mut brain, _) = off_target_session(windows, Mode::Background, "off_target_window");
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 10 10", "frame_seq": 99},
            {"cmd_id": "c2", "line": "press #1", "frame_seq": 1, "element": {"table": "t9", "n": 1}},
        ]),
    );
    assert_eq!(r[0]["error"], "no_frame_mapping");
    assert_eq!(r[1]["error"], "stale_target");
    assert!(c.refusal_hints().next().is_none());

    c.cfg.scope = CaptureScope::FullScreen { display: 1 };
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c3", "line": "press return", "frame_seq": 1}]),
    );
    assert_eq!(r[0]["error"], "no_target_app");
    assert!(c.refusal_hints().next().is_none());
}

#[test]
fn background_select_all_then_type_replaces_the_field_text() {
    // Background mode on Linux (no keys) and Windows (no modifiers): `press
    // ctrl+a` is remembered and the next `type #N` replaces the field's text
    // through accessibility. Anything else in between drops it; macOS and
    // other keys are unchanged.
    for platform in ["linux", "windows", "macos"] {
        let (client_end, brain_end) = mem_pair();
        let (backends, h) = fakes::backends(Some(APP));
        let mut cfg = ClientConfig::new("freefall-test/0.1");
        cfg.mode = Mode::Background;
        cfg.platform = Some(platform.into());
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
        let mut brain = Brain(brain_end);
        brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
        let mut c = Client::new(cfg, client_end, backends);
        c.start(Duration::from_secs(1)).unwrap();
        brain.expect("session.create");
        let field = AxNode {
            role: "field".into(),
            title: Some("Doc".into()),
            enabled: true,
            owner: Some(APP),
            rect: [300, 400, 200, 30],
            ..Default::default()
        };
        h.tree
            .borrow_mut()
            .extend([button("Go", [600, 300, 80, 30], true), field]);
        assert!(c.capture_once().unwrap());
        while !brain.idle() {}

        let el = |n| json!({"table": "t1", "n": n});
        let r = command(
            &mut brain,
            &mut c,
            json!([
                {"cmd_id": "c1", "line": "type #2 \"hello w1\"", "frame_seq": 1, "mode": "background", "element": el(2)},
                {"cmd_id": "c2", "line": "press ctrl+a", "frame_seq": 1, "mode": "background"},
                {"cmd_id": "c3", "line": "type #2 \"hello brave w1\"", "frame_seq": 1, "mode": "background", "element": el(2)},
                {"cmd_id": "c4", "line": "type #2 \"!\"", "frame_seq": 1, "mode": "background", "element": el(2)},
                {"cmd_id": "c5", "line": "press control+a", "frame_seq": 1, "mode": "background"},
                {"cmd_id": "c6", "line": "press #1", "frame_seq": 1, "mode": "background", "element": el(1)},
                {"cmd_id": "c7", "line": "type #2 \"x\"", "frame_seq": 1, "mode": "background", "element": el(2)},
                {"cmd_id": "c8", "line": "press ctrl+b", "frame_seq": 1, "mode": "background"},
            ]),
        );
        assert_eq!(r.len(), 8, "{r:?}");
        let acted: Vec<AxAction> = h.acted.borrow().iter().map(|(_, a)| a.clone()).collect();
        if platform != "macos" {
            assert_eq!(r[1]["observed"]["via"], json!("ax-select-all"), "{}", r[1]);
            assert_eq!(r[2]["observed"]["via"], json!("ax-value"), "{}", r[2]);
            assert_eq!(r[4]["observed"]["via"], json!("ax-select-all"), "{}", r[4]);
            assert_eq!(
                acted,
                [
                    AxAction::Insert("hello w1".into()),
                    AxAction::Replace("hello brave w1".into()),
                    AxAction::Insert("!".into()),
                    AxAction::Press,
                    AxAction::Insert("x".into()),
                ],
                "a select-all holds for the next line only"
            );
        } else {
            // macOS posts the real shortcut: no replace by element.
            assert!(acted.iter().all(|a| !matches!(a, AxAction::Replace(_))), "{acted:?}");
            assert_ne!(r[1]["observed"]["via"], json!("ax-select-all"), "{}", r[1]);
        }
        // Other keys are never taken for a select-all.
        assert_ne!(r[7]["observed"]["via"], json!("ax-select-all"), "{}", r[7]);
        assert!(
            h.posted
                .borrow()
                .iter()
                .all(|(_, e)| !matches!(e, PlannedEvent::Unicode { .. })),
            "nothing typed by keys"
        );
    }
}

#[test]
fn a_held_select_all_ends_with_the_task_and_serves_only_type_by_element() {
    let (client_end, brain_end) = mem_pair();
    let (backends, h) = fakes::backends(Some(APP));
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.mode = Mode::Background;
    cfg.platform = Some("windows".into());
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    brain.expect("session.create");
    h.tree.borrow_mut().push(AxNode {
        role: "field".into(),
        title: Some("Doc".into()),
        enabled: true,
        owner: Some(APP),
        rect: [300, 400, 200, 30],
        ..Default::default()
    });
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    let line = |line: &str| json!({"cmd_id": "c", "line": line, "frame_seq": 1, "mode": "background", "element": {"table": "t1", "n": 1}});
    let acted = || h.acted.borrow_mut().pop().map(|(_, action)| action);
    let add = || Some(AxAction::Insert("new".into()));

    // The replacing line never came: the next request adds to the field.
    for label in ["Paused", "Listening"] {
        let r = command(&mut brain, &mut c, json!([line("press ctrl+a")]));
        assert_eq!(r[0]["observed"]["via"], "ax-select-all", "{}", r[0]);
        brain.say(ev::LABEL_UPDATED, json!({ "label": label }));
        c.pump(T).unwrap();
        let r = command(&mut brain, &mut c, json!([line("type #1 \"new\"")]));
        assert_eq!(r[0]["observed"]["via"], "ax-insert", "{label}: {}", r[0]);
        assert_eq!(acted(), add(), "{label}");
    }

    // A dry run only plans: it neither holds a select-all nor uses one up.
    let dry = |text: &str| {
        let mut cmd = line(text);
        cmd["mode"] = json!("dry-run");
        cmd
    };
    let lines = [
        dry("press ctrl+a"),
        line("type #1 \"new\""),
        line("press ctrl+a"),
        dry("type #1 \"new\""),
        line("type #1 \"new\""),
    ];
    let r = command(&mut brain, &mut c, json!(lines));
    let via: Vec<_> = r
        .iter()
        .map(|r| r["observed"]["via"].as_str().unwrap_or("refused"))
        .collect();
    assert_eq!(
        via,
        ["dry-run", "ax-insert", "ax-select-all", "dry-run", "ax-value"],
        "{r:?}"
    );
    assert_eq!(acted(), Some(AxAction::Replace("new".into())));
    assert_eq!(acted(), add());
    assert_eq!(acted(), None);

    // An empty text empties the field right after it, and nowhere else.
    let r = command(&mut brain, &mut c, json!([line("press ctrl+a"), line("type #1 \"\"")]));
    assert_eq!(r[1]["observed"]["via"], "ax-value", "{}", r[1]);
    assert_eq!(acted(), Some(AxAction::Replace(String::new())));
    for alone in [
        json!([line("type #1 \"\"")]),
        json!([line("press ctrl+a"), line("press tab"), line("type #1 \"\"")]),
    ] {
        let r = command(&mut brain, &mut c, alone);
        assert_eq!(r[r.len() - 1]["error"], "bad_command: type needs text", "{r:?}");
        assert_eq!(acted(), None);
    }

    // Lines that cannot use it are refused, post nothing and end it.
    for next in ["press delete", "press backspace", "type \"new\""] {
        let r = command(
            &mut brain,
            &mut c,
            json!([line("press ctrl+a"), line(next), line("type #1 \"new\"")]),
        );
        let error = r[1]["error"].as_str().unwrap();
        assert!(error.starts_with("background_modifiers:"), "{next}: {error}");
        assert_eq!(acted(), add(), "{next}");
    }
    assert!(h.posted.borrow().is_empty(), "{:?}", h.posted.borrow());
    // Control: the same key alone is posted.
    let r = command(&mut brain, &mut c, json!([line("press delete")]));
    assert_eq!(r[0]["ok"], true, "{}", r[0]);
    assert!(!h.posted.borrow().is_empty());
}

/// A client in a Private session whose backends the test supplies, with the
/// handshake already done.
fn private_client_with(backends: freefall_client_core::backend::Backends) -> (Client<MemTransport>, Brain) {
    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "test"}));
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.mode = Mode::DryRun;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    brain.expect("session.create");
    (c, brain)
}

struct FlakyCapture {
    inner: fakes::FakeCapture,
    fails: Rc<std::cell::Cell<bool>>,
}

impl freefall_client_core::backend::Capture for FlakyCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.inner.displays()
    }
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        self.inner.display_bounds(display)
    }
    fn windows(&self) -> Vec<freefall_client_core::privacy::WindowInfo> {
        self.inner.windows()
    }
    fn grab(
        &mut self,
        display: u32,
        plan: &freefall_client_core::privacy::CapturePlan,
    ) -> Result<freefall_client_core::backend::Frame, String> {
        if self.fails.get() {
            return Err("capture: the device was reset".into());
        }
        self.inner.grab(display, plan)
    }
}

#[test]
fn a_capture_that_fails_is_reported_and_retried() {
    // A device reset or a window being redrawn: the next cycle is a second
    // away, so the frame is refused and the session carries on.
    let fails = Rc::new(std::cell::Cell::new(true));
    let (mut backends, h) = fakes::backends(Some(APP));
    backends.capture = Box::new(FlakyCapture {
        inner: fakes::FakeCapture {
            owner: Some(APP),
            windows: vec![freefall_client_core::privacy::WindowInfo {
                owner: APP,
                rect: [100.0, 100.0, 800.0, 500.0],
                on_screen: true,
            }],
            grabs: h.grabs.clone(),
            ..Default::default()
        },
        fails: fails.clone(),
    });
    let (mut c, mut brain) = private_client_with(backends);
    assert!(!c.capture_once().unwrap(), "a refused frame, not an error");
    assert!(
        c.log.iter().any(|l| l == "no frame: capture: the device was reset"),
        "{:?}",
        c.log
    );
    assert!(brain.idle(), "nothing was sent");
    fails.set(false);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect(ev::FRAME_META);
}

#[test]
fn a_capture_that_never_comes_back_ends_the_run_with_its_reason() {
    // Bounded, not endless: thirty failures in a row (about half a minute of
    // the one-a-second cadence) end the run with the reason named.
    let fails = Rc::new(std::cell::Cell::new(true));
    let (mut backends, h) = fakes::backends(Some(APP));
    backends.capture = Box::new(FlakyCapture {
        inner: fakes::FakeCapture {
            owner: Some(APP),
            windows: vec![freefall_client_core::privacy::WindowInfo {
                owner: APP,
                rect: [100.0, 100.0, 800.0, 500.0],
                on_screen: true,
            }],
            grabs: h.grabs.clone(),
            ..Default::default()
        },
        fails: fails.clone(),
    });
    let (mut c, _brain) = private_client_with(backends);
    for i in 1..30 {
        assert!(!c.capture_once().unwrap(), "failure {i} is retried");
    }
    let err = c.capture_once().unwrap_err();
    assert_eq!(err, "capture failed 30 times in a row: capture: the device was reset");
}

#[test]
fn an_event_the_client_cannot_read_is_dropped_not_fatal() {
    // The macOS client ignores a payload it cannot decode; the Rust clients
    // ended the whole session over one bad frame.
    let (mut c, mut brain, _h) = session(Mode::DryRun, false);
    brain.0.send_text("{\"type\":\"commands\",\"data\":42}".into()).unwrap();
    assert!(c.pump(T).unwrap().is_none(), "the bad event is not handled");
    assert!(c.log.iter().any(|l| l.starts_with("bad event: ")), "{:?}", c.log);
    // The session is still there: the next event is handled normally.
    brain.say("say", json!({"text": "still here"}));
    let event = c.pump(T).unwrap();
    assert!(matches!(event, Some(BrainEvent::Say(_))), "{event:?}");
    assert_eq!(c.said, ["still here"]);
}

#[test]
fn an_accessibility_query_that_fails_is_answered_with_no_elements() {
    struct Failing {
        inner: fakes::FakeAccessibility,
        /// The first read is the frame's table; the second is the query.
        reads: Rc<std::cell::Cell<u32>>,
    }
    impl freefall_client_core::backend::Accessibility for Failing {
        fn tree(&mut self, t: TargetBinding, r: [f64; 4], f: [u32; 2]) -> Result<Vec<AxNode>, String> {
            let n = self.reads.get() + 1;
            self.reads.set(n);
            if n > 1 {
                return Err("at-spi: the bus is gone".into());
            }
            self.inner.tree(t, r, f)
        }
        fn act(&mut self, _t: TargetBinding, _e: &AxElement, _a: &AxAction) -> Result<&'static str, String> {
            Ok("ax-press")
        }
    }
    let (mut backends, _h) = fakes::backends(Some(APP));
    backends.ax = Box::new(Failing {
        inner: fakes::FakeAccessibility::default(),
        reads: Rc::new(std::cell::Cell::new(0)),
    });
    let (mut c, mut brain) = private_client_with(backends);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect(ev::FRAME_META);
    brain.expect("ax.elements");
    brain.say("ax.query", json!({"query_id": "q1"}));
    assert!(c.pump(T).unwrap().is_some());
    let res = brain.expect("ax.result");
    assert_eq!(res["query_id"], json!("q1"));
    assert_eq!(res["elements"], json!([]));
    assert!(
        c.log.iter().any(|l| l == "no elements: at-spi: the bus is gone"),
        "{:?}",
        c.log
    );
}

#[test]
fn a_label_that_cannot_be_read_ends_what_is_queued() {
    // It may have been "Paused". The brain never sends such a message; this is
    // about what the client does with the input it still holds.
    let left = |bad: &str| {
        let (mut c, mut brain, h) = drive_session();
        brain.say(
            "computer.commands",
            json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "wait 60"), cmd("c3", "press a")]}),
        );
        c.pump(T).unwrap();
        brain.expect("computer.command.results");
        brain.0.send_text(bad.into()).unwrap();
        std::thread::sleep(Duration::from_millis(80)); // the wait is over too
        c.pump(T).unwrap();
        c.pump(Duration::ZERO).unwrap();
        assert!(c.log.iter().any(|l| l.starts_with("bad event: ")), "{:?}", c.log);
        let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
        posted
    };
    let ended = ["key_down shift", "key_up shift"];
    for bad in [
        r#"{"type":"computer.label.updated","data":42}"#,
        r#"{"data":{"label":"Paused"}}"#,
        "not json",
    ] {
        assert_eq!(left(bad), ended, "{bad}");
    }
    // Control: another message that cannot be read leaves the task going.
    let going = left(r#"{"type":"say","data":42}"#);
    assert!(going.contains(&"key_down a".to_string()), "{going:?}");
}

/// The fake capture with windows the test can move and minimize.
struct Desk {
    inner: Box<dyn Capture>,
    windows: Rc<RefCell<Vec<WindowInfo>>>,
}

impl Capture for Desk {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.inner.displays()
    }
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        self.inner.display_bounds(display)
    }
    fn windows(&self) -> Vec<WindowInfo> {
        self.windows.borrow().clone()
    }
    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        self.inner.grab(display, plan)
    }
}

type Windows = Rc<RefCell<Vec<WindowInfo>>>;

fn desk_session(mode: Mode) -> (Client<MemTransport>, Brain, FakeHandles, Windows) {
    desk_session_on(mode, None)
}

fn desk_session_on(mode: Mode, platform: Option<&str>) -> (Client<MemTransport>, Brain, FakeHandles, Windows) {
    let (client_end, brain_end) = mem_pair();
    let (mut backends, h) = fakes::backends(Some(APP));
    let windows = Rc::new(RefCell::new(backends.capture.windows()));
    backends.capture = Box::new(Desk {
        inner: backends.capture,
        windows: windows.clone(),
    });
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.mode = mode;
    cfg.platform = platform.map(str::to_string);
    cfg.drive_consent = mode == Mode::Drive;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    h.tree.borrow_mut().push(button("Save", [10, 10, 80, 20], true));
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    (c, brain, h, windows)
}

const PRESS: &str =
    r#"{"cmd_id": "c1", "line": "press #1", "frame_seq": 1, "mode": "background", "element": {"table": "t1", "n": 1}}"#;

#[test]
fn a_press_while_the_window_is_away_says_why_and_the_task_can_go_on() {
    let minimized: fn(&mut WindowInfo) = |w| w.on_screen = false;
    let moved: fn(&mut WindowInfo) = |w| w.rect[0] += 5000.0;
    for (away, why) in [
        (minimized, "its window is minimized or on another desktop"),
        (moved, "its window is on another display"),
    ] {
        let (mut c, mut brain, h, windows) = desk_session(Mode::Background);
        let before = windows.borrow().clone();
        windows.borrow_mut().iter_mut().for_each(away);
        // No picture, and nothing said yet: a task that put it away ends as done.
        assert!(!c.capture_once().unwrap());
        assert!(brain.idle());
        assert_eq!(c.frames_held(), None);

        let click = json!({"cmd_id": "c2", "line": "click 20 20", "frame_seq": 1, "mode": "background"});
        let mut press = serde_json::from_str::<Value>(PRESS).unwrap();
        brain.say("computer.commands", json!({ "cmds": [press.clone(), click] }));
        c.pump(T).unwrap();
        assert_eq!(brain.expect("client.state")["frames_held"], why, "before the results");
        let results = brain.expect("computer.command.results");
        assert_eq!(results["results"][0]["error"], "off_target_window");
        assert_eq!(results["results"][1]["error"], "off_target_window");
        assert!(!c.capture_once().unwrap());
        assert!(brain.idle(), "the reason goes out once");
        assert_eq!(c.frames_held(), Some(why));
        assert!(h.acted.borrow().is_empty() && h.posted.borrow().is_empty());

        *windows.borrow_mut() = before;
        assert!(c.capture_once().unwrap());
        let state = brain.expect("client.state");
        assert!(state.get("frames_held").is_none(), "{state}");
        assert_eq!(brain.expect("media")["seq"], 2);
        brain.expect(ev::FRAME_META);
        press["frame_seq"] = json!(2);
        press["element"]["table"] = brain.expect(ev::AX_ELEMENTS)["table"].take();
        let r = command(&mut brain, &mut c, json!([press]));
        assert_eq!(r[0]["ok"], true, "{r:?}");
        assert_eq!(h.acted.borrow().len(), 1);
        assert_eq!(c.frames_held(), None);
    }
}

#[test]
fn a_closed_app_other_modes_and_a_second_window_are_not_held() {
    // The app has closed its last window: that is no window to wait for.
    let (mut c, mut brain, _h, windows) = desk_session(Mode::Background);
    windows.borrow_mut().clear();
    let press = serde_json::from_str::<Value>(PRESS).unwrap();
    command(&mut brain, &mut c, json!([press.clone()]));
    assert_eq!(c.frames_held(), None);

    // One of its windows is minimized and the other can be seen.
    let (mut c, mut brain, _h, windows) = desk_session(Mode::Background);
    let mut second = windows.borrow()[0].clone();
    second.on_screen = false;
    windows.borrow_mut().insert(0, second);
    let r = command(&mut brain, &mut c, json!([press]));
    assert_eq!((&r[0]["ok"], c.frames_held()), (&json!(true), None));

    // Drive brings the window to the front itself.
    let (mut c, mut brain, _h, windows) = desk_session(Mode::Drive);
    windows.borrow_mut()[0].on_screen = false;
    let mut press = serde_json::from_str::<Value>(PRESS).unwrap();
    press["mode"] = json!("drive");
    command(&mut brain, &mut c, json!([press]));
    assert_eq!(c.frames_held(), None);
}

#[test]
fn a_line_refused_while_the_window_is_away_ends_the_select_all() {
    let (mut c, mut brain, h, windows) = desk_session_on(Mode::Background, Some("windows"));
    h.tree.borrow_mut().push(AxNode {
        role: "field".into(),
        title: Some("Doc".into()),
        enabled: true,
        owner: Some(APP),
        rect: [300, 400, 200, 30],
        ..Default::default()
    });
    // A new picture, and the numbered list that belongs to it.
    let look = |c: &mut Client<MemTransport>, brain: &mut Brain| {
        assert!(c.capture_once().unwrap());
        loop {
            let (kind, data) = brain.next();
            if kind == ev::AX_ELEMENTS {
                while !brain.idle() {}
                return (data["frame_seq"].clone(), data["table"].clone());
            }
        }
    };
    let line = |line: &str, seen: &(Value, Value)| {
        json!({"cmd_id": "c", "line": line, "frame_seq": seen.0, "mode": "background",
               "element": {"table": seen.1, "n": 2}})
    };
    let seen = look(&mut c, &mut brain);
    let r = command(&mut brain, &mut c, json!([line("press ctrl+a", &seen)]));
    assert_eq!(r[0]["observed"]["via"], "ax-select-all", "{}", r[0]);

    let before = windows.borrow().clone();
    windows.borrow_mut().iter_mut().for_each(|w| w.on_screen = false);
    brain.say(ev::COMMANDS, json!({ "cmds": [line("type #2 \"x\"", &seen)] }));
    c.pump(T).unwrap();
    brain.expect("client.state");
    let refused = brain.expect(ev::COMMAND_RESULTS);
    assert_eq!(refused["results"][0]["error"], "off_target_window");

    // The window is back: this text is added, it does not replace the field's.
    *windows.borrow_mut() = before;
    let seen = look(&mut c, &mut brain);
    let r = command(&mut brain, &mut c, json!([line("type #2 \"y\"", &seen)]));
    assert_eq!(r[0]["ok"], true, "{}", r[0]);
    let acted: Vec<AxAction> = h.acted.borrow().iter().map(|(_, a)| a.clone()).collect();
    assert_eq!(acted, [AxAction::Insert("y".into())]);
}

/// A PC with two screens, which the test can unplug.
struct TwoScreens {
    inner: Box<dyn Capture>,
    displays: Rc<RefCell<Vec<DisplayInfo>>>,
    windows: Windows,
}

impl Capture for TwoScreens {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.displays.borrow().clone()
    }
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        let all = self.displays.borrow();
        let d = all.iter().find(|d| d.id == display)?;
        Some([d.origin[0], d.origin[1], d.width_pt, d.height_pt])
    }
    fn windows(&self) -> Vec<WindowInfo> {
        self.windows.borrow().clone()
    }
    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        self.inner.grab(display, plan)
    }
}

/// Screen 2 is to the right of screen 1, where the app's window is.
fn two_screens(mode: Mode, private: bool) -> (Client<MemTransport>, Brain, FakeHandles, Screens) {
    let (client_end, brain_end) = mem_pair();
    let (mut backends, h) = fakes::backends(private.then_some(APP));
    let first = backends.capture.displays().remove(0);
    let second = DisplayInfo {
        id: 2,
        origin: [first.width_pt, 0.0],
        ..first.clone()
    };
    let screens = Screens {
        displays: Rc::new(RefCell::new(vec![first, second])),
        windows: Rc::new(RefCell::new(backends.capture.windows())),
    };
    backends.capture = Box::new(TwoScreens {
        inner: backends.capture,
        displays: screens.displays.clone(),
        windows: screens.windows.clone(),
    });
    let mut cfg = ClientConfig::new("freefall-test/0.1");
    cfg.mode = mode;
    cfg.platform = Some("windows".into());
    cfg.drive_consent = mode == Mode::Drive;
    if private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
    }
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "freefall/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    h.tree.borrow_mut().push(button("Save", [10, 10, 80, 20], true));
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    (c, brain, h, screens)
}

struct Screens {
    displays: Rc<RefCell<Vec<DisplayInfo>>>,
    windows: Windows,
}

#[test]
fn an_unplugged_screen_is_waited_for_and_no_other_screen_is_shared() {
    let (mut c, mut brain, h, screens) = two_screens(Mode::Drive, false);
    // Unplugged: the other screen is the main one now, at the same place.
    let mut gone = screens.displays.borrow_mut().remove(0);
    let place = screens.displays.borrow()[0].origin;
    screens.displays.borrow_mut()[0].origin = [0.0, 0.0];
    let grabs = *h.grabs.borrow();
    for _ in 0..40 {
        assert!(
            !c.capture_once().unwrap(),
            "no picture of the other screen, and the run goes on"
        );
    }
    assert_eq!(*h.grabs.borrow(), grabs);
    let why = "the shared screen is not connected";
    assert_eq!(brain.expect("client.state")["frames_held"], why);
    assert!(brain.idle(), "the reason goes out once");
    assert_eq!(c.frames_held(), Some(why));

    // The rest of the turn goes nowhere: keys too, which have no place.
    let line = |line: &str| json!({"cmd_id": "c", "line": line, "frame_seq": 1, "mode": "drive"});
    let r = command(
        &mut brain,
        &mut c,
        json!([line("press enter"), line("type \"hi\""), line("click 20 20")]),
    );
    for one in &r {
        assert_eq!(one["error"], "off_target_window", "{r:?}");
    }
    assert!(h.posted.borrow().is_empty());

    // Plugged in again, beside the other one as before.
    gone.origin = [0.0, 0.0];
    screens.displays.borrow_mut()[0].origin = place;
    screens.displays.borrow_mut().insert(0, gone);
    assert!(c.capture_once().unwrap());
    assert!(brain.expect("client.state").get("frames_held").is_none());
    assert_eq!(brain.expect("media")["seq"], 2);
    assert_eq!(brain.expect(ev::FRAME_META)["display"], 1);
    let r = command(&mut brain, &mut c, json!([line("press enter")]));
    assert_eq!(r[0]["ok"], true, "{r:?}");
}

#[test]
fn the_shared_app_is_followed_to_the_screen_that_is_left() {
    for unplugged in [true, false] {
        let (mut c, mut brain, h, screens) = two_screens(Mode::Background, true);
        // Windows moves its window to the other screen, or the person does.
        for w in screens.windows.borrow_mut().iter_mut() {
            w.rect[0] += screens.displays.borrow()[1].origin[0];
        }
        if unplugged {
            screens.displays.borrow_mut().remove(0);
        }
        // A point of the old picture means nothing any more.
        let click = json!({"cmd_id": "c2", "line": "click 20 20", "frame_seq": 1, "mode": "background"});
        let r = command(&mut brain, &mut c, json!([click]));
        assert_eq!(r[0]["error"], "stale_target", "{r:?}");
        assert!(h.posted.borrow().is_empty());

        assert!(c.capture_once().unwrap());
        assert_eq!(c.frames_held(), None);
        assert_eq!(brain.expect("media")["seq"], 2);
        assert_eq!(brain.expect(ev::FRAME_META)["display"], 2);
        let mut press = serde_json::from_str::<Value>(PRESS).unwrap();
        press["frame_seq"] = json!(2);
        press["element"]["table"] = brain.expect(ev::AX_ELEMENTS)["table"].take();
        let r = command(&mut brain, &mut c, json!([press]));
        assert_eq!(r[0]["ok"], true, "{r:?}");
        assert_eq!(h.acted.borrow().len(), 1);
    }
}

#[test]
fn an_app_that_closed_with_its_screen_is_not_waited_for() {
    let (mut c, mut brain, _h, screens) = two_screens(Mode::Background, true);
    screens.windows.borrow_mut().clear();
    screens.displays.borrow_mut().remove(0);
    assert!(!c.capture_once().unwrap());
    assert!(brain.idle());
    assert_eq!(c.frames_held(), None);
}

/// A page's list without items. Each part of `list` is a text, or a button when
/// it starts with "@"; the parts of one entry stand side by side.
fn page(list: &[&[&str]]) -> Vec<AxNode> {
    let mut all = vec![];
    for (i, entry) in list.iter().enumerate() {
        for (k, part) in entry.iter().enumerate() {
            let rect = [20 + 110 * k as i64, 100 + 40 * i as i64, 100, 30];
            all.push(match part.strip_prefix('@') {
                // A web button has its name in it as a text once more.
                Some(name) => AxNode {
                    children: vec![AxNode {
                        role: "text".into(),
                        ..button(name, rect, true)
                    }],
                    ..button(name, rect, true)
                },
                None => AxNode {
                    role: "text".into(),
                    ..button(part, rect, true)
                },
            });
        }
    }
    all
}

#[test]
fn our_own_text_beside_a_button_does_not_make_it_another_one() {
    // Posts, each with a comment box and a button, as rows and without.
    let posts = |written: &str, rows: bool| -> Vec<AxNode> {
        let mut all = page(&[&["Ada's post", "@Send"], &["Bob's post", "@Send"]]);
        let mut comment = button("Comment", [240, 100, 100, 30], true);
        comment.role = "field".into();
        comment.value = Some(written.into());
        // A web box has what is written in it as a text of its own.
        comment.children = vec![AxNode {
            role: "text".into(),
            ..button(written, [240, 100, 100, 30], true)
        }];
        all.insert(1, comment);
        if !rows {
            return all;
        }
        let row = |children: Vec<AxNode>, y: i64| AxNode {
            role: "row".into(),
            title: None,
            children,
            ..button("", [20, y, 400, 40], true)
        };
        let bob = all.split_off(3);
        vec![row(all, 95), row(bob, 135)]
    };
    for rows in [false, true] {
        let (mut c, mut brain, h) = session(Mode::Background, true);
        *h.tree.borrow_mut() = posts("", rows);
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        let table = brain.expect("ax.elements");
        let elements = table["elements"].as_array().unwrap();
        let send = &elements.iter().find(|e| e["title"] == "Send").unwrap()["n"];
        *h.tree.borrow_mut() = posts("Congratulations", rows);
        let result = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id": "c1", "line": format!("press #{send}"), "frame_seq": 1, "mode": "background",
                    "element": {"table": "t1", "n": send}}]),
        );
        assert_eq!(result[0]["error"], Value::Null, "rows: {rows}");
    }
}

#[test]
fn a_numbered_press_in_a_list_without_items_stays_with_its_entry() {
    let (milk, bread, eggs): (&[&str], &[&str], &[&str]) =
        (&["Milk", "@Remove"], &["Bread", "@Remove"], &["Eggs", "@Remove"]);
    let (head, foot): (&[&str], &[&str]) = (&["Cart"], &["Total"]);
    // The press is planned for the `n`th such button before; `pressed`: it still lands.
    for (n, before, after, pressed) in [
        (1, vec![head, milk, bread, foot], vec![head, milk, bread, foot], true),
        // "Remove the first two": the first is gone, the third moved up.
        (
            1,
            vec![head, milk, bread, eggs, foot],
            vec![head, bread, eggs, foot],
            false,
        ),
        (
            0,
            vec![head, milk, bread, foot],
            vec![head, eggs, milk, bread, foot],
            false,
        ),
        // One was in the list, a second came in on top.
        (0, vec![milk], vec![eggs, milk], false),
        // The last one, and one more below it.
        (1, vec![head, milk, bread], vec![head, milk, bread, eggs], true),
        // The name behind the button.
        (
            1,
            vec![&["@Done", "Milk"], &["@Done", "Bread"], &["@Done", "Eggs"]],
            vec![&["@Done", "Bread"], &["@Done", "Eggs"]],
            false,
        ),
        (
            0,
            vec![head, &["@Done", "Milk"], &["@Done", "Bread"]],
            vec![head, &["@Done", "Eggs"], &["@Done", "Milk"], &["@Done", "Bread"]],
            false,
        ),
        // The button above says something else once it was pressed.
        (
            0,
            vec![&["Shirt", "@Follow", "@Add"], &["Hat", "@Add"], &["Cap", "@Add"]],
            vec![&["Shirt", "@Following", "@Add"], &["Hat", "@Add"], &["Cap", "@Add"]],
            false,
        ),
        (
            1,
            vec![&["Shirt", "@Add"], &["Hat", "@Add"], &["Cap", "@Add"]],
            vec![&["Shirt", "@Added"], &["Hat", "@Add"], &["Cap", "@Add"]],
            true,
        ),
        // Only numbers changed: a price or a clock in the same entry.
        (
            1,
            vec![milk, &["Bread", "2 min ago", "@Remove"]],
            vec![milk, &["Bread", "3 min ago", "@Remove"]],
            true,
        ),
        // Not so when the numbers tell the entries apart and the list moved.
        (
            0,
            vec![&["Invoice 1", "@Pay"], &["Invoice 2", "@Pay"], &["Invoice 3", "@Pay"]],
            vec![&["Invoice 2", "@Pay"], &["Invoice 3", "@Pay"]],
            false,
        ),
        // No words beside them: as before.
        (0, vec![&["@Up"], &["@Up"]], vec![&["@Up"], &["@Up"]], true),
        // The only button of its kind is not asked where it stands.
        (0, vec![&["Draft saved", "@Send"]], vec![&["Saving", "@Send"]], true),
    ] {
        let (mut c, mut brain, h) = session(Mode::Background, true);
        *h.tree.borrow_mut() = page(&before);
        assert!(c.capture_once().unwrap());
        brain.expect("media");
        brain.expect("media.frame.meta");
        let table = brain.expect("ax.elements");
        let last = before
            .iter()
            .flat_map(|e| e.iter())
            .filter_map(|p| p.strip_prefix('@'))
            .next_back()
            .unwrap();
        let elements = table["elements"].as_array().unwrap();
        let e = elements
            .iter()
            .filter(|e| e["role"] == "button" && e["title"] == last)
            .nth(n)
            .unwrap();
        *h.tree.borrow_mut() = page(&after);
        let result = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id": "c1", "line": format!("press #{}", e["n"]), "frame_seq": 1, "mode": "background",
                    "element": {"table": "t1", "n": e["n"]}}]),
        );
        let error = if pressed { Value::Null } else { json!("stale_target") };
        assert_eq!(result[0]["error"], error, "{n}: {before:?} -> {after:?}");
        assert_eq!(h.acted.borrow().len(), usize::from(pressed));
    }
}
