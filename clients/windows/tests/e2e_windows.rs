//! End to end on a real Windows desktop (the windows-latest runner): the real
//! backends against the Win32 fixture app and the real brain with a scripted
//! fake model. Private mode, background mode: the client reads the fixture's
//! UI Automation tree, the scripted planner types into the Name field and
//! presses the button by element number, and the fixture reports the press.
//! Also: a full-screen frame, and the hooks seeing Esc twice.
//!
//! These inject input and capture the screen, so they only run when
//! FREEFALL_WINDOWS_E2E=1 (CI sets it); elsewhere they return at once. With
//! it set, the Private-mode test needs FREEFALL_PYTHON pointing at a Python
//! with the brain installed, and fails without it rather than skipping.
#![cfg(windows)]

use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use freefall_client_core::backend::{Accessibility, AxAction, Backends, Capture, Frame};
use freefall_client_core::privacy::{self, AxNode, CapturePlan, CaptureScope, TargetBinding, WindowInfo};
use freefall_client_core::protocol::{AxElement, BrainEvent, DisplayInfo, Mode};
use freefall_client_core::safety::{Decision, InputArbiter};
use freefall_client_core::transport::WsTransport;
use freefall_client_core::{Client, ClientConfig};
use freefall_windows::apps::{self, Refusal, StartApp};
use freefall_windows::{CLIENT_NAME, win};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Power::{CallNtPowerInformation, SystemExecutionState};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos};

const SECRET: &str = "fixture-secret-7f3a";

fn enabled() -> bool {
    if std::env::var("FREEFALL_WINDOWS_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: set FREEFALL_WINDOWS_E2E=1 on a Windows desktop you can give to the test");
        return false;
    }
    true
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn lines(child: &mut Child) -> Receiver<String> {
    let (tx, rx) = channel();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

/// The real brain with the scripted fake model, reading its replies from `script`.
/// Only called once `enabled()`: with FREEFALL_WINDOWS_E2E=1 a missing
/// FREEFALL_PYTHON fails the test, so a CI step without it cannot pass by
/// skipping.
fn brain(script: &PathBuf) -> (Proc, String) {
    brain_owned(script, None)
}

/// [`brain`] started with `token` as its owner token: a client proving it
/// gets Drive (the brain's drive_consent rule for the app that started it).
fn brain_owned(script: &PathBuf, token: Option<&str>) -> (Proc, String) {
    let python = std::env::var("FREEFALL_PYTHON")
        .expect("FREEFALL_WINDOWS_E2E=1 needs FREEFALL_PYTHON: a Python with the brain installed");
    let root = repo();
    let data = root.join(".scratch").join("fake-brain-windows");
    std::fs::create_dir_all(&data).unwrap();
    let mut child = Command::new(python)
        .arg(root.join("clients").join("scripts").join("fake_brain.py"))
        .args(["--provider", "fake:scripted", "--data-dir"])
        .arg(&data)
        .current_dir(&root)
        .env("FREEFALL_FAKE_SCRIPT_FILE", script)
        .env_remove("FREEFALL_OWNER_TOKEN")
        .envs(token.map(|t| ("FREEFALL_OWNER_TOKEN", t)))
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("OPENROUTER_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start the fake brain");
    let rx = lines(&mut child);
    let line = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("fake brain printed no port");
    let port = line
        .trim()
        .strip_prefix("PORT ")
        .unwrap_or_else(|| panic!("fake brain said {line:?}"))
        .to_string();
    (Proc(child), format!("ws://127.0.0.1:{port}/v1/session"))
}

struct Fixture {
    _proc: Proc,
    pid: u32,
    out: Receiver<String>,
}

fn fixture() -> Fixture {
    fixture_with(&[])
}

fn fixture_with(args: &[&str]) -> Fixture {
    let mut child = Command::new(env!("CARGO_BIN_EXE_freefall-fixture"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the fixture");
    let out = lines(&mut child);
    let ready = out.recv_timeout(Duration::from_secs(10)).expect("fixture not ready");
    let pid = ready
        .strip_prefix("ready pid=")
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("{ready:?}"));
    Fixture {
        _proc: Proc(child),
        pid,
        out,
    }
}

/// Records every tree the real backend returns.
struct RecordingAx {
    inner: Box<dyn Accessibility>,
    trees: Rc<RefCell<Vec<Vec<AxNode>>>>,
    reads: Rc<RefCell<Vec<TargetBinding>>>,
}

impl Accessibility for RecordingAx {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.reads.borrow_mut().push(target);
        let t = self.inner.tree(target, region, frame)?;
        self.trees.borrow_mut().push(t.clone());
        Ok(t)
    }
    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        self.inner.act(target, element, action)
    }
}

/// Owner, width and height of one captured frame.
type FrameRecord = (Option<TargetBinding>, u32, u32);

/// Records the owner and size of every frame.
struct RecordingCapture {
    inner: Box<dyn Capture>,
    frames: Rc<RefCell<Vec<FrameRecord>>>,
}

