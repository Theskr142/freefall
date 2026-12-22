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
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use freefall_client_core::backend::{Accessibility, AxAction, Capture, Frame};
use freefall_client_core::privacy::{self, AxNode, CapturePlan, CaptureScope, TargetBinding, WindowInfo};
use freefall_client_core::protocol::{AxElement, BrainEvent, DisplayInfo, Mode};
use freefall_client_core::safety::{Decision, InputArbiter};
use freefall_client_core::transport::WsTransport;
use freefall_client_core::{Client, ClientConfig};
use freefall_windows::{CLIENT_NAME, win};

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
    let mut child = Command::new(env!("CARGO_BIN_EXE_freefall-fixture"))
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

/// The same in a search, with another app in front. "Chat" had the keyboard.
/// Tab goes on from the box that got the text.
#[test]
fn return_reaches_the_search_box_behind_another_app() {
    if !enabled() {
        return;
    }
    use freefall_client_core::plan::PlannedEvent;
    const FORM: &str = "Add-Type -AssemblyName System.Windows.Forms; $f = New-Object Windows.Forms.Form; $y = 0; \
        $key = { if ($_.KeyCode -eq 'Return') { $_.SuppressKeyPress = $true; \
            [Console]::Out.WriteLine($this.AccessibleName + ': Return ' + $this.Text) } }; \
        foreach ($n in 'Chat','Search','City') { $c = New-Object Windows.Forms.TextBox; $c.AccessibleName = $n; \
            $c.Top = $y; $y += 60; $c.Add_KeyDown($key); $f.Controls.Add($c) }; \
        $f.Add_Shown({ [Console]::Out.WriteLine('ready') }); [Windows.Forms.Application]::Run($f)";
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
    assert_eq!(out.recv_timeout(Duration::from_secs(120)).as_deref(), Ok("ready"));
    let _in_front = fixture();
    let target = TargetBinding {
        pid,
        start_time: win::probe::start_time(pid).unwrap(),
    };
    let mut b = win::backends(Some(target), true).unwrap();
    let screen = b.capture.display_bounds(1).unwrap();
    let size = [screen[2] as u32, screen[3] as u32];
    let tree = b.ax.tree(target, screen, size).unwrap();
    let (table, _) = privacy::element_table(&tree, target, size);
    let search = |e: &&AxElement| e.role == "field" && e.title.as_deref() == Some("Search");
    let search = table.iter().find(search).unwrap_or_else(|| panic!("{table:?}"));
    let typed = b.ax.act(target, search, &AxAction::Insert("invoice".into()));
    assert_eq!(typed, Ok("ax-value"));
    let key = || "return".to_string();
    let press = [PlannedEvent::KeyDown { key: key() }, PlannedEvent::KeyUp { key: key() }];
    b.input.post(&press, Mode::Background, Some(target)).unwrap();
    let heard = out.recv_timeout(Duration::from_secs(5));
    assert_eq!(heard.as_deref(), Ok("Search: Return invoice"));
    let tab = || "tab".to_string();
    let next = [PlannedEvent::KeyDown { key: tab() }, PlannedEvent::KeyUp { key: tab() }];
    let berlin = [PlannedEvent::Unicode { text: "Berlin".into() }];
    for keys in [&next[..], &berlin, &press] {
        b.input.post(keys, Mode::Background, Some(target)).unwrap();
    }
    let heard = out.recv_timeout(Duration::from_secs(5));
    assert_eq!(heard.as_deref(), Ok("City: Return Berlin"));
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
