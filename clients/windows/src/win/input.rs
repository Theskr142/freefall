//! Input. Background mode: window messages posted to the bound target only
//! (the window under the point, or the target's focused window), checked
//! against the target's pid and start time; the pointer never moves. Where
//! the app ignores mouse messages, the control at the point (`ax::AtPoint`).
//! Drive mode: SendInput records tagged with EVENT_TAG in dwExtraInfo,
//! refused while the user holds a modifier (keys the agent holds aside), kept
//! on the target's window in Private mode; what the agent holds is tracked
//! and released (`keys::drive`, `Input::release_all`).

use std::cell::Cell;
use std::time::{Duration, Instant};

use freefall_client_core::backend::{Input, NOT_RESPONDING};
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use windows::Win32::Foundation::{
    ERROR_TIMEOUT, GetLastError, HWND, LPARAM, LRESULT, NO_ERROR, POINT, SetLastError, WPARAM,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GW_CHILD, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindow,
    GetWindowThreadProcessId, IsWindow, MSG, MsgWaitForMultipleObjects, PM_NOREMOVE, PeekMessageW, PostMessageW,
    QS_ALLINPUT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG,
    SendMessageCallbackW, SendMessageTimeoutW, WM_NULL, WindowFromPoint,
};

use super::{ax, monitor, probe};
use crate::background::{self, Msg};
use crate::keys::{self, EXTRA_INFO, Record};
use crate::surface::{self, Gesture};
use crate::winlist;

/// Holds what the agent holds down in drive mode, so the modifier guard
/// skips it and `release_all` lets go of it.
#[derive(Default)]
pub struct WinInput {
    /// Whether a successful Drive post may still bring a window forward (#939).
    focus: keys::FocusInput,
    held: Held,
    /// The layout the keys in `held` went down with (public #1561).
    held_layout: keys::HeldLayout<HKL>,
    typist: Typist,
    /// Made at the first click or scroll in background mode.
    at_point: Option<ax::AtPoint>,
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
    let h = probe::hwnd(winlist::first_window(&keyboard_of(top), top.0 as isize));
    if !owned_by(h, target) {
        return Err("off_target_window".into());
    }
    Ok(h)
}

/// The focused control, the caret's window and the active window of the thread
/// `h` belongs to; 0 for each one Windows does not report.
fn keyboard_of(h: HWND) -> [isize; 3] {
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain queries with a valid out pointer.
    let read = unsafe { GetGUIThreadInfo(GetWindowThreadProcessId(h, None), &mut gui) };
    match read {
        Ok(()) => [gui.hwndFocus, gui.hwndCaret, gui.hwndActive].map(|h| h.0 as isize),
        Err(_) => [0; 3],
    }
}

/// No text field of the app has the keyboard, and the window throws text away.
const NO_TEXT_FIELD: &str = "no_text_field";

/// Text sent to `h` arrives: its app has the keyboard in a control, or it is a
/// window that takes text all the same.
fn takes_text(h: HWND) -> bool {
    let [focus, caret, _] = keyboard_of(h);
    // SAFETY: a plain query; an error for a stale handle or no child.
    let has_children = || unsafe { GetWindow(h, GW_CHILD) }.is_ok_and(|c| !c.is_invalid());
    focus != 0 || caret != 0 || winlist::takes_text_unfocused(&probe::class_name(h), has_children())
}

/// The control the text of this line goes to. A click or press just before
/// may still be putting the keyboard there, so the app gets a moment.
fn text_goes_to(target: TargetBinding, t: &mut Typist, go_on: &GoOn) -> Result<HWND, String> {
    let start = Instant::now();
    loop {
        let h = t.ready(&mut || focus_window(target), go_on)?;
        if takes_text(h) {
            return Ok(h);
        }
        if start.elapsed() > AFTER_CLICK {
            return Err(NO_TEXT_FIELD.into());
        }
        std::thread::sleep(TAKE);
        go_on()?;
    }
}

fn post(h: HWND, msg: u32, wparam: usize, lparam: isize) -> Result<(), String> {
    // SAFETY: PostMessageW copies the values; the window was checked to be the target's.
    unsafe { PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(lparam)) }.map_err(err("post"))
}

