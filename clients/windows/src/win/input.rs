//! Input. Background mode: window messages posted to the bound target only
//! (the window under the point, or the target's focused window), checked
//! against the target's pid and start time; the pointer never moves.
//! Drive mode: SendInput records tagged with EVENT_TAG in dwExtraInfo,
//! refused while the user holds a modifier (keys the agent holds aside), kept
//! on the target's window in Private mode; what the agent holds is tracked
//! and released (`keys::drive`, `Input::release_all`).

use std::time::{Duration, Instant};

use freefall_client_core::backend::Input;
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindowThreadProcessId,
    PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, WM_NULL, WindowFromPoint,
};

use super::{monitor, probe};
use crate::background::{self, Msg};
use crate::keys::{self, EXTRA_INFO, Record};
use crate::winlist;

/// Holds what the agent holds down in drive mode, so the modifier guard
/// skips it and `release_all` lets go of it.
#[derive(Default)]
pub struct WinInput {
    held: Held,
    /// The layout the keys in `held` went down with (public #1561).
    held_layout: keys::HeldLayout<HKL>,
    /// The last key posted in background mode, until something is typed behind it.
    posted_key: Option<Instant>,
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("input: {what}: {e}")
}

/// The window is the bound instance's (same pid, same start time).
fn owned_by(h: HWND, target: TargetBinding) -> bool {
    !h.0.is_null() && probe::pid_of(h) == target.pid && probe::start_time(target.pid) == Some(target.start_time)
}

/// The target's control that takes keys: the thread's focus window; when
/// that is null (the app is in the background, so Windows reports no
/// focus), the caret's window, then the thread's active window, then the
/// topmost window. Each candidate must belong to the target.
fn focus_window(target: TargetBinding) -> Result<HWND, String> {
    let windows = probe::windows();
    let top = winlist::paint_order(&windows, target)
        .last()
        .map(|(h, _)| probe::hwnd(*h))
        .ok_or("off_target_window")?;
    // A Store app's input thread is its CoreWindow's, not the frame host's.
    let top = probe::hwnd(probe::owner_of(top).1);
    // SAFETY: plain queries on a window of the target.
    unsafe {
        let thread = GetWindowThreadProcessId(top, None);
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let candidates = if GetGUIThreadInfo(thread, &mut gui).is_ok() {
            [gui.hwndFocus, gui.hwndCaret, gui.hwndActive].map(|h| h.0 as isize)
        } else {
            [0; 3]
        };
        let h = probe::hwnd(winlist::first_window(&candidates, top.0 as isize));
        if !owned_by(h, target) {
            return Err("off_target_window".into());
        }
        Ok(h)
    }
}

fn post(h: HWND, msg: u32, wparam: usize, lparam: isize) -> Result<(), String> {
    // SAFETY: PostMessageW copies the values; the window was checked to be the target's.
    unsafe { PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(lparam)) }.map_err(err("post"))
}

/// How long an app gets to make the character of a posted key.
const KEY: Duration = Duration::from_millis(50);
/// An app that answers this fast is not busy.
const AT_ONCE: Duration = Duration::from_millis(2);
/// The longest wait for a busy app.
const BUSY: Duration = Duration::from_secs(1);

/// An app makes the character of a posted key when it takes the key, behind
/// everything already posted. So what is typed next waits until it has: `KEY`
/// after the key was posted, or after a busy app takes messages again.
fn wait_for_key(h: HWND, posted: Instant) {
    let start = Instant::now();
    let mut from = posted;
    while start.elapsed() < BUSY {
        std::thread::sleep(KEY.saturating_sub(from.elapsed()));
        let asked = Instant::now();
        let left = BUSY.saturating_sub(start.elapsed()).as_millis() as u32;
        // SAFETY: WM_NULL does nothing. An app answers it between two messages.
        unsafe { SendMessageTimeoutW(h, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, left, None) };
        if asked.elapsed() < AT_ONCE {
            return;
        }
        from = Instant::now();
    }
}