impl Capture for RecordingCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.inner.displays()
    }
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        self.inner.display_bounds(display)
    }
    fn windows(&self) -> Vec<WindowInfo> {
        self.inner.windows()
    }
    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let f = self.inner.grab(display, plan)?;
        assert_eq!(&f.jpeg[..2], &[0xFF, 0xD8], "a JPEG");
        self.frames.borrow_mut().push((f.owner, f.width, f.height));
        Ok(f)
    }
}

fn values(nodes: &[AxNode], out: &mut Vec<String>) {
    for n in nodes {
        out.extend(n.value.clone());
        out.extend(n.title.clone());
        out.extend(n.label.clone());
        values(&n.children, out);
    }
}

#[test]
fn private_background_session_types_and_presses_through_ui_automation() {
    if !enabled() {
        return;
    }
    let script = repo().join(".scratch").join("windows-e2e-script.txt");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, "done \"nothing yet\"\n").unwrap();
    let (_brain, url) = brain(&script);
    win::init().unwrap();
    let fx = fixture();

    let deadline = Instant::now() + Duration::from_secs(10);
    let target = loop {
        match win::find_target("freefall-fixture") {
            Ok(t) => break t,
            Err(e) if Instant::now() > deadline => panic!("{e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    assert_eq!(target.pid, fx.pid);

    // A Background session: focus-stealing UIA actions are refused (#747);
    // typing (SetValue) and pressing (Invoke) still run.
    let mut b = win::backends(Some(target), true).unwrap();
    let trees = Rc::new(RefCell::new(Vec::new()));
    let reads = Rc::new(RefCell::new(Vec::new()));
    let frames = Rc::new(RefCell::new(Vec::new()));
    b.ax = Box::new(RecordingAx {
        inner: b.ax,
        trees: trees.clone(),
        reads: reads.clone(),
    });
    b.capture = Box::new(RecordingCapture {
        inner: b.capture,
        frames: frames.clone(),
    });

    let mut cfg = ClientConfig::new(CLIENT_NAME);
    cfg.mode = Mode::Background;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "freefall-fixture".into(),
    };
    assert_eq!(cfg.platform.as_deref(), Some("windows"));
    let t = WsTransport::connect(&url, Duration::from_secs(5)).unwrap();
    let mut c = Client::new(cfg, t, b);
    c.start(Duration::from_secs(10)).unwrap();
    assert!(c.capture_once().unwrap(), "first Private-mode frame: {:?}", c.log);

    // Number the elements exactly as the client did, then script the planner.
    let (owner, w, h) = *frames.borrow().last().unwrap();
    assert_eq!(owner, Some(target), "Private-mode frames come from the target only");
    let tree = trees.borrow().last().unwrap().clone();
    let (table, _) = privacy::element_table(&tree, target, [w, h]);
    let field = table
        .iter()
        .find(|e| e.role == "field")
        .unwrap_or_else(|| panic!("no field in {table:?}"));
    let button = table
        .iter()
        .find(|e| e.title.as_deref() == Some("Press me"))
        .unwrap_or_else(|| panic!("no button in {table:?}"));
    assert_eq!(
        table.iter().filter(|e| e.role == "field").count(),
        1,
        "the password field is never listed: {table:?}"
    );
    std::fs::write(
        &script,
        format!(
            "type #{} \"hello from freefall\"\npress #{}\ndone \"typed and pressed\"\n",
            field.n.unwrap(),
            button.n.unwrap()
        ),
    )
    .unwrap();

    c.send_text("fill in the name and press the button").unwrap();
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut last = Instant::now();
    loop {
        assert!(
            Instant::now() < deadline,
            "task did not finish: {:?} {:?}",
            c.results,
            c.log
        );
        if let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::from_millis(100)).unwrap()
            && t.state == "done"
        {
            break;
        }
        if last.elapsed() > Duration::from_millis(500) {
            c.capture_once().unwrap();
            last = Instant::now();
        }
    }
    let via: Vec<String> = c
        .results
        .iter()
        .map(|r| r.observed.as_ref().map(|o| o["via"].to_string()).unwrap_or_default())
        .collect();
    assert!(c.results.iter().all(|r| r.ok), "{:?}", c.results);
    assert!(via.iter().any(|v| v.contains("ax-value")), "{via:?}");
    assert!(via.iter().any(|v| v.contains("ax-press")), "{via:?}");
    let pressed = fx
        .out
        .recv_timeout(Duration::from_secs(5))
        .expect("the fixture saw no press");
    assert_eq!(pressed, "pressed name=hello from freefall");

    // Privacy: the secret never left the client, nothing else was read.
    let mut seen = Vec::new();
    for t in trees.borrow().iter() {
        values(t, &mut seen);
    }
    assert!(
        !seen.iter().any(|v| v.contains(SECRET)),
        "the password field was read: {seen:?}"
    );
    assert!(reads.borrow().iter().all(|r| *r == target));
    assert!(frames.borrow().iter().all(|(o, _, _)| *o == Some(target)));
}

