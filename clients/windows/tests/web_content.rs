//! Background in an app whose content is a web page (WebView2, as in new
//! Outlook and Teams), with another app in front. The page is our own
//! (scripts/webpage); its title says what reached it. Only on a runner:
//! FREEFALL_WINDOWS_E2E=1 and WEB_PAGE_EXE, the built app.
#![cfg(windows)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use freefall_client_core::backend::Backends;
use freefall_client_core::lines::Button;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use freefall_windows::win;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos,
};

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(command: &mut Command) -> (Proc, ChildStdin, Receiver<String>) {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start");
    let (tx, rx) = channel();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let to = child.stdin.take().unwrap();
    (Proc(child), to, rx)
}

type Point = (f64, f64);

struct Page {
    _proc: Proc,
    to: ChildStdin,
    out: Receiver<String>,
    title: String,
    /// The app's own button, above the page.
    own_button: Point,
    field: Point,
}

impl Page {
    fn start(args: &[&str]) -> Page {
        let exe = std::env::var("WEB_PAGE_EXE").expect("WEB_PAGE_EXE: the built scripts/webpage app");
        let (proc, to, out) = start(Command::new(exe).args(args));
        let until = Instant::now() + Duration::from_secs(90);
        let ready = loop {
            let line = out
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .expect("the page never came up");
            println!("app: {line}");
            assert!(!line.starts_with("failed"), "{line}");
            if line.starts_with("ready ") {
                break line;
            }
        };
        let point = |key: &str| {
            let rest = ready.split_once(&format!("{key}=")).unwrap().1;
            let (x, y) = rest.split(' ').next().unwrap().split_once(',').unwrap();
            (x.parse::<f64>().unwrap(), y.parse::<f64>().unwrap())
        };
        // The button's middle is at 30% of the page, the field's at 70%.
        let (button, field) = (point("button"), point("field"));
        let top = button.1 - (field.1 - button.1) * 0.75;
        Page {
            _proc: proc,
            to,
            out,
            title: "page ready".into(),
            own_button: (button.0, top - 20.0),
            field,
        }
    }

    /// The page's title once nothing changed for a moment.
    fn title(&mut self) -> String {
        while let Ok(line) = self.out.recv_timeout(Duration::from_millis(1500)) {
            match line.strip_prefix("title: ") {
                Some(t) => self.title = t.to_string(),
                None => println!("app: {line}"),
            }
        }
        println!("page: {}", self.title);
        self.title.clone()
    }

    /// What stands in the page's field.
    fn text(&mut self) -> String {
        let title = self.title();
        let field = title.split_once("field=[").and_then(|(_, t)| t.split_once(']'));
        field.map(|(t, _)| t.to_string()).unwrap_or_default()
    }

    fn tell(&mut self, command: &str) {
        writeln!(self.to, "{command}").unwrap();
        self.to.flush().unwrap();
        self.title();
    }
}

struct Task<'a> {
    page: &'a mut Page,
    b: Backends,
    target: TargetBinding,
}

impl Task<'_> {
    fn click(&mut self, (x, y): Point) -> Result<&'static str, String> {
        let click = [
            PlannedEvent::MouseMove { x, y },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
        ];
        let said = self.b.input.post(&click, Mode::Background, Some(self.target));
        println!("click: {said:?}");
        said
    }

    /// Freefall says it typed only when the text is there. Returns whether it typed.
    fn types(&mut self, text: &str) -> bool {
        let before = self.page.text();
        let events = [PlannedEvent::Unicode { text: text.into() }];
        let said = self.b.input.post(&events, Mode::Background, Some(self.target));
        println!("type {text}: {said:?}");
        let after = self.page.text();
        match &said {
            Ok(_) => assert_eq!(after, before + text, "said done, but the page did not get it"),
            Err(why) => {
                assert_eq!(why, "no_text_field");
                assert_eq!(after, before, "refused, but the page got something");
            }
        }
        said.is_ok()
    }
}

fn put(front: HWND, x: i32, y: i32) {
    // SAFETY: the test's own window.
    unsafe { SetWindowPos(front, None, x, y, 320, 130, SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
    std::thread::sleep(Duration::from_millis(300));
}

/// `clicks`: a click in the page counts as one in the app.
fn typing_behind(args: &[&str], clicks: bool) {
    if std::env::var("FREEFALL_WINDOWS_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: FREEFALL_WINDOWS_E2E=1 on a runner only");
        return;
    }
    win::init().unwrap();
    let mut page = Page::start(args);
    let target = win::find_target("WebPage").unwrap();
    let (_other, _to, ready) = start(&mut Command::new(env!("CARGO_BIN_EXE_freefall-fixture")));
    ready.recv_timeout(Duration::from_secs(10)).expect("the other app");
    let fixture = win::find_target("freefall-fixture").unwrap();
    let windows = win::probe::windows();
    let front: HWND = windows
        .iter()
        .find(|(_, w)| w.owner == fixture)
        .map(|(h, _)| win::probe::hwnd(*h))
        .unwrap();
    // The other app stays in front and covers nothing.
    put(front, 0, 0);
    // SAFETY: the test's own window.
    let _ = unsafe { SetForegroundWindow(front) };
    let behind = format!("behind {}", front.0 as isize);
    page.tell("front");
    page.tell(&behind);
    // SAFETY: a plain query.
    let in_front = || unsafe { GetForegroundWindow() };
    assert_eq!(in_front(), front, "the other app could not be put in front");

    let b = win::backends(Some(target), true).unwrap();
    let mut task = Task {
        page: &mut page,
        b,
        target,
    };
    let typed = task.types("a");
    assert!(clicks || !typed, "no field of the page has the keyboard");
    if !clicks {
        let key = || "enter".to_string();
        let enter = [PlannedEvent::KeyDown { key: key() }, PlannedEvent::KeyUp { key: key() }];
        let said = task.b.input.post(&enter, Mode::Background, Some(target));
        assert_eq!(
            said.unwrap_err(),
            "no_text_field",
            "a page without the keyboard drops a key too"
        );
    }

    // With the other window over the field, and then beside it.
    let field = task.page.field;
    for (at, text) in [((field.0 as i32 - 160, field.1 as i32 - 65), "b"), ((0, 0), "c")] {
        put(front, at.0, at.1);
        let said = task.click(field);
        if clicks {
            said.unwrap();
            assert!(task.types(text), "the click gave the field the keyboard");
        } else {
            assert!(said.unwrap_err().starts_with("web_page: "));
            assert!(!task.types(text));
        }
    }

    // The app's own controls take keys as before.
    task.click(task.page.own_button).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let key = [PlannedEvent::Unicode { text: "x".into() }];
    task.b.input.post(&key, Mode::Background, Some(target)).unwrap();
    assert_eq!(in_front(), front, "Background took the front");
}

#[test]
fn typing_behind_in_a_page_with_a_window_of_its_own() {
    typing_behind(&[], false);
}

#[test]
fn typing_behind_in_a_page_the_app_draws() {
    typing_behind(&["--visual"], true);
}