/// Post one key or character to `h`. `posted_key` is the last key whose
/// character may still be missing.
fn post_typed(h: HWND, m: &Msg, posted_key: &mut Option<Instant>) -> Result<(), String> {
    if let (Msg::TypedKey { .. } | Msg::Char { .. }, Some(posted)) = (m, *posted_key) {
        wait_for_key(h, posted);
        *posted_key = None;
    }
    // SAFETY: a pure mapping call.
    let scan = |vk: u16| unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
    match *m {
        Msg::Key { msg, vk } => {
            *posted_key = Some(Instant::now());
            let extended = keys::EXTENDED_VKS.contains(&vk);
            post(h, msg, vk as usize, background::key_lparam(msg, scan(vk), extended))
        }
        Msg::TypedKey { vk } => background::typed_key(vk, scan(vk))
            .into_iter()
            .try_for_each(|(msg, w, l)| post(h, msg, w, l)),
        Msg::Char { unit } => post(h, background::WM_CHAR, unit as usize, 1),
        _ => Ok(()),
    }
}

fn background(
    events: &[PlannedEvent],
    target: TargetBinding,
    posted_key: &mut Option<Instant>,
) -> Result<&'static str, String> {
    let msgs = background::messages(events)?;
    let mut focus: Option<HWND> = None;
    for m in msgs {
        match m {
            Msg::Mouse { msg, x, y, wparam } => {
                let screen = POINT {
                    x: x.floor() as i32,
                    y: y.floor() as i32,
                };
                // SAFETY: plain queries; the result is checked before use.
                let h = unsafe { WindowFromPoint(screen) };
                if !owned_by(h, target) {
                    return Err("off_target_window".into());
                }
                let mut client = screen;
                // SAFETY: valid window and out pointer.
                unsafe {
                    let _ = ScreenToClient(h, &mut client);
                }
                post(h, msg, wparam, background::point_lparam(client.x, client.y))?;
            }
            Msg::Wheel { msg, x, y, delta } => {
                let screen = POINT {
                    x: x.floor() as i32,
                    y: y.floor() as i32,
                };
                // SAFETY: as above.
                let h = unsafe { WindowFromPoint(screen) };
                if !owned_by(h, target) {
                    return Err("off_target_window".into());
                }
                post(
                    h,
                    msg,
                    ((delta as u16) as usize) << 16,
                    background::point_lparam(screen.x, screen.y),
                )?;
            }
            Msg::Key { .. } | Msg::TypedKey { .. } | Msg::Char { .. } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(focus_window(target)?),
                };
                post_typed(h, &m, posted_key)?;
            }
            Msg::Sleep { ms } => std::thread::sleep(Duration::from_millis(ms)),
        }
    }
    Ok("pid-events")
}

fn input(r: &Record) -> Option<INPUT> {
    Some(match *r {
        Record::Mouse { dx, dy, data, flags } => INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: MOUSE_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Key { vk, scan, flags } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Sleep { .. } => return None,
    })
}

/// One SendInput call; returns how many records Windows accepted.
fn send(records: &[Record]) -> usize {
    let inputs: Vec<INPUT> = records.iter().filter_map(input).collect();
    if inputs.is_empty() {
        return records.len();
    }
    // SAFETY: a slice of fully initialized INPUT records.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) as usize }
}

/// The virtual screen and the foreground thread's keyboard layout.
fn screen_and_layout() -> (keys::VirtualScreen, HKL) {
    // SAFETY: system metrics and the foreground thread's layout are plain reads.
    unsafe {
        let screen = [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ];
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        (screen, GetKeyboardLayout(thread))
    }
}

fn layout_fn(layout: HKL) -> impl Fn(char) -> Option<i16> {
    move |c| {
        let mut units = [0u16; 2];
        // SAFETY: VkKeyScanExW is a pure lookup in the layout.
        (c.encode_utf16(&mut units).len() == 1).then(|| unsafe { VkKeyScanExW(units[0], layout) })
    }
}