/// What Windows is asked to keep on, over all programs: 1 the PC, 2 the screen.
fn kept_on() -> u32 {
    let mut state = 0u32;
    // SAFETY: the out parameter is one u32, as this level gives.
    let answer = unsafe {
        CallNtPowerInformation(
            SystemExecutionState,
            None,
            0,
            Some((&raw mut state).cast()),
            size_of::<u32>() as u32,
        )
    };
    answer.ok().unwrap();
    state & 3
}

#[test]
fn the_pc_stays_awake_from_the_first_picture_to_the_end() {
    if !enabled() {
        return;
    }
    win::init().unwrap();
    let before = kept_on();
    if before != 0 {
        eprintln!("skipped: another program keeps this PC awake ({before})");
        return;
    }
    let mut b = win::backends(None, false).unwrap();
    assert_eq!(kept_on(), 0, "nothing yet: the consent comes first");
    let bounds = b.capture.display_bounds(1).unwrap();
    let plan = privacy::plan_capture(&CaptureScope::FullScreen { display: 1 }, bounds, &[]).unwrap();
    b.capture.grab(1, &plan).unwrap();
    assert_eq!(kept_on(), 1);
    let screen = win::awake::Awake::screen();
    assert_eq!(kept_on(), 3);
    drop(screen);
    drop(b);
    assert_eq!(kept_on(), 0);
    eprintln!("awake e2e: held and given back");
}

#[test]
fn full_screen_capture_sends_the_primary_display() {
    if !enabled() {
        return;
    }
    // Each step is logged first, so a crash in native code names its call.
    eprintln!("capture e2e: backends");
    win::init().unwrap();
    let mut b = win::backends(None, false).unwrap();
    let bounds = b.capture.display_bounds(1).unwrap();
    eprintln!("capture e2e: display 1 is {bounds:?}, grabbing");
    let plan = privacy::plan_capture(&CaptureScope::FullScreen { display: 1 }, bounds, &[]).unwrap();
    let f = b.capture.grab(1, &plan).unwrap();
    eprintln!("capture e2e: frame {}x{}", f.width, f.height);
    assert_eq!(&f.jpeg[..2], &[0xFF, 0xD8]);
    assert_eq!(f.owner, None);
    assert!(f.width as f64 <= bounds[2] && f.width <= 1920 && f.height > 0);
}

/// The backends start again on a new thread after the thread that first
/// initialized COM has exited. Without the apartment held by `win::init`,
/// the second capture backend crashed with an access violation.
#[test]
fn the_backends_start_again_after_their_first_thread_exits() {
    if !enabled() {
        return;
    }
    for round in 1..=3 {
        std::thread::spawn(move || {
            eprintln!("restart e2e: round {round}");
            win::init().unwrap();
            let b = win::backends(None, false).unwrap();
            assert!(b.capture.display_bounds(1).is_some());
        })
        .join()
        .unwrap();
    }
}

/// One Private-mode picture of the fixture's window.
fn picture(b: &mut Backends, scope: &CaptureScope) -> Frame {
    b.capture.refresh();
    let bounds = b.capture.display_bounds(1).unwrap();
    let plan = privacy::plan_capture(scope, bounds, &b.capture.windows()).unwrap();
    b.capture.grab(1, &plan).unwrap()
}

/// The fixture, its Private-mode scope, a capture that already runs, and the
/// first picture. After a change that capture must show the same as a new one.
fn watched() -> (Fixture, TargetBinding, CaptureScope, Backends, Frame) {
    win::init().unwrap();
    let f = fixture();
    let target = win::find_target("freefall-fixture").unwrap();
    assert_eq!(target.pid, f.pid);
    let scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "freefall-fixture".into(),
    };
    let mut running = win::backends(Some(target), true).unwrap();
    let first = picture(&mut running, &scope);
    (f, target, scope, running, first)
}

#[test]
fn the_picture_after_several_changes_shows_the_last_one() {
    if !enabled() {
        return;
    }
    let (_f, target, scope, mut running, first) = watched();
    for _ in 0..5 {
        let tree = running
            .ax
            .tree(target, [120.0, 120.0, 440.0, 200.0], [440, 200])
            .unwrap();
        let (table, _) = privacy::element_table(&tree, target, [440, 200]);
        let field = table.iter().find(|e| e.role == "field").unwrap();
        running
            .ax
            .act(target, field, &AxAction::Insert("word ".into()))
            .unwrap();
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(700));
    let after = picture(&mut running, &scope);
    let fresh = picture(&mut win::backends(Some(target), true).unwrap(), &scope);
    assert!(first.jpeg != fresh.jpeg, "the typed words can be seen");
    assert!(
        after.jpeg == fresh.jpeg,
        "the picture after typing shows an earlier moment"
    );
}