/// How long an app gets to take what was posted to it before it is asked.
const TAKE: Duration = Duration::from_millis(50);
/// An app that answers this fast is not busy.
const AT_ONCE: Duration = Duration::from_millis(2);
/// The longest wait for an app that is busy but answers: after one key, and in
/// one line. The brain gives a line 30 s.
const BUSY: Duration = Duration::from_secs(1);
const BUSY_LINE: Duration = Duration::from_secs(10);
/// Windows itself calls an app that does not answer this long "Not Responding".
const FROZEN: Duration = Duration::from_secs(5);

/// How long an app gets after a click or press to put the keyboard in a control.
const AFTER_CLICK: Duration = Duration::from_millis(500);

/// Wait until the app answers. It does so between two messages, after
/// everything that was sent to it before.
fn answered(h: HWND) -> Result<(), String> {
    let ms = FROZEN.as_millis() as u32;
    // SAFETY: WM_NULL does nothing; the last error is this thread's own.
    let (answer, e) = unsafe {
        SetLastError(NO_ERROR);
        let r = SendMessageTimeoutW(h, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, ms, None);
        (r, GetLastError())
    };
    match e {
        _ if answer.0 != 0 => Ok(()),
        NO_ERROR | ERROR_TIMEOUT => Err(NOT_RESPONDING.into()),
        e => Err(err("send")(e.into())),
    }
}

/// The window is still there.
fn alive(h: HWND) -> bool {
    // SAFETY: a plain query; false for a stale handle.
    unsafe { IsWindow(Some(h)) }.as_bool()
}

/// Text for the target, as a person types it: the next key or character only
/// goes out once the app has taken the last one.
///
/// Keys are posted, because dialogs and many toolkits look for Return and Tab
/// in their message loop. The app makes the character of a posted key itself,
/// behind everything already waiting, and some throw waiting characters away
/// (WPF after a key it used, Chromium takes them for the key's own). So nothing
/// may wait while a key is taken, not even its own release: Firefox looks for
/// the character right behind the key. Its windows get a Return as the key
/// alone, so a busy one is safe too. Characters are sent, one at a time: Qt
/// and LibreOffice take a second one inside the first, and they change places.
#[derive(Default)]
struct Typist {
    /// When something was last posted, until a wait for it.
    posted: Option<Instant>,
    /// The app did not answer when it was last asked.
    stuck: bool,
    /// How long this line has waited for a busy app.
    waited: Duration,
}

impl Typist {
    /// The window that takes the next key or character, once the app has taken
    /// what was posted: `TAKE` after that, or after a busy app answers again.
    /// A Return or Tab may move the focus, so `window` is asked after the wait.
    /// An app that does not answer gets nothing more.
    fn ready(&mut self, window: &mut Window, go_on: &GoOn) -> Result<HWND, String> {
        let Some(mut from) = self.posted else {
            let h = window()?;
            return answered(h).map(|()| h);
        };
        let (start, mut again) = (Instant::now(), false);
        let patience = BUSY.min(BUSY_LINE.saturating_sub(self.waited));
        loop {
            std::thread::sleep(TAKE.saturating_sub(from.elapsed()));
            go_on()?;
            let h = window()?;
            let asked = Instant::now();
            answered(h).inspect_err(|_| self.stuck = true)?;
            // An app that has just come back answers before it takes the key.
            let slow = std::mem::take(&mut self.stuck) || asked.elapsed() > AT_ONCE;
            if !slow || (again && start.elapsed() > patience) {
                self.waited += start.elapsed();
                self.posted = None;
                return Ok(h);
            }
            (from, again) = (Instant::now(), true);
        }
    }

    /// Post one key message to `h`.
    fn key(&mut self, h: HWND, msg: u32, vk: u16) -> Result<(), String> {
        // SAFETY: a pure mapping call.
        let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
        self.posted = Some(Instant::now());
        if msg == background::WM_KEYDOWN
            && background::acts_on_the_key(&probe::class_name(h))
            && let Some(msgs) = background::key_down_once(vk, scan)
        {
            return msgs.into_iter().try_for_each(|(msg, w, l)| post(h, msg, w, l));
        }
        let extended = keys::EXTENDED_VKS.contains(&vk);
        post(h, msg, vk as usize, background::key_lparam(msg, scan, extended))
    }