impl WinInput {
    fn drive(&mut self, events: &[PlannedEvent], target: Option<TargetBinding>) -> Result<&'static str, String> {
        // SAFETY: GetAsyncKeyState only reads key state.
        keys::modifier_guard(
            &|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0,
            &keys::held_vks(&self.held),
        )?;
        if let Some(target) = target {
            // Private mode: the pointer and the keys stay on the bound app,
            // as in background mode. Checked before anything is sent.
            let mut cursor = POINT::default();
            // SAFETY: plain reads; results are checked before use.
            let (cursor, front) = unsafe {
                let _ = GetCursorPos(&mut cursor);
                (cursor, GetForegroundWindow())
            };
            let on_target = |x: f64, y: f64| {
                // SAFETY: a plain query; the window is checked against the target.
                owned_by(
                    unsafe {
                        WindowFromPoint(POINT {
                            x: x.floor() as i32,
                            y: y.floor() as i32,
                        })
                    },
                    target,
                )
            };
            keys::require_on_target(
                events,
                (cursor.x as f64, cursor.y as f64),
                &on_target,
                owned_by(front, target),
            )?;
        }
        let (screen, front_layout) = screen_and_layout();
        let layout = self.held_layout.for_batch(front_layout);
        // Checked again before each typed character after the first (#939
        // review): Esc, a takeover, a held modifier or another window in
        // front stops the line within one pause.
        let user_input = monitor::user_input_count;
        // SAFETY: GetAsyncKeyState only reads key state.
        let modifiers =
            |held: &Held| keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &keys::held_vks(held));
        // SAFETY: a plain read.
        let front = || unsafe { GetForegroundWindow() }.0 as isize;
        let on_target = |w: isize| target.is_none_or(|t| owned_by(HWND(w as *mut _), t));
        let mut watch = keys::TypingWatch::new(&user_input, &modifiers, &front, &on_target);
        let driven = keys::drive(
            events,
            screen,
            &layout_fn(layout),
            &mut self.held,
            &mut send,
            &mut |ms| std::thread::sleep(Duration::from_millis(ms)),
            &mut |ms, held| {
                std::thread::sleep(Duration::from_millis(ms));
                watch.check(held)
            },
        );
        self.held_layout.after_batch(&self.held, layout);
        driven?;
        Ok("hid-events")
    }
}

impl Input for WinInput {
    fn name(&self) -> &'static str {
        "win32"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        match mode {
            Mode::Background => background(events, target.ok_or("no_target_app")?, &mut self.posted_key),
            Mode::Drive => self.drive(events, target),
            Mode::DryRun | Mode::Guide => Err("bad_command: nothing is posted in this mode".into()),
        }
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.release_with(keys::release_records)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_with(keys::let_go_records)
    }
}

type Records = fn(&Held, keys::VirtualScreen, &dyn Fn(char) -> Option<i16>) -> Vec<keys::Record>;

