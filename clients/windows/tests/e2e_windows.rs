//! End to end on a real Windows desktop (the windows-latest runner): the real
//! backends against the Win32 fixture app and the real brain with a scripted
//! fake model. Private mode, background mode: the client reads the fixture's
//! UI Automation tree, the scripted planner types into the Name field and
//! presses the button by element number, and the fixture reports the press.
//! Also: a press that opens a dialog, a full-screen frame, and the hooks seeing
//! Esc twice.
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

/// A Windows Forms button answers UI Automation only when its click code is
/// over: one that shows a dialog held the client, and the dialog could not be
/// read either. A slow click without a dialog is still waited for, but not for
/// ever: then the answer says that the click was sent, and it is not sent again.
/// A button behind the dialog is still refused, and one that closes its window
/// is an ordinary press. Another app is in front, as in Background mode.
#[test]
fn a_press_that_opens_a_dialog_comes_back_and_the_dialog_can_be_answered() {
    if !enabled() {
        return;
    }
    const FORM: &str = "Add-Type -AssemblyName System.Windows.Forms; \
        $f = New-Object Windows.Forms.Form; $b = New-Object Windows.Forms.Button; $b.Text = 'Export'; \
        $b.Add_Click({ [Console]::Out.WriteLine('asks'); \
            [Console]::Out.WriteLine([Windows.Forms.MessageBox]::Show('Export now?', 'Question')) }); \
        $s = New-Object Windows.Forms.Button; $s.Text = 'Count'; $s.Top = 40; \
        $s.Add_Click({ [Threading.Thread]::Sleep(3000); [Console]::Out.WriteLine('counted') }); \
        $l = New-Object Windows.Forms.Button; $l.Text = 'Long'; $l.Top = 80; \
        $l.Add_Click({ [Threading.Thread]::Sleep(24000); [Console]::Out.WriteLine('long done') }); \
        $c = New-Object Windows.Forms.Button; $c.Text = 'Leave'; $c.Top = 120; \
        $c.Add_Click({ [Console]::Out.WriteLine('leaves'); $f.Close() }); \
        $f.Controls.AddRange(@($b, $s, $l, $c)); $f.Add_Shown({ [Console]::Out.WriteLine('ready') }); \
        [Windows.Forms.Application]::Run($f)";
    win::init().unwrap();
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", FORM])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = lines(&mut child);
    let pid = child.id();
    let _form = Proc(child);
    // The first start of PowerShell on a fresh PC takes a while.
    assert_eq!(out.recv_timeout(Duration::from_secs(120)).as_deref(), Ok("ready"));
    let _in_front = fixture();
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let screen = b.capture.display_bounds(1).unwrap();
    let size = [screen[2] as u32, screen[3] as u32];
    let find = |b: &mut Backends, name: &str| {
        let start = Instant::now();
        loop {
            let tree = b.ax.tree(target, screen, size).unwrap();
            let (table, _) = privacy::element_table(&tree, target, size);
            if let Some(e) = table.iter().find(|e| e.title.as_deref() == Some(name)) {
                break e.clone();
            }
            assert!(start.elapsed() < Duration::from_secs(10), "no {name} in {table:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let count = find(&mut b, "Count");
    assert_eq!(b.ax.act(target, &count, &AxAction::Press), Ok("ax-press"));
    let soon = Duration::from_millis(500);
    assert_eq!(
        out.recv_timeout(soon).as_deref(),
        Ok("counted"),
        "the press waited for it"
    );
    let start = Instant::now();
    let export = find(&mut b, "Export");
    assert_eq!(b.ax.act(target, &export, &AxAction::Press), Ok("ax-press"));
    assert_eq!(out.recv_timeout(Duration::from_secs(10)).as_deref(), Ok("asks"));
    let ok = find(&mut b, "OK");
    let count = find(&mut b, "Count");
    b.ax.act(target, &count, &AxAction::Press)
        .expect_err("behind the dialog");
    assert_eq!(b.ax.act(target, &ok, &AxAction::Press), Ok("ax-press"));
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    assert_eq!(out.recv_timeout(Duration::from_secs(10)).as_deref(), Ok("OK"));
    assert!(out.recv_timeout(Duration::from_secs(4)).is_err(), "each pressed once");
    let long = find(&mut b, "Long");
    let start = Instant::now();
    let unknown = b.ax.act(target, &long, &AxAction::Press).unwrap_err();
    let took = start.elapsed();
    assert!(unknown.starts_with("click sent, effect unknown"), "{unknown}");
    assert!((20..23).contains(&took.as_secs()), "{took:?}");
    assert_eq!(out.recv_timeout(Duration::from_secs(10)).as_deref(), Ok("long done"));
    // A second click on "Long" would be handled, and heard, before this one.
    let leave = find(&mut b, "Leave");
    assert_eq!(b.ax.act(target, &leave, &AxAction::Press), Ok("ax-press"));
    assert_eq!(out.recv_timeout(Duration::from_secs(60)).as_deref(), Ok("leaves"));
}

/// An open WPF menu is read under its window and again as a window of its own.
/// Its entries, and the buttons of a dialog, are listed once: a press on an
/// entry that is listed twice is refused, as nobody can say which is meant.
#[test]
fn an_open_menu_or_dialog_is_listed_once() {
    if !enabled() {
        return;
    }
    const WINDOW: &str = "Add-Type -AssemblyName PresentationFramework; \
        $w = New-Object Windows.Window; $w.Width = 400; $w.Height = 200; \
        $m = New-Object Windows.Controls.Menu; $f = New-Object Windows.Controls.MenuItem; $f.Header = 'File'; \
        $e = New-Object Windows.Controls.MenuItem; $e.Header = 'Export'; \
        $e.Add_Click({ [Console]::Out.WriteLine('export'); \
            [void]$w.Dispatcher.BeginInvoke([Action]{ [Console]::Out.WriteLine([Windows.MessageBox]::Show($w, 'Export now?', 'Question')) }) }); \
        [void]$f.Items.Add($e); [void]$m.Items.Add($f); $w.Content = $m; \
        $w.Add_ContentRendered({ [Console]::Out.WriteLine('ready') }); [void]$w.ShowDialog()";
    win::init().unwrap();
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", WINDOW])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = lines(&mut child);
    let pid = child.id();
    let _window = Proc(child);
    assert_eq!(out.recv_timeout(Duration::from_secs(120)).as_deref(), Ok("ready"));
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let screen = b.capture.display_bounds(1).unwrap();
    let size = [screen[2] as u32, screen[3] as u32];
    for (name, heard) in [("File", ""), ("Export", "export"), ("OK", "OK")] {
        let start = Instant::now();
        let (mut same, mut seen) = (Vec::new(), 0);
        // Twice in a row, so that a menu or dialog that is still opening is all there.
        while seen < 2 {
            let tree = b.ax.tree(target, screen, size).unwrap();
            let (table, _) = privacy::element_table(&tree, target, size);
            let is = |e: &AxElement| e.title.as_deref() == Some(name) && e.role != "text";
            same = table.into_iter().filter(is).collect();
            seen = if same.is_empty() { 0 } else { seen + 1 };
            assert!(start.elapsed() < Duration::from_secs(20), "no {name}");
            std::thread::sleep(Duration::from_millis(300));
        }
        assert_eq!(same.len(), 1, "{name} is listed {} times", same.len());
        assert_eq!(b.ax.act(target, &same[0], &AxAction::Press), Ok("ax-press"), "{name}");
        if !heard.is_empty() {
            assert_eq!(out.recv_timeout(Duration::from_secs(10)).as_deref(), Ok(heard));
        }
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

/// The same once Windows has added up a new request, which can take a moment.
fn kept_on_soon(want: u32) -> u32 {
    for _ in 0..100 {
        if kept_on() == want {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    kept_on()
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
    assert_eq!(kept_on_soon(1), 1);
    let screen = win::awake::Awake::screen();
    assert_eq!(kept_on_soon(3), 3);
    drop(screen);
    drop(b);
    assert_eq!(kept_on_soon(0), 0);
    eprintln!("awake e2e: held and given back");
}

#[test]
fn an_open_modal_dialog_is_listed_first_and_marked() {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, MB_YESNO, MessageBoxW, WINDOW_EX_STYLE, WS_BORDER, WS_CHILD, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::w;
    if !enabled() {
        return;
    }
    win::init().unwrap();
    // A window of this process with a "Yes" button, and a modal message box
    // it owns over it, whose own button is "Yes" too: on a UI thread of
    // their own, which MessageBoxW keeps pumping while the box is open.
    std::thread::spawn(|| {
        // SAFETY: plain Win32 windows of this thread; MessageBoxW runs their message loop.
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Freefall modal e2e"),
                WS_POPUP | WS_BORDER | WS_VISIBLE,
                140,
                140,
                640,
                420,
                None,
                None,
                None,
                None,
            )
            .expect("window");
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                w!("Yes"),
                WS_CHILD | WS_VISIBLE,
                20,
                20,
                120,
                32,
                Some(window),
                None,
                None,
                None,
            )
            .expect("button");
            MessageBoxW(Some(window), w!("Save changes?"), w!("Freefall modal e2e"), MB_YESNO);
        }
    });
    let pid = std::process::id();
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "e2e_windows".into(),
    };
    // Read as the client does each frame, until the box is up.
    let deadline = Instant::now() + Duration::from_secs(15);
    let (table, roots) = loop {
        let bounds = b.capture.display_bounds(1).unwrap();
        if let Ok(plan) = privacy::plan_capture(&scope, bounds, &b.capture.windows()) {
            let frame = [plan.region[2].round() as u32, plan.region[3].round() as u32];
            let tree = b.ax.tree(target, plan.region, frame).unwrap();
            let (table, _) = privacy::element_table(&tree, target, frame);
            let both = table.iter().filter(|e| e.title.as_deref() == Some("Yes")).count() >= 2;
            if both || Instant::now() > deadline {
                break (table, tree.len());
            }
        }
        assert!(Instant::now() < deadline, "no window of this process to read");
        std::thread::sleep(Duration::from_millis(200));
    };
    let rows: Vec<_> = table
        .iter()
        .map(|e| (e.role.as_str(), e.title.as_deref(), e.enabled, e.layer.as_deref()))
        .collect();
    // Evidence for the log: how many top-level windows UI Automation gave,
    // and what each row says (is the covered button reported enabled?).
    eprintln!("modal e2e: {roots} top-level windows read; table {rows:?}");
    let first_plain = table.iter().position(|e| e.layer.is_none()).unwrap_or(table.len());
    assert!(first_plain > 0, "nothing marked as in the open dialog: {rows:?}");
    assert!(
        table[..first_plain]
            .iter()
            .all(|e| e.layer.as_deref() == Some("dialog")),
        "{rows:?}"
    );
    let yes = |e: &&AxElement| e.role == "button" && e.title.as_deref() == Some("Yes");
    assert!(
        table[..first_plain].iter().any(|e| yes(&e)),
        "the box's own Yes: {rows:?}"
    );
    assert!(
        table[first_plain..].iter().any(|e| yes(&e)),
        "the covered Yes behind it is still listed, after it: {rows:?}"
    );
}

#[test]
fn an_open_popup_menu_is_listed_first_and_marked() {
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateMenu, CreatePopupMenu, CreateWindowExW, MF_POPUP, MF_STRING, SetForegroundWindow, SetMenu,
        TPM_RETURNCMD, TrackPopupMenu, WINDOW_EX_STYLE, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    use windows::core::w;
    if !enabled() {
        return;
    }
    win::init().unwrap();
    // A window of this process with a "Copy" button and a menu bar (its
    // "Edit" menu closed), and a context menu with "Copy" and "Paste" open
    // over it: on a UI thread of their own, which TrackPopupMenu keeps
    // pumping while the menu is open.
    std::thread::spawn(|| {
        // SAFETY: plain Win32 windows and menus of this thread; TrackPopupMenu runs their message loop.
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Freefall menu e2e"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                140,
                140,
                640,
                420,
                None,
                None,
                None,
                None,
            )
            .expect("window");
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                w!("Copy"),
                WS_CHILD | WS_VISIBLE,
                20,
                20,
                120,
                32,
                Some(window),
                None,
                None,
                None,
            )
            .expect("button");
            let edit = CreatePopupMenu().expect("edit menu");
            AppendMenuW(edit, MF_STRING, 1, w!("Copy")).expect("edit item");
            let bar = CreateMenu().expect("menu bar");
            AppendMenuW(bar, MF_POPUP, edit.0 as usize, w!("Edit")).expect("bar item");
            SetMenu(window, Some(bar)).expect("menu bar set");
            let context = CreatePopupMenu().expect("context menu");
            AppendMenuW(context, MF_STRING, 2, w!("Copy")).expect("context item");
            AppendMenuW(context, MF_STRING, 3, w!("Paste")).expect("context item");
            let _ = SetForegroundWindow(window);
            let _ = TrackPopupMenu(context, TPM_RETURNCMD, 400, 300, None, window, None);
        }
    });
    let pid = std::process::id();
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "e2e_windows".into(),
    };
    // Read as the client does each frame, until the menu is up.
    let deadline = Instant::now() + Duration::from_secs(15);
    let (table, roots) = loop {
        let bounds = b.capture.display_bounds(1).unwrap();
        if let Ok(plan) = privacy::plan_capture(&scope, bounds, &b.capture.windows()) {
            let frame = [plan.region[2].round() as u32, plan.region[3].round() as u32];
            let tree = b.ax.tree(target, plan.region, frame).unwrap();
            let (table, _) = privacy::element_table(&tree, target, frame);
            let open = table.iter().any(|e| e.title.as_deref() == Some("Paste"));
            if open || Instant::now() > deadline {
                break (table, tree.len());
            }
        }
        assert!(Instant::now() < deadline, "no window of this process to read");
        std::thread::sleep(Duration::from_millis(200));
    };
    let rows: Vec<_> = table
        .iter()
        .map(|e| (e.role.as_str(), e.title.as_deref(), e.layer.as_deref()))
        .collect();
    eprintln!("menu e2e: {roots} top-level windows read; table {rows:?}");
    let first_plain = table.iter().position(|e| e.layer.is_none()).unwrap_or(table.len());
    let open = &rows[..first_plain];
    assert!(
        open.iter().all(|(_, _, l)| *l == Some("menu")),
        "only the open menu is marked: {rows:?}"
    );
    for name in ["Copy", "Paste"] {
        assert!(
            open.contains(&("menuitem", Some(name), Some("menu"))),
            "the open menu's {name}, first: {rows:?}"
        );
    }
    let behind = &rows[first_plain..];
    assert!(
        behind.contains(&("button", Some("Copy"), None)),
        "the covered Copy is still listed, after it: {rows:?}"
    );
    assert!(
        behind.contains(&("menuitem", Some("Edit"), None)),
        "the menu bar is not an open menu: {rows:?}"
    );
}