#[test]
fn a_window_that_grows_and_then_stays_still_is_captured_whole() {
    if !enabled() {
        return;
    }
    let (_f, target, scope, mut running, first) = watched();
    let hwnd = win::probe::hwnd(win::probe::windows().iter().find(|(_, w)| w.owner == target).unwrap().0);
    // SAFETY: the fixture's own window; no activation and no move.
    unsafe { SetWindowPos(hwnd, None, 0, 0, 700, 420, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let after = picture(&mut running, &scope);
    let fresh = picture(&mut win::backends(Some(target), true).unwrap(), &scope);
    assert_eq!((after.width, after.height), (fresh.width, fresh.height));
    assert!(
        after.width > first.width && after.jpeg == fresh.jpeg,
        "the grown window is cut off"
    );
}

/// The fixture with its dialog open: the target, the dialog and its bounds.
fn with_dialog(args: &[&str]) -> (Fixture, TargetBinding, HWND, [f64; 4]) {
    win::init().unwrap();
    let fx = fixture_with(args);
    let deadline = Instant::now() + Duration::from_secs(10);
    let target = loop {
        match win::find_target("freefall-fixture") {
            Ok(t) => break t,
            Err(e) if Instant::now() > deadline => panic!("{e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    assert_eq!(target.pid, fx.pid);
    let dialog = win::probe::raw_windows()
        .into_iter()
        .find(|w| w.pid == target.pid && w.class == "FreefallFixtureDialog")
        .expect("the dialog is open");
    (fx, target, win::probe::hwnd(dialog.hwnd), dialog.rect())
}

#[test]
fn a_dialog_its_app_keeps_out_of_captures_is_not_drawn() {
    if !enabled() {
        return;
    }
    // WDA_MONITOR and WDA_EXCLUDEFROMCAPTURE.
    for affinity in ["--affinity=1", "--affinity=17"] {
        let (_fx, _, dialog, rect) = with_dialog(&["--dialog", affinity]);
        assert_eq!(win::paint::window(dialog, rect), Ok(None), "{affinity}");
    }
}

#[test]
fn private_mode_shares_an_open_dialog_with_its_window() {
    if !enabled() {
        return;
    }
    let (_fx, target, dialog, [x, y, w, h]) = with_dialog(&["--dialog"]);
    let mut b = win::backends(Some(target), true).unwrap();
    let scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "freefall-fixture".into(),
    };
    let bounds = b.capture.display_bounds(1).unwrap();
    let plan = privacy::plan_capture(&scope, bounds, &b.capture.windows()).unwrap();
    // The window is 120 to 560 across, the dialog reaches 720.
    assert!(plan.region[0] + plan.region[2] > 700.0, "{:?}", plan.region);
    let f = b.capture.grab(1, &plan).unwrap();
    assert_eq!(f.owner, Some(target));

    let img = win::paint::window(dialog, [x, y, w, h])
        .unwrap()
        .expect("it drew something");
    assert_eq!(
        [img.width as f64, img.height as f64],
        [w, h],
        "exactly its visible bounds"
    );
    let middle = (img.height / 2 * img.width + img.width / 2) as usize * 4;
    assert_eq!(
        img.data[middle..middle + 3],
        [0x32, 0x96, 0xC8],
        "its own pixels, as BGR"
    );
}

#[test]
fn the_hooks_see_the_users_escape_twice_and_ignore_the_agents() {
    if !enabled() {
        return;
    }
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_ESCAPE,
    };
    let monitor = win::monitor::Monitor::start().unwrap();
    let esc = |extra: usize| {
        let key = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_ESCAPE,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: extra,
                },
            },
        };
        let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
        // SAFETY: two initialized keyboard records.
        unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
        std::thread::sleep(Duration::from_millis(50));
    };
    // The agent's own Esc (tagged) twice: ignored.
    esc(freefall_windows::keys::EXTRA_INFO);
    esc(freefall_windows::keys::EXTRA_INFO);
    std::thread::sleep(Duration::from_millis(200));
    let mut a = InputArbiter::new();
    let decisions: Vec<Decision> = monitor.drain().into_iter().map(|e| a.observe(e, true)).collect();
    assert!(!decisions.is_empty(), "the hooks saw nothing");
    assert!(decisions.iter().all(|d| *d == Decision::Ignore), "{decisions:?}");
    // The same keys untagged (as if the user pressed them): Esc twice stops everything.
    esc(0);
    esc(0);
    std::thread::sleep(Duration::from_millis(200));
    let decisions: Vec<Decision> = monitor.drain().into_iter().map(|e| a.observe(e, true)).collect();
    assert!(decisions.contains(&Decision::KillAll), "{decisions:?}");
}