impl WinInput {
    fn release_with(&mut self, records_for: Records) -> Result<Vec<String>, String> {
        if self.held.is_empty() {
            return Ok(Vec::new());
        }
        let names = self.held.names();
        let (screen, front_layout) = screen_and_layout();
        let layout = self.held_layout.for_release(front_layout);
        let records = records_for(&self.held, screen, &layout_fn(layout));
        // Forget them either way: retrying a blocked release would only repeat.
        self.held.clear();
        if send(&records) < records.len() {
            return Err(format!("input: Windows blocked releasing {}", names.join(", ")));
        }
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::sync::{Arc, Mutex};

    use windows::Win32::System::LibraryLoader::LoadLibraryW;
    use windows::Win32::UI::Input::KeyboardAndMouse::SetKeyboardState;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, GetMessageW, IsWindowVisible,
        MSG, SendMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_GETTEXT, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::*;

    /// A text control that is never shown, in this process, on a thread with
    /// an ordinary message loop that spends `each` on every message and takes
    /// none while `busy` is held.
    fn editor(class: PCWSTR, each: Duration, busy: Arc<Mutex<()>>) -> HWND {
        let class = class.0 as usize;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let style = WS_POPUP | WINDOW_STYLE((ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL) as u32);
            // SAFETY: a window of this thread, with its message loop; the class name is static.
            unsafe {
                let _ = LoadLibraryW(w!("msftedit.dll"));
                let class = PCWSTR(class as *const u16);
                let ex = WINDOW_EX_STYLE(0);
                let h = CreateWindowExW(ex, class, w!(""), style, 0, 0, 400, 200, None, None, None, None).unwrap();
                assert!(!IsWindowVisible(h).as_bool());
                tx.send(h.0 as isize).unwrap();
                let mut m = MSG::default();
                while GetMessageW(&mut m, None, 0, 0).as_bool() {
                    drop(busy.lock());
                    std::thread::sleep(each);
                    // No key is down for this thread, whatever is held on the real
                    // keyboard: with Ctrl, a Return or Tab becomes something else.
                    let _ = SetKeyboardState(&[0; 256]);
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        });
        HWND(rx.recv().unwrap() as *mut _)
    }

    /// Post the lines as `background` does, one right behind the other.
    fn type_lines(h: HWND, lines: &[&str]) {
        let mut posted_key = None;
        for line in lines {
            for m in background::messages(&[PlannedEvent::Unicode { text: (*line).into() }]).unwrap() {
                post_typed(h, &m, &mut posted_key).unwrap();
            }
        }
    }

    /// The text once the app has all `n` characters (or 30 s went by).
    fn arrived(h: HWND, n: usize) -> String {
        let start = Instant::now();
        loop {
            let mut b = vec![0u16; 4096];
            let (len, at) = (WPARAM(b.len()), LPARAM(b.as_mut_ptr() as isize));
            // SAFETY: the buffer outlives the call and its length is passed.
            let got = unsafe { SendMessageW(h, WM_GETTEXT, Some(len), Some(at)) }.0 as usize;
            let text = String::from_utf16_lossy(&b[..got]).replace("\r\n", "\n");
            if text.chars().count() >= n || start.elapsed() > Duration::from_secs(30) {
                return text;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn background_typing_keeps_line_breaks_and_tabs_in_place() {
        // Typed as separate lines, one right behind the other.
        let mail = ["The report is ready. ", "Dear team,\n\nThanks,\n\tMe", " and you\n"];
        for each in [Duration::ZERO, Duration::from_millis(1)] {
            for (name, class) in [("EDIT", w!("EDIT")), ("rich edit", w!("RICHEDIT50W"))] {
                for lines in [&["one line"][..], &["line one\nline two"], &["Name\tValue"], &mail] {
                    let h = editor(class, each, Arc::default());
                    type_lines(h, lines);
                    let want = lines.concat();
                    assert_eq!(arrived(h, want.chars().count()), want, "{name}, {each:?} a message");
                }
            }
        }
    }

    #[test]
    fn a_line_waits_for_the_last_key_of_the_line_before_while_the_app_is_busy() {
        // The app takes nothing from `after` ms on, for 200 ms.
        for (after, lines) in [
            (0, ["a\n", "b"]),
            (0, ["a\n", "\tb"]),
            (0, ["a\t", "\nb"]),
            // Busy only once the text has started, reported in #2761.
            (25, ["\n\tH2\n", "OK"]),
        ] {
            for (name, class) in [("EDIT", w!("EDIT")), ("rich edit", w!("RICHEDIT50W"))] {
                // A rich edit takes a Return before the characters waiting in front of
                // it, so its Tab and Return change places whatever is posted.
                if name == "rich edit" && lines[1].starts_with('\n') {
                    continue;
                }
                let busy = Arc::new(Mutex::new(()));
                let h = editor(class, Duration::ZERO, busy.clone());
                let (tx, rx) = channel();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(after));
                    let _held = busy.lock();
                    let _ = tx.send(());
                    std::thread::sleep(Duration::from_millis(200));
                });
                if after == 0 {
                    rx.recv().unwrap();
                }
                type_lines(h, &lines);
                let want = lines.concat();
                assert_eq!(arrived(h, want.chars().count()), want, "{name}");
            }
        }
    }

    #[test]
    fn a_frozen_app_does_not_hold_the_typing_up_for_long() {
        let busy = Arc::new(Mutex::new(()));
        let h = editor(w!("EDIT"), Duration::ZERO, busy.clone());
        let held = busy.lock().unwrap();
        let start = Instant::now();
        type_lines(h, &["a\n", "b"]);
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
        drop(held);
        arrived(h, 3);
    }
}