    /// Release a key where it went down, once the app has taken it.
    fn key_up(&mut self, focus: &mut Option<HWND>, h: HWND, vk: u16, go_on: &GoOn) -> Result<(), String> {
        let taken = match self.posted {
            Some(_) => self.ready(&mut || Ok(h), go_on).map(|_| ()),
            None => Ok(()),
        };
        if !alive(h) {
            // The key closed its window.
            (self.posted, self.stuck, *focus) = (None, false, None);
            return Ok(());
        }
        self.key(h, background::WM_KEYUP, vk)?;
        if taken.is_ok() && [keys::VK_RETURN, keys::VK_TAB].contains(&vk) {
            // They act when they go down, so there is nothing to wait for.
            (self.posted, *focus) = (None, None);
        }
        taken
    }

    /// Send one character to `h` and wait until the app is done with it. Asking
    /// whether the app answers is not enough: LibreOffice does so in the middle
    /// of one, and the next one then goes in front. With a callback the app may
    /// call out while it handles one, which Windows refuses in an ordinary send.
    fn char(&mut self, h: HWND, unit: u16) -> Result<(), String> {
        let n = SENT.get() + 1;
        SENT.set(n);
        // SAFETY: the values are copied; the window was checked to be the target's.
        unsafe { SendMessageCallbackW(h, background::WM_CHAR, WPARAM(unit as usize), LPARAM(1), Some(done), n) }
            .map_err(err("send"))?;
        let (start, mut asked) = (Instant::now(), false);
        let patience = FROZEN.min(BUSY_LINE.saturating_sub(self.waited));
        while DONE.get() < n {
            if !alive(h) {
                // A box that closes with its last character: the rest goes elsewhere.
                self.posted = Some(Instant::now());
                break;
            }
            if start.elapsed() > patience {
                // A letter that opens a dialog is only done once that closes.
                self.waited += start.elapsed();
                break;
            }
            if !asked && start.elapsed() > BUSY.min(patience) {
                answered(h)?;
                asked = true;
            }
            // SAFETY: waits for this thread's own messages and looks at them, which runs `done`.
            unsafe {
                MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT);
                let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
            }
        }
        Ok(())
    }
}

thread_local! {
    /// The number of the last character that was sent, and of the last one an app is done with.
    static SENT: Cell<usize> = const { Cell::new(0) };
    static DONE: Cell<usize> = const { Cell::new(0) };
}

extern "system" fn done(_: HWND, _: u32, n: usize, _: LRESULT) {
    // One that took too long may come in after later ones.
    DONE.set(n.max(DONE.get()));
}

/// The window that takes a click or a scroll, once its app answers. A frozen
/// app would take every click once it comes back, one for each try of the
/// planner. The wait gives another window time to come in between, so `window`
/// is asked again.
fn takes_mouse(window: &mut MouseWindow, go_on: &GoOn) -> Result<(HWND, POINT), String> {
    answered(window()?.0)?;
    go_on()?;
    window()
}

type MouseWindow<'a> = dyn FnMut() -> Result<(HWND, POINT), String> + 'a;
type Window<'a> = dyn FnMut() -> Result<HWND, String> + 'a;
type GoOn<'a> = dyn Fn() -> Result<(), String> + 'a;

/// Type keys and characters; `focus` is the window they go to, kept until a
/// key may have moved it.
fn type_one(
    t: &mut Typist,
    m: &Msg,
    focus: &mut Option<HWND>,
    window: &mut Window,
    go_on: &GoOn,
) -> Result<(), String> {
    let up = matches!(m, Msg::Key { msg, .. } if *msg == background::WM_KEYUP);
    let h = match *focus {
        Some(h) if up || t.posted.is_none() => h,
        _ => *focus.insert(t.ready(window, go_on)?),
    };
    match *m {
        Msg::Key { vk, .. } if up => t.key_up(focus, h, vk, go_on),
        Msg::Key { msg, vk } => t.key(h, msg, vk),
        Msg::Char { unit } => {
            go_on()?; // a slow app takes seconds for a long text
            t.char(h, unit)
        }
        _ => Ok(()),
    }
}

