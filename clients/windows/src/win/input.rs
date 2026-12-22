//! Input. Background mode: window messages posted to the bound target only
//! (the window under the point; for keys the window Freefall last acted in),
//! checked against the target's pid and start time; the pointer never moves.
//! Drive mode: SendInput records tagged with EVENT_TAG in dwExtraInfo,
//! refused while the user holds a modifier (keys the agent holds aside), kept
//! on the target's window in Private mode; what the agent holds is tracked
//! and released (`keys::drive`, `Input::release_all`).

use std::time::Duration;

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
    CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, ChildWindowFromPointEx, GA_ROOT, GA_ROOTOWNER, GUITHREADINFO, GWL_STYLE,
    GetAncestor, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, WS_CAPTION, WindowFromPoint,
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
    /// The app's main windows Freefall acted in, the latest last. The first is
    /// the one that had the keyboard when the session began.
    used: Vec<isize>,
    /// The control Freefall last clicked or typed in, 0 for none.
    clicked: isize,
    /// The app's windows just before Freefall's last action, minimized ones too.
    seen: Vec<isize>,
}

/// The keyboard is in a window of the app that Freefall did not act in.
const OTHER_WINDOW: &str = "other_window";

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("input: {what}: {e}")
}

/// The window is the bound instance's (same pid, same start time).
fn owned_by(h: HWND, target: TargetBinding) -> bool {
    !h.0.is_null() && probe::pid_of(h) == target.pid && probe::start_time(target.pid) == Some(target.start_time)
}

/// The main window `h` belongs to: a control's or a dialog's, 0 when it is gone.
fn main_window(h: isize) -> isize {
    // SAFETY: a plain query; a stale handle gives null.
    unsafe { GetAncestor(probe::hwnd(h), GA_ROOTOWNER) }.0 as isize
}

/// The target's windows on screen, bottom first, each with its main window.
fn on_screen(target: TargetBinding) -> Vec<(isize, isize)> {
    let windows = winlist::paint_order(&probe::windows(), target);
    windows.iter().map(|(h, _)| (*h, main_window(*h))).collect()
}

fn has_title_bar(h: isize) -> bool {
    // SAFETY: a plain query; 0 for a stale handle.
    let style = unsafe { GetWindowLongPtrW(probe::hwnd(h), GWL_STYLE) } as u32;
    style & WS_CAPTION.0 == WS_CAPTION.0
}

/// The focus, the caret's window and the active window of the thread `h`
/// belongs to; 0 for none.
fn keyboard_of(h: HWND) -> [isize; 3] {
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain queries; both fail for a stale handle.
    match unsafe { GetGUIThreadInfo(GetWindowThreadProcessId(h, None), &mut gui) } {
        Ok(()) => [gui.hwndFocus, gui.hwndCaret, gui.hwndActive].map(|h| h.0 as isize),
        Err(_) => [0; 3],
    }
}

/// The active window of its thread, also with another app in front. One that
/// opens without the keyboard, such as a reminder, is not.
fn is_active(h: isize) -> bool {
    // A Store app's input thread is its CoreWindow's, not the frame host's.
    let own = probe::owner_of(probe::hwnd(h)).1;
    [h, own].iter().any(|w| keyboard_of(probe::hwnd(*w))[2] == *w)
}

/// The target's control that takes keys (`winlist::window_for_keys`, then
/// `winlist::control_for_keys`). With nothing in `used` yet it is wherever
/// the app's topmost window has the keyboard. It must belong to the target.
fn focus_window(target: TargetBinding, used: &[isize], clicked: isize) -> Result<HWND, String> {
    let windows = on_screen(target);
    let top = windows.last().ok_or("off_target_window")?.0;
    let window = match used {
        [] => top,
        // SAFETY: a plain query; false for a stale handle.
        used => winlist::window_for_keys(&windows, used, &|h| {
            unsafe { IsWindowVisible(probe::hwnd(h)) }.as_bool()
        })
        .ok_or(OTHER_WINDOW)?,
    };
    let main = main_window(window);
    // Another of the app's windows on screen, not a helper that is never shown.
    let elsewhere = |h| main_window(h) != main && windows.iter().any(|(_, m)| *m == main_window(h));
    // SAFETY: a plain query; a stale handle gives null.
    let root = unsafe { GetAncestor(probe::hwnd(clicked), GA_ROOT) }.0 as isize;
    let clicked = if root == window { clicked } else { 0 };
    // A Store app's input thread is its CoreWindow's, not the frame host's.
    let window = probe::hwnd(probe::owner_of(probe::hwnd(window)).1);
    let h = winlist::control_for_keys(keyboard_of(window), clicked, window.0 as isize, &|h| {
        used.is_empty() || !elsewhere(h)
    });
    let h = probe::hwnd(h.ok_or(OTHER_WINDOW)?);
    if !owned_by(h, target) {
        return Err("off_target_window".into());
    }
    Ok(h)
}