/// The person types in one window of an app while a Background task works in
/// another window of it, or in another app altogether.
#[test]
fn background_keys_stay_in_the_window_the_task_works_in() {
    if !enabled() {
        return;
    }
    use freefall_client_core::lines::Button;
    use freefall_client_core::plan::PlannedEvent;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT, SendInput,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetDlgItem, GetForegroundWindow, SendMessageW, SetCursorPos, WM_GETTEXT,
    };
    use windows::core::{PCWSTR, w};

    win::init().unwrap();
    let fx = fixture_with(&["--second"]);
    std::thread::sleep(Duration::from_millis(500));
    let target = win::find_target("freefall-fixture").unwrap();
    assert_eq!(target.pid, fx.pid);
    // SAFETY: looks up the fixture's windows and their Name fields.
    let window = |title: PCWSTR| unsafe { FindWindowW(w!("FreefallFixture"), title) }.unwrap();
    let name = |h: HWND| unsafe { GetDlgItem(Some(h), 1) }.unwrap();
    let (task, mine) = (window(w!("Freefall Fixture")), window(w!("Freefall Fixture 2")));
    let text = |h: HWND| {
        std::thread::sleep(Duration::from_millis(300));
        let mut b = [0u16; 256];
        // SAFETY: the buffer outlives the call and its length is passed.
        let n = unsafe {
            SendMessageW(
                name(h),
                WM_GETTEXT,
                Some(WPARAM(256)),
                Some(LPARAM(b.as_mut_ptr() as isize)),
            )
        };
        String::from_utf16_lossy(&b[..n.0 as usize])
    };
    // The person's own click, not Freefall's.
    let person_clicks = |x: i32, y: i32| {
        let mouse = |flags: MOUSE_EVENT_FLAGS| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        // SAFETY: two initialized mouse records on the runner's desktop.
        unsafe {
            SetCursorPos(x, y).unwrap();
            SendInput(
                &[mouse(MOUSEEVENTF_LEFTDOWN), mouse(MOUSEEVENTF_LEFTUP)],
                size_of::<INPUT>() as i32,
            );
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    let types = |t: &str| [PlannedEvent::Unicode { text: t.into() }];
    let enter = [
        PlannedEvent::KeyDown { key: "return".into() },
        PlannedEvent::KeyUp { key: "return".into() },
    ];
    // The Name fields are at 100,12 in windows at 120,120 and 600,120.
    let (task_at, mine_at) = ((300.0, 145.0), (780, 145));

    person_clicks(mine_at.0, mine_at.1);
    assert_eq!(
        unsafe { GetForegroundWindow() },
        mine,
        "the person's window is in front"
    );
    let mut b = win::backends(Some(target), true).unwrap();
    let post = |b: &mut freefall_client_core::backend::Backends, e: &[PlannedEvent]| {
        b.input.post(e, Mode::Background, Some(target))
    };

    // One window works as before: the task is in the window that was in front.
    post(&mut b, &types("a")).unwrap();
    assert_eq!((text(task), text(mine)), (String::new(), "a".into()));

    // A numbered line acted in the first one, then the person goes on typing.
    let click = [
        PlannedEvent::MouseMove {
            x: task_at.0,
            y: task_at.1,
        },
        PlannedEvent::MouseDown { button: Button::Left },
        PlannedEvent::MouseUp { button: Button::Left },
    ];
    for by_click in [false, true] {
        if by_click {
            post(&mut b, &click).unwrap();
        } else {
            b.input.acted_in(task.0 as i64, task_at);
        }
        person_clicks(mine_at.0, mine_at.1);
        for line in [&types("b")[..], &enter] {
            assert_eq!(post(&mut b, line).unwrap_err(), "other_window", "by click: {by_click}");
        }
        assert_eq!((text(task), text(mine)), (String::new(), "a".into()));
    }

    // Another app in front: the keys still reach the field typed in last.
    let other = fixture();
    person_clicks(300, 145);
    let front = unsafe { GetForegroundWindow() };
    assert!(front != task && front != mine, "another app is in front");
    post(&mut b, &types("c")).unwrap();
    post(&mut b, &enter).unwrap();
    assert_eq!((text(task), text(mine)), ("c".into(), "a".into()));
    let got = fx.out.recv_timeout(Duration::from_secs(5)).expect("no Return arrived");
    assert_eq!(got, "return in 1 of Freefall Fixture");
    assert_eq!(unsafe { GetForegroundWindow() }, front, "it stays in front");

    // A field typed in by number, then Return, as in a search.
    let tree = b.ax.tree(target, [0.0, 0.0, 1100.0, 400.0], [1100, 400]).unwrap();
    let (table, _) = privacy::element_table(&tree, target, [1100, 400]);
    let field = table
        .iter()
        .find(|e| e.role == "field" && e.window == Some(task.0 as i64))
        .unwrap_or_else(|| panic!("no field of the task's window in {table:?}"));
    b.ax.act(target, field, &AxAction::Insert("d".into())).unwrap();
    b.input.acted_in(task.0 as i64, task_at);
    eprintln!(
        "the other app is still in front: {}",
        unsafe { GetForegroundWindow() } == front
    );
    post(&mut b, &enter).unwrap();
    assert_eq!((text(task), text(mine)), ("cd".into(), "a".into()));
    let got = fx.out.recv_timeout(Duration::from_secs(5)).expect("no Return arrived");
    assert_eq!(got, "return in 1 of Freefall Fixture");
    assert!(other.out.try_recv().is_err());
}

/// The program must get the text typed by number, not only its text box.
fn text_typed_by_number_is_what_the_program_saves(kind: &str) {
    if !enabled() {
        return;
    }
    win::init().unwrap();
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("bound_text_box.ps1");
    let mut child = Command::new("powershell.exe")
        .args(["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
        .arg(kind)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .expect("start Windows PowerShell");
    let out = lines(&mut child);
    let app = Proc(child);
    let ready = out
        .recv_timeout(Duration::from_secs(60))
        .expect("the window did not open");
    assert_eq!(ready, format!("ready pid={}", app.0.id()));
    // Another window opens and is in front.
    let _front = fixture();
    std::thread::sleep(Duration::from_millis(500));
    let target = win::find_target("powershell").unwrap();
    assert_eq!(target.pid, app.0.id());
    let mut b = win::backends(Some(target), true).unwrap();
    for (role, action) in [("field", AxAction::Insert(" new".into())), ("button", AxAction::Press)] {
        let tree = b.ax.tree(target, [600.0, 100.0, 400.0, 240.0], [400, 240]).unwrap();
        let (table, _) = privacy::element_table(&tree, target, [400, 240]);
        let named = |e: &&AxElement| e.role == role && (role == "field" || e.title.as_deref() == Some("Save"));
        let element = table
            .iter()
            .find(named)
            .unwrap_or_else(|| panic!("no {role} in {table:?}"));
        b.ax.act(target, element, &action).unwrap();
        std::thread::sleep(Duration::from_millis(300));
    }
    let saved = out.recv_timeout(Duration::from_secs(10)).expect("Save printed nothing");
    assert_eq!(saved, "saved old new");
}

#[test]
fn text_typed_by_number_is_what_a_wpf_program_saves() {
    text_typed_by_number_is_what_the_program_saves("wpf");
}

#[test]
fn text_typed_by_number_is_what_a_windows_forms_program_saves() {
    text_typed_by_number_is_what_the_program_saves("forms");
}

/// Drive mode is not reachable from the binary yet (runner.rs refuses it);
/// this drives the real input backend directly on the runner's desktop.
#[test]
fn drive_holds_are_tracked_released_and_kept_on_the_target() {
    if !enabled() {
        return;
    }
    use freefall_client_core::plan::PlannedEvent;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    win::init().unwrap();
    let fx = fixture();
    let deadline = Instant::now() + Duration::from_secs(10);
    let target = loop {
        match win::find_target("freefall-fixture") {
            Ok(t) => break t,
            Err(e) if Instant::now() > deadline => panic!("{e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    assert_eq!(target.pid, fx.pid);
    let mut b = win::backends(Some(target), false).unwrap();
    // SAFETY: reads key state only.
    let lshift_down = || unsafe { GetAsyncKeyState(0xA0) } < 0;

    // Full screen drive: hold shift, then a second post is not blocked by
    // the agent's own shift (the modifier guard leaves it out).
    let hold = [PlannedEvent::KeyDown { key: "shift".into() }];
    assert_eq!(b.input.post(&hold, Mode::Drive, None).unwrap(), "hid-events");
    assert!(lshift_down());
    assert_eq!(b.input.held(), ["shift"]);
    assert!(
        b.input
            .post(&[PlannedEvent::Sleep { ms: 1 }], Mode::Drive, None)
            .is_ok(),
        "own hold is not the user's"
    );
    // Esc twice, takeover and exit all go through release_all.
    assert_eq!(b.input.release_all().unwrap(), ["shift"]);
    assert!(!lshift_down(), "shift is up again");
    assert!(b.input.held().is_empty());

    // Private mode drive: a point far outside the fixture's window is refused
    // before anything is sent (the fixture sits at 120,120, 440x200).
    let away = [
        PlannedEvent::MouseMove { x: 5.0, y: 5.0 },
        PlannedEvent::MouseDown {
            button: freefall_client_core::lines::Button::Left,
        },
    ];
    assert!(
        b.input
            .post(&away, Mode::Drive, Some(target))
            .unwrap_err()
            .contains("off_target_window")
    );
    assert!(b.input.held().is_empty(), "nothing went down");
}

/// The default microphone delivers PCM16 24 kHz mono in real time
/// (WASAPI shared mode converts whatever the device runs at).
#[test]
fn the_microphone_delivers_24_khz_mono_in_real_time() {
    if !enabled() {
        return;
    }
    let mut mic = match win::audio::open_mic() {
        Ok(m) => m,
        // A runner without a microphone: say so, nothing to measure.
        Err(e) if e.contains("No device") => return eprintln!("skipped: {e}"),
        Err(e) => panic!("{e}"),
    };
    let start = Instant::now();
    let mut samples = 0usize;
    while start.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(50));
        samples += mic().unwrap().samples.len();
    }
    std::thread::sleep(Duration::from_millis(100));
    samples += mic().unwrap().samples.len();
    eprintln!("mic e2e: {samples} samples in {:?}", start.elapsed());
    // About one second's worth, give or take the device period.
    assert!((18_000..=33_000).contains(&samples), "{samples}");
}

/// The default speaker takes the Live model's voice (a near-silent tone here).
#[test]
fn the_speaker_plays_24_khz_mono() {
    use freefall_client_core::voice::{Sound, pcm_bytes};

    if !enabled() {
        return;
    }
    let mut play = match win::audio::open_speaker() {
        Ok(p) => p,
        Err(e) if e.contains("No device") => return eprintln!("skipped: {e}"),
        Err(e) => panic!("{e}"),
    };
    let tone: Vec<i16> = (0..9_600)
        .map(|i| ((i as f32 * 440.0 * std::f32::consts::TAU / 24_000.0).sin() * 300.0) as i16)
        .collect();
    play(Sound::Play(&pcm_bytes(&tone)));
    std::thread::sleep(Duration::from_millis(600));
}

/// Drive on the real desktop: the agent clicks the fixture's Name field,
/// types with SendInput (every record tagged) and clicks the button, with
/// the pointer and keyboard the user also uses. The Python brain never lets
/// a scripted model drive (scripted_ok), so an in-memory brain sends the
/// commands: this checks the client's Drive path, not a planner.
#[test]
fn drive_session_clicks_and_types_with_send_input() {
    use freefall_client_core::media;
    use freefall_client_core::protocol::{encode, ev};
    use freefall_client_core::transport::{Incoming, Transport, mem_pair};
    use serde_json::{Value, json};

    if !enabled() {
        return;
    }
    win::init().unwrap();
    let fx = fixture();
    let deadline = Instant::now() + Duration::from_secs(10);
    let target = loop {
        match win::find_target("freefall-fixture") {
            Ok(t) => break t,
            Err(e) if Instant::now() > deadline => panic!("{e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    let mut b = win::backends(Some(target), false).unwrap();
    let trees = Rc::new(RefCell::new(Vec::new()));
    let frames = Rc::new(RefCell::new(Vec::new()));
    b.ax = Box::new(RecordingAx {
        inner: b.ax,
        trees: trees.clone(),
        reads: Rc::new(RefCell::new(Vec::new())),
    });
    b.capture = Box::new(RecordingCapture {
        inner: b.capture,
        frames: frames.clone(),
    });

    let (transport, mut brain) = mem_pair();
    let (lines_tx, lines_rx) = channel::<Vec<String>>();
    let brain_side = std::thread::spawn(move || {
        let Ok(Some(Incoming::Text(create))) = brain.recv(Duration::from_secs(5)) else {
            panic!("no session.create");
        };
        let create: Value = serde_json::from_str(&create).unwrap();
        assert_eq!(create["data"]["mode"], "drive");
        assert_eq!(create["data"]["drive_consent"], true);
        let created = json!({"session": "s_1", "brain": "test"});
        brain
            .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
            .unwrap();
        let mut seq = None;
        let mut lines = None;
        let mut id = 2;
        loop {
            match brain.recv(Duration::from_millis(100)) {
                Ok(Some(Incoming::Binary(frame))) => seq = Some(media::decode(&frame).unwrap().2),
                Ok(Some(Incoming::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["type"] == ev::COMMAND_RESULTS {
                        return v["data"]["results"].clone();
                    }
                }
                Ok(None) => {}
                other => panic!("brain side: {other:?}"),
            }
            if lines.is_none() {
                lines = lines_rx.try_recv().ok();
                if let (Some(l), Some(seq)) = (&lines, seq) {
                    let cmds: Vec<Value> = l
                        .iter()
                        .enumerate()
                        .map(|(i, line)| json!({"cmd_id": format!("c_{i}"), "line": line, "frame_seq": seq, "mode": "drive"}))
                        .collect();
                    id += 1;
                    brain
                        .send_text(encode(ev::COMMANDS, Some("s_1"), 0.0, id, &json!({"cmds": cmds})))
                        .unwrap();
                }
            }
        }
    });

    let mut cfg = ClientConfig::new(CLIENT_NAME);
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "freefall-fixture".into(),
    };
    let mut c = Client::new(cfg, transport, b);
    c.start(Duration::from_secs(5)).unwrap();
    assert!(c.capture_once().unwrap(), "first frame: {:?}", c.log);
    let (_, w, h) = *frames.borrow().last().unwrap();
    let tree = trees.borrow().last().unwrap().clone();
    let (table, _) = privacy::element_table(&tree, target, [w, h]);
    let center = |e: &AxElement| (e.x + e.w / 2, e.y + e.h / 2);
    let field = table.iter().find(|e| e.role == "field").expect("a field");
    let button = table
        .iter()
        .find(|e| e.title.as_deref() == Some("Press me"))
        .expect("the button");
    let ((fx_, fy), (bx, by)) = (center(field), center(button));
    lines_tx
        .send(vec![
            format!("click {fx_} {fy}"),
            "type \"hello drive\"".into(),
            format!("click {bx} {by}"),
        ])
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while c.results.len() < 3 && Instant::now() < deadline {
        let _ = c.pump(Duration::from_millis(100));
    }
    let results = brain_side.join().unwrap();
    eprintln!("drive e2e: {results}");
    assert!(c.results.iter().all(|r| r.ok), "{:?} {:?}", c.results, c.log);
    assert_eq!(c.results.len(), 3, "{:?}", c.log);
    let via: Vec<String> = c
        .results
        .iter()
        .map(|r| r.observed.as_ref().map(|o| o["via"].to_string()).unwrap_or_default())
        .collect();
    assert!(
        via.iter().all(|v| v.contains("hid-events")),
        "real input, not UI Automation: {via:?}"
    );
    let pressed = fx
        .out
        .recv_timeout(Duration::from_secs(5))
        .expect("the fixture saw no press");
    assert_eq!(pressed, "pressed name=hello drive");
}

/// `open` finds the app on the real Start menu and starts it, and the entry
/// of a command line is known for what it is.
#[test]
fn an_app_opens_from_the_start_menu() {
    if !enabled() {
        return;
    }
    win::init().unwrap();
    let menu = win::apps::start_menu().unwrap();
    let shell = menu
        .iter()
        .find(|app| app.target.to_lowercase().ends_with(r"\cmd.exe"))
        .expect("the Start menu lists the command prompt with its target");
    let renamed = StartApp {
        name: "Calculator".into(),
        ..shell.clone()
    };
    assert_eq!(apps::find("Calculator", &[renamed], &[]), Err(Refusal::NeverOpened));

    assert!(win::find_target("notepad").is_err(), "Notepad already runs");
    // The runner's account is an administrator: with `win::apps::elevated()` nothing would open.
    let stopped = std::sync::Arc::new(freefall_windows::open_app::Start::default());
    assert!(stopped.call_off());
    let refused = win::apps::open("notepad", &[], false, &stopped).unwrap_err();
    assert_eq!(refused, "open_failed: called off");
    let pid = win::apps::open("notepad", &[], false, &Default::default()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let target = loop {
        match win::find_target("notepad") {
            Ok(t) => break t,
            Err(e) if Instant::now() > deadline => panic!("{e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", &target.pid.to_string()])
        .output();
    assert_eq!(pid, Some(target.pid), "the process is the app's own");
}

/// The same for a packaged app: the process id is the app's, not a helper's.
#[test]
fn a_packaged_app_opens_from_the_start_menu() {
    if !enabled() {
        return;
    }
    win::init().unwrap();
    let added = ["Settings".to_string()];
    let pid = win::apps::open("Settings", &added, false, &Default::default())
        .unwrap()
        .expect("a process id");
    let listed = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout).to_string();
    let _ = Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output();
    assert!(listed.contains("SystemSettings.exe"), "{listed}");
}

/// Guide's question on a real desktop: it opens on Cancel, a stop takes it
/// away, and only OK is a yes.
#[test]
fn the_guide_question_opens_on_cancel_and_goes_away_with_a_stop() {
    use freefall_windows::open_app::Start;
    use freefall_windows::win::question;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        DM_GETDEFID, FindWindowW, IDCANCEL, IDOK, PostMessageW, SendMessageW, WM_COMMAND,
    };
    use windows::core::w;

    if !enabled() {
        return;
    }
    let find = || unsafe { FindWindowW(w!("#32770"), w!("Freefall")) }.ok();
    let shown = |yes: bool| -> Option<HWND> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while find().is_some() != yes {
            assert!(Instant::now() < deadline, "box shown: {}", !yes);
            std::thread::sleep(Duration::from_millis(20));
        }
        find()
    };
    for (press, yes) in [(Some(IDOK), true), (Some(IDCANCEL), false), (None, false)] {
        let go = Start::default();
        std::thread::scope(|s| {
            let answer = s.spawn(|| question::ask("Open Calculator from the Start menu?", &go));
            let hwnd = shown(true).unwrap();
            // SAFETY: messages to a box of this process.
            unsafe {
                let default = SendMessageW(hwnd, DM_GETDEFID, None, None).0 & 0xffff;
                assert_eq!(default, IDCANCEL.0 as isize);
                match press {
                    Some(id) => PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(id.0 as usize), LPARAM(0)).unwrap(),
                    None => assert!(go.call_off()),
                }
            }
            assert_eq!(answer.join().unwrap(), yes);
            shown(false);
        });
    }
}