/// Typing a number into a slider sets it, and the app hears of it. The classic
/// one takes any text, says it worked and stays where it is.
#[test]
fn a_slider_goes_to_the_typed_number() {
    if !enabled() {
        return;
    }
    const CLASSIC: &str = "Add-Type -AssemblyName System.Windows.Forms; \
        $f = New-Object Windows.Forms.Form; $s = New-Object Windows.Forms.TrackBar; $s.AccessibleName = 'Volume'; \
        $s.Maximum = 10; $s.Add_Scroll({ [Console]::Out.WriteLine('scroll') }); \
        $s.Add_ValueChanged({ [Console]::Out.WriteLine('set ' + $s.Value) }); $f.Controls.Add($s); \
        $f.Add_Shown({ [Console]::Out.WriteLine('ready') }); [Windows.Forms.Application]::Run($f)";
    const WPF: &str = "Add-Type -AssemblyName PresentationFramework; \
        $w = New-Object Windows.Window; $w.Width = 400; $w.Height = 200; \
        $s = New-Object Windows.Controls.Slider; $s.Maximum = 10; \
        [Windows.Automation.AutomationProperties]::SetName($s, 'Volume'); \
        $s.Add_ValueChanged({ [Console]::Out.WriteLine('set ' + $s.Value) }); $w.Content = $s; \
        $w.Add_ContentRendered({ [Console]::Out.WriteLine('ready') }); [void]$w.ShowDialog()";
    win::init().unwrap();
    let mut wrong = Vec::new();
    for form in [CLASSIC, WPF] {
        let mut child = Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", form])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = lines(&mut child);
        let pid = child.id();
        let _form = Proc(child);
        assert_eq!(out.recv_timeout(Duration::from_secs(120)).as_deref(), Ok("ready"));
        let target = TargetBinding {
            pid,
            start_time: win::probe::start_time(pid).unwrap(),
        };
        let mut b = win::backends(Some(target), true).unwrap();
        let screen = b.capture.display_bounds(1).unwrap();
        let size = [screen[2] as u32, screen[3] as u32];
        let tree = b.ax.tree(target, screen, size).unwrap();
        let (table, _) = privacy::element_table(&tree, target, size);
        let slider = table.iter().find(|e| e.title.as_deref() == Some("Volume")).unwrap();
        let mut typed = |text: &str| b.ax.act(target, slider, &AxAction::Insert(text.into()));
        let soon = Duration::from_secs(3);
        for (number, heard) in [("8", "set 8"), ("3", "set 3")] {
            let did = typed(number);
            let app: Vec<String> = std::iter::from_fn(|| out.recv_timeout(soon).ok()).collect();
            println!(
                "SLIDER {} | type {number:?} -> {did:?}, the app heard {app:?}",
                slider.role
            );
            if did != Ok("ax-value") || !app.iter().any(|l| l == heard) {
                wrong.push(format!("{number}: {did:?}, {app:?}"));
            }
        }
        for text in ["11", "loud"] {
            let did = typed(text);
            println!("SLIDER {} | type {text:?} -> {did:?}", slider.role);
            if did.is_ok() || out.recv_timeout(soon).is_ok() {
                wrong.push(format!("{text}: {did:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// Two chats of one app, one exactly behind the other: the element table says
/// which one is not in front, and a press goes to the window it was listed in.
#[test]
fn two_windows_of_one_app_are_told_apart() {
    if !enabled() {
        return;
    }
    const FORMS: &str = "Add-Type -AssemblyName System.Windows.Forms; \
        $made = foreach ($n in 'Ann','Ben') { $f = New-Object Windows.Forms.Form; $f.Text = $n + ' - Chat'; \
            $f.StartPosition = 'Manual'; $b = New-Object Windows.Forms.Button; $b.Text = 'Send'; \
            $b.Add_Click({ [Console]::Out.WriteLine($this.FindForm().Text) }); $f.Controls.Add($b); $f }; \
        $made[1].Add_Shown({ $this.Activate(); [Console]::Out.WriteLine('ready') }); \
        $made[0].Show(); [Windows.Forms.Application]::Run($made[1])";
    win::init().unwrap();
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", FORMS])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = lines(&mut child);
    let pid = child.id();
    let _forms = Proc(child);
    assert_eq!(out.recv_timeout(Duration::from_secs(120)).as_deref(), Ok("ready"));
    std::thread::sleep(Duration::from_millis(500));
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let screen = b.capture.display_bounds(1).unwrap();
    let size = [screen[2] as u32, screen[3] as u32];
    let tree = b.ax.tree(target, screen, size).unwrap();
    let (table, _) = privacy::element_table(&tree, target, size);
    let send: Vec<_> = table.iter().filter(|e| e.title.as_deref() == Some("Send")).collect();
    let windows: Vec<_> = send.iter().map(|e| e.other_window.as_deref()).collect();
    assert_eq!(windows, [None, Some("Ann - Chat")], "{table:?}");
    for (button, window) in [(send[1], "Ann - Chat"), (send[0], "Ben - Chat")] {
        b.ax.act(target, button, &AxAction::Press).unwrap();
        assert_eq!(out.recv_timeout(Duration::from_secs(20)).as_deref(), Ok(window));
    }
}

/// A text set through UI Automation shows up in a drop-down and in a box with
/// several lines, but their program is not told and goes on with the old one.
/// Return after the text goes to the same box.
#[test]
fn a_program_hears_of_the_text_typed_by_number() {
    if !enabled() {
        return;
    }
    use freefall_client_core::plan::PlannedEvent;
    const FORM: &str = "Add-Type -AssemblyName System.Windows.Forms; $f = New-Object Windows.Forms.Form; $y = 0; \
        $key = { if ($_.KeyCode -eq 'Return') { $_.SuppressKeyPress = $true; \
            [Console]::Out.WriteLine($this.AccessibleName + ': Return') } }; \
        $heard = { [Console]::Out.WriteLine($this.AccessibleName + ': ' + $this.Text.Replace([string][char]13, '')) }; \
        foreach ($n in 'Drop','Lines','Line','Short','Full','Number') { \
            $c = if ($n -eq 'Drop') { New-Object Windows.Forms.ComboBox } \
                elseif ($n -eq 'Number') { New-Object Windows.Forms.NumericUpDown } \
                else { New-Object Windows.Forms.TextBox }; \
            if ($n -eq 'Lines') { $c.Multiline = $true; $c.Height = 50 }; \
            if ($n -in 'Short','Full') { $c.MaxLength = 4 }; if ($n -eq 'Full') { $c.Text = 'shopping' }; \
            $c.AccessibleName = $n; $c.Top = $y; $y += 60; $c.Add_TextChanged($heard); $c.Add_KeyDown($key); $f.Controls.Add($c) }; \
        $f.Height = 400; $f.Add_Shown({ [Console]::Out.WriteLine('ready') }); [Windows.Forms.Application]::Run($f)";
    win::init().unwrap();
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", FORM])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = lines(&mut child);
    let pid = child.id();
    let _form = Proc(child);
    while out.recv_timeout(Duration::from_secs(120)).expect("the form is open") != "ready" {}
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let screen = b.capture.display_bounds(1).unwrap();
    let size = [screen[2] as u32, screen[3] as u32];
    let mut wrong = Vec::new();
    let short = "text sent, effect unknown: the box took only 4 of 8 letters";
    // The program itself put more into "Full" than fits: that text must stay.
    let full = "uia: act: the box did not take the text";
    for (name, text, says, hears) in [
        ("Drop", "two", Ok("ax-value"), Some("Drop: two")),
        ("Lines", "two", Ok("ax-value"), Some("Lines: two")),
        ("Line", "two", Ok("ax-value"), Some("Line: two")),
        ("Short", "shopping", Err(short), Some("Short: shop")),
        ("Full", "x", Err(full), None),
        ("Number", "7", Ok("ax-value"), Some("Number: 7")),
    ] {
        let tree = b.ax.tree(target, screen, size).unwrap();
        let (table, _) = privacy::element_table(&tree, target, size);
        let types = |e: &&AxElement| matches!(e.role.as_str(), "field" | "combobox" | "slider");
        let Some(e) = table.iter().filter(types).find(|e| e.title.as_deref() == Some(name)) else {
            wrong.push(format!("{name} is not listed: {table:?}"));
            continue;
        };
        let said = b.ax.act(target, e, &AxAction::Insert(text.into()));
        let heard = out.recv_timeout(Duration::from_secs(5)).ok();
        if said.as_deref().map_err(String::as_str) != says || heard.as_deref() != hears {
            wrong.push(format!("{name} ({}): said {said:?}, heard {heard:?}", e.role));
        }
        let at = ((e.x + e.w / 2) as f64, (e.y + e.h / 2) as f64);
        b.input.acted_in(e.window.expect("its window"), at);
        let key = || "return".to_string();
        let press = [PlannedEvent::KeyDown { key: key() }, PlannedEvent::KeyUp { key: key() }];
        let posted = b.input.post(&press, Mode::Background, Some(target));
        let heard = out.recv_timeout(Duration::from_secs(5)).ok();
        if heard != Some(format!("{name}: Return")) {
            wrong.push(format!("Return after {name}: posted {posted:?}, heard {heard:?}"));
        }
    }
    // A dialog opens after the list was read and switches the form off: nothing
    // is typed, and the task looks again.
    let tree = b.ax.tree(target, screen, size).unwrap();
    let (table, _) = privacy::element_table(&tree, target, size);
    let line = table.iter().find(|e| e.title.as_deref() == Some("Line")).unwrap();
    let windows = win::probe::windows();
    let form = windows.iter().find(|(_, w)| w.owner == target).unwrap().0;
    // SAFETY: the test's own form.
    let _ = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(win::probe::hwnd(form), false) };
    let said = b.ax.act(target, line, &AxAction::Insert("x".into()));
    let heard = out.recv_timeout(Duration::from_secs(1)).ok();
    if said != Err("stale_target".into()) || heard.is_some() {
        wrong.push(format!("switched off: said {said:?}, heard {heard:?}"));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Only a box whose window says it has one line is emptied. The program hears
/// of it, and the text in a box with several lines stays. Return goes to the
/// emptied box.
#[test]
fn a_box_with_one_line_is_emptied_and_no_other() {
    if !enabled() {
        return;
    }
    use freefall_client_core::plan::PlannedEvent;
    const FORM: &str = "Add-Type -AssemblyName System.Windows.Forms; $f = New-Object Windows.Forms.Form; $y = 0; \
        $key = { if ($_.KeyCode -eq 'Return') { $_.SuppressKeyPress = $true; \
            [Console]::Out.WriteLine($this.AccessibleName + ': Return') } }; \
        $heard = { [Console]::Out.WriteLine($this.AccessibleName + ': ' + $this.Text) }; \
        foreach ($n in 'Line','Lines','Drop') { \
            $c = if ($n -eq 'Drop') { New-Object Windows.Forms.ComboBox } \
                else { New-Object Windows.Forms.TextBox }; \
            if ($n -eq 'Lines') { $c.Multiline = $true }; $c.Text = 'old'; $c.Height = 40; \
            $c.AccessibleName = $n; $c.Top = $y; $y += 60; $c.Add_TextChanged($heard); $c.Add_KeyDown($key); $f.Controls.Add($c) }; \
        $f.Height = 320; $f.Add_Shown({ [Console]::Out.WriteLine('ready') }); [Windows.Forms.Application]::Run($f)";
    win::init().unwrap();
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", FORM])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = lines(&mut child);
    let pid = child.id();
    let _form = Proc(child);
    while out.recv_timeout(Duration::from_secs(120)).expect("the form is open") != "ready" {}
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let screen = b.capture.display_bounds(1).unwrap();
    let size = [screen[2] as u32, screen[3] as u32];
    let mut wrong = Vec::new();
    let no = "field_not_emptied: this field can have several lines";
    for (name, says, hears) in [
        ("Line", Ok("ax-value"), Some("Line: ")),
        ("Lines", Err(no), None),
        ("Drop", Ok("ax-value"), Some("Drop: ")),
    ] {
        let tree = b.ax.tree(target, screen, size).unwrap();
        let (table, _) = privacy::element_table(&tree, target, size);
        let types = |e: &&AxElement| matches!(e.role.as_str(), "field" | "combobox");
        let Some(e) = table.iter().filter(types).find(|e| e.title.as_deref() == Some(name)) else {
            wrong.push(format!("{name} is not listed: {table:?}"));
            continue;
        };
        let said = b.ax.act(target, e, &AxAction::Replace(String::new()));
        let heard = out.recv_timeout(Duration::from_secs(3)).ok();
        if said.as_deref().map_err(String::as_str) != says || heard.as_deref() != hears {
            wrong.push(format!("{name} ({}): said {said:?}, heard {heard:?}", e.role));
        }
        if says.is_err() {
            continue;
        }
        let at = ((e.x + e.w / 2) as f64, (e.y + e.h / 2) as f64);
        b.input.acted_in(e.window.expect("its window"), at);
        let key = || "return".to_string();
        let press = [PlannedEvent::KeyDown { key: key() }, PlannedEvent::KeyUp { key: key() }];
        let posted = b.input.post(&press, Mode::Background, Some(target));
        let heard = out.recv_timeout(Duration::from_secs(5)).ok();
        if heard != Some(format!("{name}: Return")) {
            wrong.push(format!("Return after {name}: posted {posted:?}, heard {heard:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A form with the boxes "Chat" and "Search", as if it had opened behind another
/// app: that one is in front, and the keyboard is in "Chat" all the same.
/// `leave`: what the program does when "Chat" is left.
fn opened_behind(leave: &str) -> (Proc, Receiver<String>, TargetBinding, Fixture, HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, LSFW_LOCK, LSFW_UNLOCK,
        LockSetForegroundWindow,
    };
    let form = "Add-Type -AssemblyName System.Windows.Forms; $f = New-Object Windows.Forms.Form; $y = 0; \
        $key = { if ($_.KeyCode -eq 'Return') { $_.SuppressKeyPress = $true; \
            [Console]::Out.WriteLine($this.AccessibleName + ': Return ' + $this.Text) } }; \
        foreach ($n in 'Chat','Search') { $c = New-Object Windows.Forms.TextBox; $c.AccessibleName = $n; \
            $c.Top = $y; $y += 60; $c.Add_KeyDown($key); $f.Controls.Add($c) }; $f.Controls[0].Add_Leave({ LEAVE }); \
        $f.Add_Shown({ [Console]::Out.WriteLine([int64]$f.Controls[0].Handle) }); [Windows.Forms.Application]::Run($f)";
    let in_front = fixture();
    // While the front is locked no program can take it: the form opens behind.
    // SAFETY: plain calls.
    let front = unsafe {
        LockSetForegroundWindow(LSFW_LOCK).expect("lock the front");
        GetForegroundWindow()
    };
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", &form.replace("LEAVE", leave)])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = lines(&mut child);
    let pid = child.id();
    let form = Proc(child);
    let chat = out.recv_timeout(Duration::from_secs(120)).expect("the form is open");
    let chat = win::probe::hwnd(chat.parse().unwrap());
    std::thread::sleep(Duration::from_millis(500));
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain calls; the structure has its size.
    let now = unsafe {
        LockSetForegroundWindow(LSFW_UNLOCK).unwrap();
        GetGUIThreadInfo(GetWindowThreadProcessId(chat, None), &mut gui).unwrap();
        GetForegroundWindow()
    };
    assert_eq!((gui.hwndFocus, now), (chat, front));
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    (form, out, target, in_front, front)
}

/// Return after a text typed by number goes to the box with the text, also in an
/// app that opened behind another one. That one stays in front.
#[test]
fn return_reaches_the_box_of_an_app_that_opened_behind() {
    if !enabled() {
        return;
    }
    use freefall_client_core::plan::PlannedEvent;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    win::init().unwrap();
    let (_form, out, target, _in_front, front) = opened_behind("");
    let mut b = win::backends(Some(target), true).unwrap();
    let screen = b.capture.display_bounds(1).unwrap();
    let size = [screen[2] as u32, screen[3] as u32];
    let tree = b.ax.tree(target, screen, size).unwrap();
    let (table, _) = privacy::element_table(&tree, target, size);
    let search = |e: &&AxElement| e.role == "field" && e.title.as_deref() == Some("Search");
    let search = table.iter().find(search).unwrap_or_else(|| panic!("{table:?}"));
    let typed = b.ax.act(target, search, &AxAction::Insert("invoice".into()));
    assert_eq!(typed, Ok("ax-value"));
    let at = ((search.x + search.w / 2) as f64, (search.y + search.h / 2) as f64);
    b.input.acted_in(search.window.expect("its window"), at);
    let key = || "return".to_string();
    let press = [PlannedEvent::KeyDown { key: key() }, PlannedEvent::KeyUp { key: key() }];
    b.input.post(&press, Mode::Background, Some(target)).unwrap();
    let heard = out.recv_timeout(Duration::from_secs(5));
    assert_eq!(heard.as_deref(), Ok("Search: Return invoice"));
    assert_eq!(unsafe { GetForegroundWindow() }, front, "it stays in front");
}

/// The box that is left opens a message box, and Windows waits for its answer.
/// The task does not: nothing is typed, and the next list has the "OK".
#[test]
fn a_message_box_of_the_box_that_is_left_does_not_hold_the_task() {
    if !enabled() {
        return;
    }
    win::init().unwrap();
    let ask = "[void][Windows.Forms.MessageBox]::Show($f, 'Name is missing', 'Question')";
    let (_form, _out, target, _in_front, _) = opened_behind(ask);
    let mut b = win::backends(Some(target), true).unwrap();
    let screen = b.capture.display_bounds(1).unwrap();
    let size = [screen[2] as u32, screen[3] as u32];
    let tree = b.ax.tree(target, screen, size).unwrap();
    let (table, _) = privacy::element_table(&tree, target, size);
    let search = |e: &&AxElement| e.role == "field" && e.title.as_deref() == Some("Search");
    let search = table.iter().find(search).unwrap_or_else(|| panic!("{table:?}"));
    let start = Instant::now();
    let typed = b.ax.act(target, search, &AxAction::Insert("invoice".into()));
    assert_eq!(typed, Err("stale_target".into()));
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    let tree = b.ax.tree(target, screen, size).unwrap();
    let (table, _) = privacy::element_table(&tree, target, size);
    let ok = |e: &&AxElement| e.role == "button" && e.title.as_deref() == Some("OK");
    let ok = table.iter().find(ok).unwrap_or_else(|| panic!("{table:?}"));
    b.ax.act(target, ok, &AxAction::Press).unwrap();
}

/// "Save this as ..." went over the old file: the dialog showed the new name
/// and saved under the one it had. The box for the name is listed twice, as a
/// drop-down and as a field.
#[test]
fn a_save_dialog_takes_the_name_typed_by_number() {
    if !enabled() {
        return;
    }
    win::init().unwrap();
    for role in ["combobox", "field"] {
        save_as(role);
    }
}

fn save_as(role: &str) {
    const FORM: &str = "Add-Type -AssemblyName System.Windows.Forms; [Windows.Forms.Application]::EnableVisualStyles(); \
        $f = New-Object Windows.Forms.Form; $f.Text = 'Letters'; \
        $t = Join-Path $env:TEMP ('freefall-save-' + $PID); [void][IO.Directory]::CreateDirectory($t); \
        Set-Content (Join-Path $t 'report.txt') 'old'; \
        $f.Add_Shown({ [Console]::Out.WriteLine('ready'); $d = New-Object Windows.Forms.SaveFileDialog; \
        $d.FileName = 'report'; $d.InitialDirectory = $t; $d.Filter = 'Text|*.txt'; $d.OverwritePrompt = $false; \
        $said = $d.ShowDialog($f); [Console]::Out.WriteLine('' + $said + ' ' + [IO.Path]::GetFileName($d.FileName)); \
        $f.Close() }); [Windows.Forms.Application]::Run($f)";
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", FORM])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = lines(&mut child);
    let pid = child.id();
    let _form = Proc(child);
    assert_eq!(out.recv_timeout(Duration::from_secs(120)).as_deref(), Ok("ready"));
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let screen = b.capture.display_bounds(1).unwrap();
    let size = [screen[2] as u32, screen[3] as u32];
    let mut act = |wanted: &dyn Fn(&AxElement) -> bool, action: AxAction| {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let tree = b.ax.tree(target, screen, size).unwrap();
            let (table, _) = privacy::element_table(&tree, target, size);
            if let Some(e) = table.iter().find(|e| wanted(e)) {
                return b.ax.act(target, e, &action);
            }
            assert!(Instant::now() < end, "not listed: {table:?}");
            std::thread::sleep(Duration::from_millis(300));
        }
    };
    let name = |e: &AxElement| e.role == role && e.value.as_deref().is_some_and(|v| v.starts_with("report"));
    assert_eq!(act(&name, AxAction::Insert(" two".into())), Ok("ax-value"));
    std::thread::sleep(Duration::from_millis(500));
    let save = |e: &AxElement| e.role == "button" && e.title.as_deref() == Some("Save");
    // The answer comes when the dialog is closed.
    let pressed = act(&save, AxAction::Press);
    let said = out.recv_timeout(Duration::from_secs(20));
    assert!(
        said.as_deref()
            .is_ok_and(|s| s.starts_with("OK report") && s.contains(" two")),
        "Save, name typed into the {role}: {pressed:?}, {said:?}"
    );
}

/// A form with a drop-down list and an "Open" button, and Windows' own file
/// dialogs: only the button that opens the file is called "Open", the arrows of
/// the lists beside it say what they are.
#[test]
fn only_the_open_button_is_called_open() {
    if !enabled() {
        return;
    }
    const FORM: &str = "Add-Type -AssemblyName System.Windows.Forms; [Windows.Forms.Application]::EnableVisualStyles(); \
        $f = New-Object Windows.Forms.Form; \
        $c = New-Object Windows.Forms.ComboBox; $c.AccessibleName = 'Size'; $f.Controls.Add($c); \
        $b = New-Object Windows.Forms.Button; $b.Text = 'Open'; $b.Top = 60; $f.Controls.Add($b); \
        $f.Add_Shown({ [Console]::Out.WriteLine('ready'); if ('DIALOG') { \
            $d = New-Object Windows.Forms.DIALOG; $d.Filter = 'Text|*.txt'; [void]$d.ShowDialog($f) } }); \
        [Windows.Forms.Application]::Run($f)";
    win::init().unwrap();
    for (dialog, opens) in [("", 0), ("OpenFileDialog", 1), ("SaveFileDialog", 0)] {
        let mut child = Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", &FORM.replace("DIALOG", dialog)])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = lines(&mut child);
        let pid = child.id();
        let _form = Proc(child);
        while out.recv_timeout(Duration::from_secs(120)).expect("the form is open") != "ready" {}
        let target = TargetBinding {
            pid,
            start_time: win::probe::start_time(pid).unwrap(),
        };
        let mut b = win::backends(Some(target), true).unwrap();
        let screen = b.capture.display_bounds(1).unwrap();
        let size = [screen[2] as u32, screen[3] as u32];
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let tree = b.ax.tree(target, screen, size).unwrap();
            let (table, _) = privacy::element_table(&tree, target, size);
            let title = |e: &AxElement| e.title.clone().unwrap_or_default();
            // A dialog can be listed twice, under its form and by itself: count places.
            let places = |wanted: &dyn Fn(&AxElement) -> bool| {
                let at: std::collections::BTreeSet<_> =
                    table.iter().filter(|e| wanted(e)).map(|e| (e.x, e.y)).collect();
                at.len()
            };
            let open = places(&|e| e.role == "button" && title(e) == "Open");
            let arrows = places(&|e| title(e).ends_with(": list"));
            // The form behind the dialog has its own "Open" button and list.
            let wanted = if dialog.is_empty() { (1, 1) } else { (1 + opens, 3) };
            if (open, arrows) == wanted {
                // The new name is only for the model: the arrow is still found and pressed.
                // While a dialog is open, the list of the form behind it is off.
                let pressable = |e: &&AxElement| {
                    let t = title(e);
                    t.ends_with(": list") && (dialog.is_empty() || t != "Size: list")
                };
                let list = table.iter().rfind(pressable).unwrap();
                match b.ax.act(target, list, &AxAction::Press) {
                    // The dialog was still being laid out: look again.
                    Err(e) if e == "stale_target" => {}
                    done => {
                        done.unwrap();
                        break;
                    }
                }
            }
            assert!(Instant::now() < end, "{dialog}: {table:#?}");
            std::thread::sleep(Duration::from_millis(500));
        }
    }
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
    use windows::Win32::UI::WindowsAndMessaging::{GetCaretBlinkTime, SetCaretBlinkTime};
    let (_f, target, scope, mut running, first) = watched();
    // The box has the keyboard while it gets text. Its caret must not blink:
    // two pictures would differ, and each blink sends a new one.
    // SAFETY: a setting of this session, given back below.
    let blink = unsafe { GetCaretBlinkTime() };
    unsafe { SetCaretBlinkTime(u32::MAX) }.unwrap();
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
    let _ = unsafe { SetCaretBlinkTime(blink) };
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
    // No field was clicked yet: the text would be lost, so it is not sent.
    let mut fresh = win::backends(Some(target), true).unwrap();
    assert_eq!(post(&mut fresh, &types("x")).unwrap_err(), "no_text_field");
    assert_eq!((text(task), text(mine)), (String::new(), "a".into()));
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
    assert_eq!(unsafe { GetForegroundWindow() }, front, "it stays in front");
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

/// Name, Tab, City with another app in front: the app does not say where the
/// Tab went, so nothing more goes into the first box.
#[test]
fn text_after_a_tab_never_goes_into_the_box_before_it() {
    if !enabled() {
        return;
    }
    use freefall_client_core::plan::PlannedEvent;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    win::init().unwrap();
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("three_boxes.ps1");
    let mut child = Command::new("powershell.exe")
        .args(["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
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
    std::thread::sleep(Duration::from_millis(500));
    let target = win::find_target("powershell").unwrap();
    assert_eq!(target.pid, app.0.id());
    let tab = [
        PlannedEvent::KeyDown { key: "tab".into() },
        PlannedEvent::KeyUp { key: "tab".into() },
    ];
    let types = |t: &str| [PlannedEvent::Unicode { text: t.into() }];
    let mut boxes = std::collections::BTreeMap::new();
    let mut shown = || {
        std::thread::sleep(Duration::from_millis(700));
        for line in out.try_iter() {
            let (name, text) = line.split_once(' ').unwrap();
            boxes.insert(name.to_string(), text.to_string());
        }
        ["Name", "City", "Note"].map(|n| boxes.get(n).cloned().unwrap_or_default())
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let post = |b: &mut freefall_client_core::backend::Backends, e: &[PlannedEvent]| {
        b.input.post(e, Mode::Background, Some(target))
    };

    // In front the app says where the keyboard is, and all of it arrives.
    post(&mut b, &types("a\tb")).unwrap();
    post(&mut b, &tab).unwrap();
    post(&mut b, &types("c\td")).unwrap();
    assert_eq!(shown(), ["a", "b", "c|d"]);

    let _front = fixture();
    std::thread::sleep(Duration::from_millis(500));
    // SAFETY: a plain read, as below.
    let front = unsafe { GetForegroundWindow() };
    let tree = b.ax.tree(target, [600.0, 100.0, 400.0, 260.0], [400, 260]).unwrap();
    let (table, _) = privacy::element_table(&tree, target, [400, 260]);
    // As after a line that acted in the box.
    let works_in = |b: &mut freefall_client_core::backend::Backends, name: &str| {
        let e = table
            .iter()
            .find(|e| e.role == "field" && e.title.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("no {name} in {table:?}"));
        let at = (600.0 + (e.x + e.w / 2) as f64, 100.0 + (e.y + e.h / 2) as f64);
        b.input.acted_in(e.window.expect("its window"), at);
    };
    works_in(&mut b, "Name");
    post(&mut b, &types("1")).unwrap();
    post(&mut b, &tab).unwrap();
    assert_eq!(post(&mut b, &types("x")).unwrap_err(), "no_text_field");
    assert_eq!(shown(), ["a1", "b", "c|d"]);

    works_in(&mut b, "Name");
    let cut = post(&mut b, &types("2\tx")).unwrap_err();
    assert!(cut.starts_with("text_cut_short:"), "{cut}");
    assert_eq!(shown(), ["a12", "b", "c|d"]);

    // An editor takes the Tab as a part of the text.
    works_in(&mut b, "Note");
    post(&mut b, &types("e\tf")).unwrap();
    assert_eq!(shown(), ["a12", "b", "c|de|f"]);
    assert_eq!(unsafe { GetForegroundWindow() }, front, "it stays in front");
}

/// A window that opens because of what the task did gets the next keys, with
/// another app in front and the person's own window of the same program open.
/// One that opens without taking the keyboard does not.
#[test]
fn background_keys_reach_a_window_the_task_opened() {
    if !enabled() {
        return;
    }
    use freefall_client_core::plan::PlannedEvent;
    win::init().unwrap();
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("opens_windows.ps1");
    let mut child = Command::new("powershell.exe")
        .args(["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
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
    std::thread::sleep(Duration::from_millis(500));
    let _front = fixture();
    std::thread::sleep(Duration::from_millis(500));
    let target = win::find_target("powershell").unwrap();
    assert_eq!(target.pid, app.0.id());
    let mut b = win::backends(Some(target), true).unwrap();
    let key = |k: &str| {
        vec![
            PlannedEvent::KeyDown { key: k.into() },
            PlannedEvent::KeyUp { key: k.into() },
        ]
    };
    let shown = || -> Vec<isize> {
        let windows = win::probe::windows().into_iter();
        let ours = windows.filter(|(_, w)| w.owner == target && w.on_screen);
        ours.map(|(h, _)| h).collect()
    };
    let text = || vec![PlannedEvent::Unicode { text: "x".into() }];
    for (button, line, got) in [
        ("Quiet", text(), "Task x"),
        ("Box", key("return"), "Box OK"),
        ("Save", key("escape"), "Save Cancel"),
        ("New", text(), "New x"),
    ] {
        let tree = b.ax.tree(target, [600.0, 100.0, 400.0, 260.0], [400, 260]).unwrap();
        let (table, _) = privacy::element_table(&tree, target, [400, 260]);
        let element = table
            .iter()
            .find(|e| e.role == "button" && e.title.as_deref() == Some(button))
            .unwrap_or_else(|| panic!("no {button} in {table:?}"));
        let at = |x: i64, w: i64| (x + w / 2) as f64;
        let (x, y) = (600.0 + at(element.x, element.w), 100.0 + at(element.y, element.h));
        let before = shown();
        b.input.before_action(target);
        b.ax.act(target, element, &AxAction::Press).unwrap();
        b.input.acted_in(element.window.expect("its window"), (x, y));
        // The first Save As of a program can take many seconds.
        let deadline = Instant::now() + Duration::from_secs(30);
        while shown().iter().all(|h| before.contains(h)) {
            assert!(Instant::now() < deadline, "{button} opened nothing");
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_secs(2));
        b.input.post(&line, Mode::Background, Some(target)).expect(button);
        assert_eq!(
            out.recv_timeout(Duration::from_secs(15)).as_deref(),
            Ok(got),
            "{button}"
        );
    }
}

/// Real switches, radio buttons and tabs say in the element table what they show.
#[test]
fn the_element_table_says_what_is_switched_on() {
    if !enabled() {
        return;
    }
    const FORM: &str = "Add-Type -AssemblyName System.Windows.Forms; \
        $f = New-Object Windows.Forms.Form; $y = 0; \
        foreach ($s in 'Checked','Unchecked','Indeterminate') { \
            $c = New-Object Windows.Forms.CheckBox; $c.Text = $s; $c.ThreeState = $true; $c.CheckState = $s; \
            $c.Top = $y; $y += 25; $f.Controls.Add($c) }; \
        foreach ($s in 'Chosen','Other') { \
            $r = New-Object Windows.Forms.RadioButton; $r.Text = $s; $r.Checked = $s -eq 'Chosen'; \
            $r.Top = $y; $y += 25; $f.Controls.Add($r) }; \
        $p = New-Object Windows.Forms.Button; $p.Text = 'Plain'; $p.Top = $y; $f.Controls.Add($p); \
        $t = New-Object Windows.Forms.TabControl; $t.Top = $y + 30; $t.Height = 60; \
        $t.TabPages.Add('Front'); $t.TabPages.Add('Back'); $f.Controls.Add($t); \
        $f.Height = 330; $f.Add_Shown({ [Console]::Out.WriteLine('ready') }); [Windows.Forms.Application]::Run($f)";
    win::init().unwrap();
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", FORM])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = lines(&mut child);
    let pid = child.id();
    let _form = Proc(child);
    while out.recv_timeout(Duration::from_secs(120)).expect("the form is open") != "ready" {}
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let screen = b.capture.display_bounds(1).unwrap();
    let size = [screen[2] as u32, screen[3] as u32];
    let tree = b.ax.tree(target, screen, size).unwrap();
    let (table, _) = privacy::element_table(&tree, target, size);
    let shown = |name: &str| {
        let e = table.iter().find(|e| e.title.as_deref() == Some(name));
        e.unwrap_or_else(|| panic!("no {name} in {table:?}")).value.as_deref()
    };
    assert_eq!(shown("Checked"), Some("[✓]"));
    assert_eq!(shown("Unchecked"), Some("[ ]"));
    assert_eq!(shown("Indeterminate"), Some("[-]"));
    assert_eq!((shown("Chosen"), shown("Other")), (Some("[✓]"), Some("[ ]")));
    assert_eq!((shown("Front"), shown("Back")), (Some("[✓]"), None));
    assert_eq!(shown("Plain"), None);
}

/// Edge, Chrome and Firefox open the file dialog of a page from a second
/// process of their own, for the page's window. It is in the picture and the
/// list, and takes clicks and text, like a dialog of the app's own process.
/// One that another program opened for that window stays out of all of them.
#[test]
fn a_file_dialog_from_a_helper_process_is_the_apps() {
    if !enabled() {
        return;
    }
    use freefall_client_core::lines::Button;
    use freefall_client_core::plan::PlannedEvent;
    win::init().unwrap();
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_freefall-fixture"));
    let dir = std::env::temp_dir().join(format!("freefall-file-dialog-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("holiday.txt");
    std::fs::write(&file, "beach").unwrap();
    let copy = dir.join("another-program.exe");
    std::fs::copy(&exe, &copy).unwrap();

    // The last one is opened for a window of another run of the same program,
    // as a browser's other profile can be.
    for (program, for_us, ours) in [(&exe, true, true), (&copy, true, false), (&exe, false, false)] {
        let fx = fixture();
        std::thread::sleep(Duration::from_millis(500));
        let target = win::find_target("freefall-fixture").unwrap();
        assert_eq!(target.pid, fx.pid);
        let mut b = win::backends(Some(target), true).unwrap();
        let of_target = || win::probe::windows().into_iter().filter(|(_, w)| w.owner == target);
        let main = of_target().next().expect("its window").0;
        let other = (!for_us).then(fixture);
        let opened_for = other.as_ref().map_or(main, |o| {
            let mut all = win::probe::raw_windows().into_iter();
            all.find(|w| w.pid == o.pid && w.on_screen()).expect("its window").hwnd
        });

        let mut child = Command::new(program)
            .arg(format!("--open-for={opened_for}"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = lines(&mut child);
        let helper = Proc(child);
        let deadline = Instant::now() + Duration::from_secs(60);
        let dialog = loop {
            let mut all = win::probe::raw_windows().into_iter();
            if let Some(w) = all.find(|w| w.pid == helper.0.id() && w.class == "#32770" && w.on_screen()) {
                break w;
            }
            assert!(Instant::now() < deadline, "{program:?} opened no dialog");
            std::thread::sleep(Duration::from_millis(100));
        };
        std::thread::sleep(Duration::from_secs(3)); // its list of files fills
        assert_eq!(of_target().any(|(h, _)| h == dialog.hwnd), ours, "{program:?}");

        let scope = CaptureScope::Private {
            display: 1,
            binding: target,
            name: "freefall-fixture".into(),
        };
        let bounds = b.capture.display_bounds(1).unwrap();
        let plan = privacy::plan_capture(&scope, bounds, &b.capture.windows()).unwrap();
        let [x, y, w, h] = dialog.rect();
        let [px, py, pw, ph] = plan.region;
        let covered = px <= x && py <= y && px + pw >= x + w && py + ph >= y + h;
        assert_eq!(covered, ours, "{program:?}: {:?} in {:?}", dialog.rect(), plan.region);
        let frame = b.capture.grab(1, &plan).unwrap();
        assert_eq!(frame.owner, Some(target));

        let size = [plan.region[2] as u32, plan.region[3] as u32];
        let tree = b.ax.tree(target, plan.region, size).unwrap();
        let (table, _) = privacy::element_table(&tree, target, size);
        let field = table
            .iter()
            .find(|e| e.role == "field" && e.title.as_deref() == Some("File name:"));
        assert_eq!(field.is_some(), ours, "{program:?}: {table:?}");
        if !for_us {
            continue; // our own window is not covered, so typing goes there
        }

        let path = vec![PlannedEvent::Unicode {
            text: file.display().to_string(),
        }];
        let Some(field) = field else {
            let typed = b.input.post(&path, Mode::Background, Some(target));
            assert_eq!(typed, Err("off_target_window".into()));
            continue;
        };
        // By number, as in a dialog of the app's own: typed, then emptied again.
        b.ax.act(target, field, &AxAction::Insert("wrong".into())).unwrap();
        b.ax.act(target, field, &AxAction::Replace(String::new())).unwrap();
        let at = |start: f64, middle: i64| start + middle as f64;
        let click = [
            PlannedEvent::MouseMove {
                x: at(plan.region[0], field.x + field.w / 2),
                y: at(plan.region[1], field.y + field.h / 2),
            },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
        ];
        b.input.post(&click, Mode::Background, Some(target)).unwrap();
        b.input.post(&path, Mode::Background, Some(target)).unwrap();
        // Its list has "Open" buttons too, the one that closes it is the last.
        let mut open = table.iter().filter(|e| e.role == "button");
        let open = open.rfind(|e| e.title.as_deref() == Some("Open")).expect("Open");
        b.ax.act(target, open, &AxAction::Press).unwrap();
        let said = out.recv_timeout(Duration::from_secs(15)).unwrap();
        let chosen = said.strip_prefix("chose ").expect("a chosen file");
        // The dialog answers with the long form of a short name (RUNNER~1).
        assert_eq!(
            std::fs::canonicalize(chosen).unwrap(),
            std::fs::canonicalize(&file).unwrap()
        );
        assert!(of_target().all(|(h, _)| h != dialog.hwnd), "it ends with the dialog");
    }
    let _ = std::fs::remove_dir_all(&dir);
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
    let mut mic = match win::audio::open_mic(false) {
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
        .unwrap_or_else(|e| {
            let menu = win::apps::start_menu().unwrap();
            panic!(
                "{e}: {:?}",
                menu.iter().filter(|a| a.name == "Settings").collect::<Vec<_>>()
            )
        })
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

#[test]
fn background_mouse_and_wheel_reach_occluded_target_window() {
    if !enabled() {
        return;
    }
    use freefall_client_core::lines::Button;
    use freefall_client_core::plan::PlannedEvent;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, WindowFromPoint};

    win::init().unwrap();
    let target_fx = fixture();
    let deadline = Instant::now() + Duration::from_secs(10);
    let target = loop {
        if let Ok(t) = win::find_target("freefall-fixture")
            && t.pid == target_fx.pid
        {
            break t;
        }
        assert!(
            Instant::now() < deadline,
            "target fixture (pid={}) not found",
            target_fx.pid
        );
        std::thread::sleep(Duration::from_millis(100));
    };

    // Start a second fixture at the exact same position so it covers target_fx.
    let cover_fx = fixture();
    let mut b = win::backends(Some(target), true).unwrap();

    // Locate the target's "Press me" button in global physical pixels (DPI-independent).
    let bounds = b.capture.display_bounds(1).unwrap();
    let frame = [bounds[2].round() as u32, bounds[3].round() as u32];
    let tree = b.ax.tree(target, bounds, frame).unwrap();
    let (table, _) = privacy::element_table(&tree, target, frame);
    let button = table
        .iter()
        .find(|e| e.title.as_deref() == Some("Press me"))
        .unwrap_or_else(|| panic!("no button in {table:?}"));
    let bx = bounds[0] + button.x as f64 + button.w as f64 / 2.0;
    let by = bounds[1] + button.y as f64 + button.h as f64 / 2.0;

    // Wait until cover_fx is actually on top at the button's screen point.
    let occlude_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut top_pid = 0u32;
        // SAFETY: plain read-only hit test on screen coordinates.
        unsafe {
            let h = WindowFromPoint(POINT {
                x: bx.floor() as i32,
                y: by.floor() as i32,
            });
            GetWindowThreadProcessId(h, Some(&mut top_pid));
        }
        if top_pid == cover_fx.pid {
            break;
        }
        assert!(
            Instant::now() < occlude_deadline,
            "cover fixture (pid={}) did not cover target button at ({bx}, {by}); top pid={top_pid}",
            cover_fx.pid
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // Background click must reach target_fx behind cover_fx without clicking cover_fx.
    let click = [
        PlannedEvent::MouseMove { x: bx, y: by },
        PlannedEvent::MouseDown { button: Button::Left },
        PlannedEvent::MouseUp { button: Button::Left },
    ];
    assert_eq!(
        b.input.post(&click, Mode::Background, Some(target)).unwrap(),
        "pid-events"
    );
    let pressed = target_fx
        .out
        .recv_timeout(Duration::from_secs(5))
        .expect("occluded target fixture saw no press");
    assert_eq!(pressed, "pressed name=");
    assert!(
        cover_fx.out.recv_timeout(Duration::from_millis(200)).is_err(),
        "covering fixture must not receive the background click"
    );

    // Background wheel at the occluded point also routes to target_fx without reaching cover_fx.
    let wheel = [
        PlannedEvent::MouseMove { x: bx, y: by },
        PlannedEvent::Scroll { dx: 0, dy: -1 },
    ];
    assert_eq!(
        b.input.post(&wheel, Mode::Background, Some(target)).unwrap(),
        "pid-events"
    );
    let wheeled = target_fx
        .out
        .recv_timeout(Duration::from_secs(5))
        .expect("occluded target fixture saw no wheel");
    assert_eq!(wheeled, "wheel delta=-40"); // one line
    assert!(
        cover_fx.out.recv_timeout(Duration::from_millis(200)).is_err(),
        "covering fixture must not receive the background wheel"
    );

    // A point outside the target's window is still refused.
    let away = [
        PlannedEvent::MouseMove { x: 5.0, y: 5.0 },
        PlannedEvent::MouseDown { button: Button::Left },
        PlannedEvent::MouseUp { button: Button::Left },
    ];
    assert!(
        b.input
            .post(&away, Mode::Background, Some(target))
            .unwrap_err()
            .contains("off_target_window")
    );
}

/// Firefox, Chrome and Edge draw through a window of a second process, which
/// lies in theirs and is switched off. Behind another app a click and a scroll
/// still arrive there. A window like it that is on, such as a web page in an app,
/// would take them, so they are refused.
#[test]
fn clicks_behind_another_app_pass_the_window_a_browser_draws_in() {
    if !enabled() {
        return;
    }
    use freefall_client_core::lines::Button;
    use freefall_client_core::plan::PlannedEvent;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::WindowFromPoint;

    win::init().unwrap();
    let fx = fixture_with(&["--clicks"]);
    let target = win::find_target("freefall-fixture").unwrap();
    assert_eq!(target.pid, fx.pid);
    let mut b = win::backends(Some(target), true).unwrap();
    let windows = win::probe::windows();
    let (hwnd, window) = windows.iter().find(|(_, w)| w.owner == target).unwrap();
    // Below the labels and left of the button, where the window has no control.
    let [left, top, width, height] = window.rect;
    let (x, y) = (left + width * 0.05, top + height * 0.9);
    let click = [
        PlannedEvent::MouseMove { x, y },
        PlannedEvent::MouseDown { button: Button::Left },
        PlannedEvent::MouseUp { button: Button::Left },
    ];
    let wheel = [PlannedEvent::MouseMove { x, y }, PlannedEvent::Scroll { dx: 0, dy: -1 }];

    for (inside, arrives) in [("--draw-in", true), ("--page-in", false)] {
        let _inside = fixture_with(&[&format!("{inside}={hwnd}")]);
        let cover = fixture();
        let point = POINT {
            x: x.floor() as i32,
            y: y.floor() as i32,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: a plain hit test on screen coordinates.
        while win::probe::pid_of(unsafe { WindowFromPoint(point) }) != cover.pid {
            assert!(Instant::now() < deadline, "the second window did not cover the first");
            std::thread::sleep(Duration::from_millis(50));
        }
        for (events, heard) in [(&click[..], "click"), (&wheel[..], "wheel delta=-40")] {
            let said = b.input.post(events, Mode::Background, Some(target));
            if arrives {
                assert_eq!(said, Ok("pid-events"), "{heard}");
                assert_eq!(fx.out.recv_timeout(Duration::from_secs(5)).as_deref(), Ok(heard));
            } else {
                assert!(said.unwrap_err().starts_with("web_page: "), "{heard}");
                assert!(fx.out.recv_timeout(Duration::from_millis(300)).is_err(), "{heard}");
            }
        }
    }
}

#[test]
fn background_clicks_are_refused_where_the_app_takes_none() {
    if !enabled() {
        return;
    }
    use freefall_client_core::lines::Button;
    use freefall_client_core::plan::PlannedEvent;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, ShowWindow, WindowFromPoint};

    win::init().unwrap();
    let fx = fixture();
    let target = win::find_target("freefall-fixture").unwrap();
    assert_eq!(target.pid, fx.pid);
    let mut b = win::backends(Some(target), true).unwrap();
    let bounds = b.capture.display_bounds(1).unwrap();
    let frame = [bounds[2].round() as u32, bounds[3].round() as u32];
    let tree = b.ax.tree(target, bounds, frame).unwrap();
    let (table, _) = privacy::element_table(&tree, target, frame);
    let button = table.iter().find(|e| e.title.as_deref() == Some("Press me")).unwrap();
    let x = bounds[0] + button.x as f64 + button.w as f64 / 2.0;
    let y = bounds[1] + button.y as f64 + button.h as f64 / 2.0;
    let click = [
        PlannedEvent::MouseMove { x, y },
        PlannedEvent::MouseDown { button: Button::Left },
        PlannedEvent::MouseUp { button: Button::Left },
    ];
    let wheel = [PlannedEvent::MouseMove { x, y }, PlannedEvent::Scroll { dx: 0, dy: -1 }];
    let quiet = |f: &Fixture| f.out.recv_timeout(Duration::from_millis(300)).is_err();

    // Nothing covers it: the button gets the click, as before.
    b.input.post(&click, Mode::Background, Some(target)).unwrap();
    assert_eq!(fx.out.recv_timeout(Duration::from_secs(5)).unwrap(), "pressed name=");

    // Behind a dialog the app switches its window off, covered or not.
    let windows = win::probe::windows();
    let hwnd = win::probe::hwnd(windows.iter().find(|(_, w)| w.owner == target).unwrap().0);
    let mut cover = None;
    for covered in [false, true] {
        if covered {
            let other = fixture();
            let point = POINT {
                x: x.floor() as i32,
                y: y.floor() as i32,
            };
            let deadline = Instant::now() + Duration::from_secs(5);
            // SAFETY: a plain hit test on screen coordinates.
            while win::probe::pid_of(unsafe { WindowFromPoint(point) }) != other.pid {
                assert!(Instant::now() < deadline, "the second window did not cover the button");
                std::thread::sleep(Duration::from_millis(50));
            }
            cover = Some(other);
        }
        // SAFETY: the fixture's own window.
        let _ = unsafe { EnableWindow(hwnd, false) };
        for events in [&click[..], &wheel[..]] {
            let refused = b.input.post(events, Mode::Background, Some(target));
            assert_eq!(refused, Err("off_target_window".into()), "covered: {covered}");
        }
        assert!(quiet(&fx), "covered: {covered}");
        // Control: switched on again, it takes the click.
        // SAFETY: as above.
        let _ = unsafe { EnableWindow(hwnd, true) };
        b.input.post(&click, Mode::Background, Some(target)).unwrap();
        assert_eq!(fx.out.recv_timeout(Duration::from_secs(5)).unwrap(), "pressed name=");
    }

    // Minimized: another app's window is at the point, and nothing gets the click.
    // SAFETY: as above.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
    std::thread::sleep(Duration::from_millis(500));
    for events in [&click[..], &wheel[..]] {
        let refused = b.input.post(events, Mode::Background, Some(target));
        assert_eq!(refused, Err("off_target_window".into()));
    }
    assert!(quiet(&fx) && quiet(cover.as_ref().unwrap()));
}

/// The user minimizes the app while a Background task runs. The press that
/// comes then is not made, and the brain hears why before it hears that.
/// With the window back, the next picture ends the wait and the press works.
#[test]
fn a_press_waits_for_a_minimized_window() {
    if !enabled() {
        return;
    }
    use freefall_client_core::protocol::ev;
    use freefall_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
    use serde_json::{Value, json};
    use windows::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, SW_RESTORE, ShowWindow};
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
    let mut cfg = ClientConfig::new(CLIENT_NAME);
    cfg.mode = Mode::Background;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "freefall-fixture".into(),
    };
    let (transport, mut brain) = mem_pair();
    let say = |brain: &mut MemTransport, kind: &str, data: Value| {
        let text = json!({"type": kind, "id": "evt_b", "session": "s_1", "ts": 1.0, "data": data});
        brain.send_text(text.to_string()).unwrap();
    };
    // What the client sent since the last call, without the pictures.
    let heard = |brain: &mut MemTransport| {
        let mut all: Vec<(String, Value)> = Vec::new();
        while let Some(m) = brain.recv(Duration::from_millis(50)).unwrap() {
            if let Incoming::Text(t) = m {
                let v: Value = serde_json::from_str(&t).unwrap();
                all.push((v["type"].as_str().unwrap().into(), v["data"].clone()));
            }
        }
        all
    };
    say(
        &mut brain,
        "session.created",
        json!({"session": "s_1", "brain": "test"}),
    );
    let mut c = Client::new(cfg, transport, win::backends(Some(target), true).unwrap());
    c.start(Duration::from_secs(5)).unwrap();
    // A press of the button, planned on the newest picture and its list.
    let press = |sent: &[(String, Value)], n: &Value| {
        let list = sent.iter().rev().find(|(kind, _)| kind == ev::AX_ELEMENTS);
        let list = &list.expect("a list").1;
        json!({"cmds": [{
            "cmd_id": "c1", "line": format!("press #{n}"), "mode": "background",
            "frame_seq": list["frame_seq"], "element": {"table": list["table"], "n": n},
        }]})
    };
    assert!(c.capture_once().unwrap(), "{:?}", c.log);
    let first = heard(&mut brain);
    let list = &first.last().unwrap().1["elements"];
    let button = list.as_array().unwrap().iter().find(|e| e["title"] == "Press me");
    let n = &button.expect("the button")["n"];
    let window = win::probe::raw_windows()
        .into_iter()
        .find(|w| w.pid == target.pid && w.on_screen())
        .expect("the fixture's window");
    let show = |how| {
        // SAFETY: a window of our own fixture.
        let _ = unsafe { ShowWindow(win::probe::hwnd(window.hwnd), how) };
        std::thread::sleep(Duration::from_millis(700));
    };

    show(SW_MINIMIZE);
    assert!(!c.capture_once().unwrap(), "nothing of it can be seen");
    assert!(heard(&mut brain).is_empty(), "nothing is said without a press");
    say(&mut brain, "computer.commands", press(&first, n));
    c.pump(Duration::from_secs(1)).unwrap();
    let sent = heard(&mut brain);
    assert_eq!(sent[0].0, "client.state", "{sent:?}");
    assert_eq!(
        sent[0].1["frames_held"],
        "its window is minimized or on another desktop"
    );
    assert_eq!(sent[1].1["results"][0]["error"], "off_target_window", "{sent:?}");
    assert!(fx.out.recv_timeout(Duration::from_millis(500)).is_err(), "not pressed");

    show(SW_RESTORE);
    assert!(c.capture_once().unwrap(), "{:?}", c.log);
    let sent = heard(&mut brain);
    assert_eq!(sent[0].0, "client.state", "said before the picture: {sent:?}");
    assert!(sent[0].1.get("frames_held").is_none(), "{sent:?}");
    say(&mut brain, "computer.commands", press(&sent, n));
    c.pump(Duration::from_secs(1)).unwrap();
    let sent = heard(&mut brain);
    assert_eq!(sent[0].1["results"][0]["ok"], true, "{sent:?}");
    let pressed = fx.out.recv_timeout(Duration::from_secs(5)).expect("pressed");
    assert!(pressed.starts_with("pressed"), "{pressed}");
    assert!(fx.out.recv_timeout(Duration::from_millis(500)).is_err(), "only once");
}

#[test]
fn rows_scrolled_out_of_view_are_not_read() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetMessageW, LB_ADDSTRING, LB_GETTOPINDEX, LB_SETTOPINDEX, MSG,
        SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_POPUP, WS_VISIBLE, WS_VSCROLL,
    };
    use windows::core::{HSTRING, PCWSTR, w};
    if !enabled() {
        return;
    }
    win::init().unwrap();
    // A window of this process: an "Above" button, a short list whose rows
    // scrolled out above it sit over that button, a long list (more rows
    // than the read's node budget), and an "After" button after both. Both
    // lists are scrolled to their end. On a UI thread of their own.
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        // SAFETY: plain Win32 windows of this thread, and its message loop.
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Freefall offscreen e2e"),
                WS_POPUP | WS_BORDER | WS_VISIBLE,
                140,
                140,
                640,
                420,
                None,
                None,
                None,
                None,
            )
            .expect("window");
            let child = |class: PCWSTR, text: PCWSTR, x, y, style: WINDOW_STYLE| {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    text,
                    WS_CHILD | WS_VISIBLE | style,
                    x,
                    y,
                    200,
                    if style.contains(WS_VSCROLL) { 120 } else { 32 },
                    Some(window),
                    None,
                    None,
                    None,
                )
                .expect("child")
            };
            child(w!("BUTTON"), w!("Above"), 20, 20, WINDOW_STYLE(0));
            let short = child(w!("LISTBOX"), w!("Short"), 20, 160, WS_VSCROLL | WS_BORDER);
            let long = child(w!("LISTBOX"), w!("Long"), 260, 160, WS_VSCROLL | WS_BORDER);
            child(w!("BUTTON"), w!("After"), 20, 330, WINDOW_STYLE(0));
            // Unsorted (no LBS_SORT): row i is "{name} {i}". Returns the top row once scrolled to the end.
            let fill = |list, name: &str, rows: usize| {
                for i in 0..rows {
                    let text = HSTRING::from(format!("{name} {i}"));
                    SendMessageW(list, LB_ADDSTRING, None, Some(LPARAM(text.as_ptr() as isize)));
                }
                SendMessageW(list, LB_SETTOPINDEX, Some(WPARAM(rows - 1)), None);
                SendMessageW(list, LB_GETTOPINDEX, None, None).0 as usize
            };
            let tops = (fill(short, "Short", 40), fill(long, "Long", 4000));
            tx.send(tops).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    });
    let (short_top, long_top) = rx.recv_timeout(Duration::from_secs(30)).expect("the window is up");
    let pid = std::process::id();
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "e2e_windows".into(),
    };
    fn count(n: &AxNode) -> usize {
        1 + n.children.iter().map(count).sum::<usize>()
    }
    // Read as the client does each frame, until "After" is listed.
    let deadline = Instant::now() + Duration::from_secs(15);
    let (table, nodes) = loop {
        let bounds = b.capture.display_bounds(1).unwrap();
        if let Ok(plan) = privacy::plan_capture(&scope, bounds, &b.capture.windows()) {
            let frame = [plan.region[2].round() as u32, plan.region[3].round() as u32];
            let tree = b.ax.tree(target, plan.region, frame).unwrap();
            let (table, _) = privacy::element_table(&tree, target, frame);
            let after = table.iter().any(|e| e.title.as_deref() == Some("After"));
            if after || Instant::now() > deadline {
                break (table, tree.iter().map(count).sum::<usize>());
            }
        }
        assert!(Instant::now() < deadline, "no window of this process to read");
        std::thread::sleep(Duration::from_millis(200));
    };
    let titles: Vec<_> = table.iter().filter_map(|e| e.title.as_deref()).collect();
    // Evidence for the log: how much was read, and what is listed.
    eprintln!("offscreen e2e: tops Short {short_top} Long {long_top}; {nodes} nodes read; table {titles:?}");
    assert!(
        short_top > 0 && long_top > 3000,
        "both lists scrolled: {short_top} {long_top}"
    );
    let row = |name: &str, t: &str| t.strip_prefix(name).and_then(|i| i.trim().parse::<usize>().ok());
    for title in ["Above", "After", "Short 39", "Long 3999"] {
        assert!(titles.contains(&title), "{title} is on screen and listed: {titles:?}");
    }
    let hidden: Vec<_> = titles
        .iter()
        .filter(|t| row("Short", t).is_some_and(|i| i < short_top) || row("Long", t).is_some_and(|i| i < long_top))
        .collect();
    assert!(
        hidden.is_empty(),
        "rows scrolled out above their list are not listed: {hidden:?}"
    );
    assert!(
        nodes < 3000,
        "the scrolled-out rows used none of the read: {nodes} nodes"
    );
}

/// The open list of a WPF drop-down is a window of its own. An entry pressed
/// there is chosen and the list closes, as after a click.
#[test]
fn an_entry_of_an_open_wpf_list_can_be_chosen() {
    if !enabled() {
        return;
    }
    win::init().unwrap();
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("wpf_list.ps1");
    let mut child = Command::new("powershell.exe")
        .args(["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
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
    let target = win::find_target("powershell").unwrap();
    assert_eq!(target.pid, app.0.id());
    let mut b = win::backends(Some(target), false).unwrap();
    for name in ["Country", "Japan"] {
        let deadline = Instant::now() + Duration::from_secs(10);
        let element = loop {
            let tree = b.ax.tree(target, [600.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
            let (table, _) = privacy::element_table(&tree, target, [400, 300]);
            if let Some(e) = table.iter().find(|e| e.title.as_deref() == Some(name)) {
                break e.clone();
            }
            assert!(Instant::now() < deadline, "no {name} in {table:?}");
            std::thread::sleep(Duration::from_millis(200));
        };
        b.ax.act(target, &element, &AxAction::Press).unwrap();
        std::thread::sleep(Duration::from_millis(500));
    }
    let said: Vec<String> = (0..2)
        .map_while(|_| out.recv_timeout(Duration::from_secs(5)).ok())
        .collect();
    assert_eq!(said, ["chose Japan", "closed"]);
}
