//! Try branch only: which windows a file dialog of a helper process opens (its
//! list of file types, the names it suggests) and what the client makes of them.
#![cfg(windows)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use freefall_client_core::backend::{AxAction, Backends};
use freefall_client_core::lines::Button;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::{self, CaptureScope};
use freefall_client_core::protocol::Mode;
use freefall_windows::win;

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn look() {
    if std::env::var("FREEFALL_WINDOWS_E2E").as_deref() != Ok("1") || std::env::var_os("GITHUB_ACTIONS").is_none() {
        return;
    }
    win::init().unwrap();
    let exe = env!("CARGO_BIN_EXE_freefall-fixture");
    let mut child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    let _app = Proc(child);
    std::thread::sleep(Duration::from_millis(800));
    let target = win::find_target("freefall-fixture").unwrap();
    let mut b = win::backends(Some(target), true).unwrap();
    let main = win::probe::windows()
        .into_iter()
        .find(|(_, w)| w.owner == target)
        .unwrap()
        .0;
    let helper = Proc(Command::new(exe).arg(format!("--open-for={main}")).spawn().unwrap());
    let pid = helper.0.id();
    let end = Instant::now() + Duration::from_secs(60);
    while !win::probe::raw_windows()
        .iter()
        .any(|w| w.pid == pid && w.class == "#32770" && w.on_screen())
    {
        assert!(Instant::now() < end, "no dialog");
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_secs(3));

    let look = |b: &mut Backends, when: &str| {
        println!("LOOK == {when}; app {} helper {pid} main {main}", target.pid);
        for w in win::probe::raw_windows()
            .iter()
            .filter(|w| w.pid == pid && w.on_screen())
        {
            println!(
                "LOOK window {} {:?} rect {:?} opener {} owner_of {:?}",
                w.hwnd,
                w.class,
                w.rect(),
                w.opener,
                win::probe::owner_of(windows::Win32::Foundation::HWND(w.hwnd as *mut _))
            );
        }
        let scope = CaptureScope::Private {
            display: 1,
            binding: target,
            name: "freefall-fixture".into(),
        };
        let bounds = b.capture.display_bounds(1).unwrap();
        let plan = privacy::plan_capture(&scope, bounds, &b.capture.windows()).unwrap();
        println!(
            "LOOK picture {:?} {:?}",
            plan.region,
            b.capture.grab(1, &plan).map(|f| f.owner)
        );
        let size = [plan.region[2] as u32, plan.region[3] as u32];
        let table = privacy::element_table(&b.ax.tree(target, plan.region, size).unwrap(), target, size).0;
        for e in &table {
            println!("LOOK   {} {:?} @{},{} {}x{}", e.role, e.title, e.x, e.y, e.w, e.h);
        }
        (plan.region, table)
    };
    let (region, table) = look(&mut b, "just opened");
    if let Some(name) = table
        .iter()
        .find(|e| e.role == "field" && e.title.as_deref() == Some("File name:"))
    {
        let click = [
            PlannedEvent::MouseMove {
                x: region[0] + (name.x + name.w / 2) as f64,
                y: region[1] + (name.y + name.h / 2) as f64,
            },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
        ];
        println!("LOOK click {:?}", b.input.post(&click, Mode::Background, Some(target)));
        let text = vec![PlannedEvent::Unicode { text: "C:\\Win".into() }];
        println!("LOOK type {:?}", b.input.post(&text, Mode::Background, Some(target)));
        std::thread::sleep(Duration::from_secs(2));
    }
    let (_, table) = look(&mut b, "after C:\\Win was typed");
    for kind in table.iter().filter(|e| {
        e.title
            .as_deref()
            .is_some_and(|t| t.starts_with("Files of type") || t == "All files")
    }) {
        println!(
            "LOOK press {:?} {:?}: {:?}",
            kind.role,
            kind.title,
            b.ax.act(target, kind, &AxAction::Press)
        );
        std::thread::sleep(Duration::from_secs(2));
        look(&mut b, "after the list of file types was pressed");
    }
}