/// The target's window under a point.
fn window_at(x: f64, y: f64, target: TargetBinding) -> Result<(HWND, POINT), String> {
    let screen = POINT {
        x: x.floor() as i32,
        y: y.floor() as i32,
    };
    // SAFETY: a plain query; the result is checked before use.
    let h = unsafe { WindowFromPoint(screen) };
    if !owned_by(h, target) {
        return Err("off_target_window".into());
    }
    Ok((h, screen))
}

fn background(events: &[PlannedEvent], target: TargetBinding, t: &mut Typist) -> Result<&'static str, String> {
    let msgs = background::messages(events)?;
    let esc = monitor::esc_twice_count();
    let go_on = || match monitor::esc_twice_count() {
        n if n == esc && n != u64::MAX => Ok(()),
        _ => Err("interrupted: Esc twice while typing".to_string()),
    };
    let mut focus: Option<HWND> = None;
    t.waited = Duration::ZERO;
    if events.iter().any(|e| matches!(e, PlannedEvent::Unicode { .. })) {
        // Before the first character, so a refusal means that nothing was typed.
        focus = Some(text_goes_to(target, t, &go_on)?);
    }
    // The app is asked once: the second half of a double click must not wait.
    let mut asked = false;
    let mut mouse = |x, y| {
        if std::mem::replace(&mut asked, true) {
            window_at(x, y, target)
        } else {
            takes_mouse(&mut || window_at(x, y, target), &go_on)
        }
    };
    for m in msgs {
        match m {
            Msg::Mouse { msg, x, y, wparam } => {
                let (h, screen) = mouse(x, y)?;
                let mut client = screen;
                // SAFETY: valid window and out pointer.
                unsafe {
                    let _ = ScreenToClient(h, &mut client);
                }
                post(h, msg, wparam, background::point_lparam(client.x, client.y))?;
                t.posted = Some(Instant::now());
            }
            Msg::Wheel { msg, x, y, delta } => {
                let (h, screen) = mouse(x, y)?;
                post(
                    h,
                    msg,
                    ((delta as u16) as usize) << 16,
                    background::point_lparam(screen.x, screen.y),
                )?;
                t.posted = Some(Instant::now());
            }
            Msg::Key { .. } | Msg::Char { .. } => type_one(t, &m, &mut focus, &mut || focus_window(target), &go_on)?,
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
    fn background(&mut self, events: &[PlannedEvent], target: TargetBinding) -> Result<&'static str, String> {
        if let Some(gesture) = surface::gesture(events) {
            let (x, y) = gesture.point();
            let (h, _) = window_at(x, y, target)?;
            if !matches!(gesture, Gesture::Scroll { .. }) {
                answered(h)?; // a click that waits in a frozen app comes later
            }
            if self.at_point.is_none() {
                self.at_point = ax::AtPoint::new().ok();
            }
            if let Some(at_point) = &self.at_point
                && let Some(via) = at_point.act(gesture, target)?
            {
                self.typist.posted = Some(Instant::now());
                return Ok(via);
            }
        }
        background(events, target, &mut self.typist)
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
        let watch = keys::TypingWatch::new(&user_input, &modifiers, &front, &on_target);
        let driven = self.focus.post(events, watch, |watch| {
            keys::drive(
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
            )
        });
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
            Mode::Background => self.background(events, target.ok_or("no_target_app")?),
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
        CreateWindowExW, DefWindowProcW, DispatchMessageW, ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, GetMessageW,
        IsWindowVisible, PM_REMOVE, RegisterClassW, SendMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
        WM_GETTEXT, WM_KEYFIRST, WM_KEYLAST, WNDCLASSW, WS_POPUP,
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

    /// Type the lines as `background` does, one right behind the other.
    fn try_lines(t: &mut Typist, h: HWND, lines: &[&str]) -> Result<(), String> {
        for line in lines {
            t.waited = Duration::ZERO;
            let mut focus = None;
            for m in background::messages(&[PlannedEvent::Unicode { text: (*line).into() }]).unwrap() {
                type_one(t, &m, &mut focus, &mut || Ok(h), &|| Ok(()))?;
            }
        }
        Ok(())
    }

    fn type_lines(h: HWND, lines: &[&str]) {
        try_lines(&mut Typist::default(), h, lines).unwrap();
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
    fn a_frozen_app_is_reported_and_gets_no_more_text() {
        let busy = Arc::new(Mutex::new(()));
        let h = editor(w!("EDIT"), Duration::ZERO, busy.clone());
        let held = busy.lock().unwrap();
        let mut t = Typist::default();
        let start = Instant::now();
        assert_eq!(try_lines(&mut t, h, &["a\n", "b"]), Err(NOT_RESPONDING.into()));
        assert!(
            start.elapsed() < FROZEN + Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );
        // The planner tries again: still nothing goes in.
        for _ in 0..2 {
            assert_eq!(try_lines(&mut t, h, &["b"]), Err(NOT_RESPONDING.into()));
        }
        let at = Ok((h, POINT::default()));
        assert_eq!(takes_mouse(&mut || at.clone(), &|| Ok(())), Err(NOT_RESPONDING.into()));
        drop(held);
        try_lines(&mut t, h, &["b"]).unwrap();
        assert_eq!(arrived(h, 3), "a\nb");
        // Another window came in front, or Esc twice, during the wait.
        let mut windows = vec![Err("off_target_window".to_string()), at.clone()];
        let covered = takes_mouse(&mut || windows.pop().unwrap(), &|| Ok(()));
        assert_eq!(covered, Err("off_target_window".into()));
        let stop = || Err("interrupted".to_string());
        assert_eq!(takes_mouse(&mut || at.clone(), &stop), Err("interrupted".into()));
    }

    #[test]
    fn a_line_for_an_app_that_is_always_busy_ends_in_time() {
        let h = editor(w!("EDIT"), Duration::from_millis(30), Arc::default());
        let start = Instant::now();
        type_lines(h, &["a\n".repeat(40).as_str()]);
        assert!(
            start.elapsed() < BUSY_LINE + Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(arrived(h, 80), "a\n".repeat(40));
    }

    /// The key messages a window of this class takes for one Return and one
    /// Space, in order.
    fn keys_in(class: PCWSTR) -> [Vec<u32>; 2] {
        let made = WNDCLASSW {
            lpfnWndProc: Some(plain),
            lpszClassName: class,
            ..Default::default()
        };
        // SAFETY: a window of this thread that is never shown; the class name is static.
        unsafe {
            assert_ne!(RegisterClassW(&made), 0);
            let ex = WINDOW_EX_STYLE(0);
            let h = CreateWindowExW(ex, class, w!(""), WS_POPUP, 0, 0, 9, 9, None, None, None, None).unwrap();
            [keys::VK_RETURN, 0x20].map(|vk| {
                for msg in [background::WM_KEYDOWN, background::WM_KEYUP] {
                    Typist::default().key(h, msg, vk).unwrap();
                }
                let (mut m, mut got) = (MSG::default(), Vec::new());
                while PeekMessageW(&mut m, Some(h), WM_KEYFIRST, WM_KEYLAST, PM_REMOVE).as_bool() {
                    got.push(m.message);
                    let _ = TranslateMessage(&m);
                }
                got
            })
        }
    }

    extern "system" fn plain(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: the default handling of this thread's own window.
        unsafe { DefWindowProcW(h, msg, w, l) }
    }

    #[test]
    fn one_return_is_one_key_and_no_character_in_firefox() {
        use background::{WM_CHAR, WM_KEYDOWN, WM_KEYUP};
        let firefox = [vec![WM_KEYDOWN, WM_KEYUP], vec![WM_KEYDOWN, WM_CHAR, WM_KEYUP]];
        assert_eq!(keys_in(w!("MozillaWindowClass")), firefox);
        // Elsewhere the app makes it when it takes the key: behind the release.
        let other = [WM_KEYDOWN, WM_KEYUP, WM_CHAR];
        assert_eq!(keys_in(w!("SomeOtherApp")), [other, other]);
    }

    /// The text of `toolkit`, as its window procedure puts it together.
    static TEXT: Mutex<String> = Mutex::new(String::new());

    /// Takes a letter as Qt does: it looks into its queue again before the letter
    /// is in place. And a Return as Firefox does: it wants the character right
    /// behind the key and adds a line break itself if there is something else.
    extern "system" fn toolkit(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        let mut next = MSG::default();
        // SAFETY: plain message calls on this thread's own window.
        unsafe {
            if msg == background::WM_CHAR {
                let _ = PeekMessageW(&mut next, Some(h), 0, 0, PM_NOREMOVE);
                TEXT.lock()
                    .unwrap()
                    .push((w.0 as u8 as char).to_string().replace('\r', "\n").remove(0));
            } else if msg == background::WM_KEYDOWN {
                let any = PeekMessageW(&mut next, Some(h), WM_KEYFIRST, WM_KEYLAST, PM_NOREMOVE).as_bool();
                if !any || next.message != background::WM_CHAR {
                    TEXT.lock().unwrap().push('\n');
                }
            }
            DefWindowProcW(h, msg, w, l)
        }
    }

    #[test]
    fn letters_and_line_breaks_come_once_and_in_order_in_other_toolkits() {
        let class = WNDCLASSW {
            lpfnWndProc: Some(toolkit),
            lpszClassName: w!("FreefallToolkit"),
            ..Default::default()
        };
        // SAFETY: a class with a procedure of this process.
        assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        let h = editor(class.lpszClassName, Duration::ZERO, Arc::default());
        type_lines(h, &["Dear team,\nsee", " you\n\nMe"]);
        answered(h).unwrap();
        assert_eq!(*TEXT.lock().unwrap(), "Dear team,\nsee you\n\nMe");
    }

    /// The text of `office`.
    static LETTER: Mutex<String> = Mutex::new(String::new());

    /// Takes a letter as LibreOffice does: it answers other programs for a while
    /// before the letter is in place.
    extern "system" fn office(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: plain message calls on this thread's own window.
        unsafe {
            if msg == background::WM_CHAR {
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(5) {
                    let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
                }
                LETTER.lock().unwrap().push(w.0 as u8 as char);
            }
            DefWindowProcW(h, msg, w, l)
        }
    }

    #[test]
    fn letters_stay_in_order_in_an_app_that_answers_in_the_middle_of_one() {
        let class = WNDCLASSW {
            lpfnWndProc: Some(office),
            lpszClassName: w!("FreefallOffice"),
            ..Default::default()
        };
        // SAFETY: a class with a procedure of this process.
        assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        let h = editor(class.lpszClassName, Duration::ZERO, Arc::default());
        let text = "He needs a free parking space near the door.";
        type_lines(h, &[text]);
        answered(h).unwrap();
        assert_eq!(*LETTER.lock().unwrap(), text);
    }

    #[test]
    fn text_after_a_key_goes_where_the_key_moved_the_focus() {
        let [first, second] = [(); 2].map(|()| editor(w!("EDIT"), Duration::ZERO, Arc::default()));
        let (mut t, mut focus) = (Typist::default(), None);
        let asked = std::cell::Cell::new(0);
        for m in background::messages(&[PlannedEvent::Unicode { text: "a\tb".into() }]).unwrap() {
            let mut window = || {
                asked.set(asked.get() + 1);
                Ok(if asked.get() == 1 { first } else { second })
            };
            type_one(&mut t, &m, &mut focus, &mut window, &|| Ok(())).unwrap();
        }
        assert_eq!((arrived(first, 2), arrived(second, 1)), ("a\t".into(), "b".into()));
    }

    #[test]
    fn a_stop_ends_the_text_at_the_next_letter() {
        let h = editor(w!("EDIT"), Duration::ZERO, Arc::default());
        let (mut t, mut focus) = (Typist::default(), None);
        let got = background::messages(&[PlannedEvent::Unicode { text: "abcd".into() }])
            .unwrap()
            .iter()
            .enumerate()
            .try_for_each(|(i, m)| {
                let go_on = || if i < 2 { Ok(()) } else { Err("interrupted".to_string()) };
                type_one(&mut t, m, &mut focus, &mut || Ok(h), &go_on)
            });
        assert_eq!(got, Err("interrupted".into()));
        assert_eq!(arrived(h, 2), "ab");
    }
}