/// The innermost child of `window` at a point of the screen, whatever covers it.
fn control_at(window: HWND, screen: POINT) -> HWND {
    let mut h = window;
    loop {
        let mut at = screen;
        // SAFETY: plain queries; a stale handle finds no child.
        let child = unsafe {
            let _ = ScreenToClient(h, &mut at);
            ChildWindowFromPointEx(h, at, CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT)
        };
        if child.is_invalid() || child == h {
            return h;
        }
        h = child;
    }
}

fn post(h: HWND, msg: u32, wparam: usize, lparam: isize) -> Result<(), String> {
    // SAFETY: PostMessageW copies the values; the window was checked to be the target's.
    unsafe { PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(lparam)) }.map_err(err("post"))
}

fn background(input: &mut WinInput, events: &[PlannedEvent], target: TargetBinding) -> Result<&'static str, String> {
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
                if [
                    background::WM_LBUTTONDOWN,
                    background::WM_RBUTTONDOWN,
                    background::WM_MBUTTONDOWN,
                ]
                .contains(&msg)
                {
                    input.before_action(target);
                    input.uses(h);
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
            Msg::Key { msg, vk } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(input.keys_go_to(target)?),
                };
                // SAFETY: a pure mapping call.
                let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
                let extended = keys::EXTENDED_VKS.contains(&vk);
                post(h, msg, vk as usize, background::key_lparam(msg, scan, extended))?;
            }
            Msg::Char { unit } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(input.keys_go_to(target)?),
                };
                post(h, background::WM_CHAR, unit as usize, 1)?;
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
    pub fn new(target: Option<TargetBinding>) -> Self {
        let mut input = Self::default();
        if let Some(t) = target {
            input.before_action(t);
            let start = focus_window(t, &[], 0).ok();
            input.used = start.map(|h| main_window(h.0 as isize)).into_iter().collect();
        }
        input
    }

    /// The control the next keys go to. A window that opened since the last
    /// action and took the keyboard belongs to the task now.
    fn keys_go_to(&mut self, target: TargetBinding) -> Result<HWND, String> {
        let mut titled = on_screen(target);
        titled.retain(|(h, _)| has_title_bar(*h) && is_active(*h));
        for main in winlist::opened(&titled, &self.seen) {
            self.works_in(main);
        }
        self.before_action(target);
        focus_window(target, &self.used, self.clicked)
    }

    fn works_in(&mut self, main: isize) {
        self.used.retain(|w| *w != main);
        self.used.push(main);
    }

    /// Freefall clicked or typed in this control: the next keys go there.
    fn uses(&mut self, h: HWND) {
        self.clicked = h.0 as isize;
        self.works_in(main_window(self.clicked));
    }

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
            Mode::Background => background(self, events, target.ok_or("no_target_app")?),
            Mode::Drive => self.drive(events, target),
            Mode::DryRun | Mode::Guide => Err("bad_command: nothing is posted in this mode".into()),
        }
    }

    fn before_action(&mut self, target: TargetBinding) {
        let ours = probe::windows().into_iter().filter(|(_, w)| w.owner == target);
        self.seen = ours.map(|(h, _)| h).collect();
    }

    fn acted_in(&mut self, window: i64, (x, y): (f64, f64)) {
        let at = POINT {
            x: x.floor() as i32,
            y: y.floor() as i32,
        };
        self.uses(control_at(probe::hwnd(window as isize), at));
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
