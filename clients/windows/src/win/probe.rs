//! Process identity (OpenProcess plus GetProcessTimes) and the top-level
//! window list (EnumWindows, visible, not cloaked). The decisions are in
//! [`crate::winlist`]; this only reads the raw values.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;

use freefall_client_core::privacy::{ProcessProbe, TargetBinding, WindowInfo};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, RECT, WAIT_TIMEOUT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
    WTSSessionInfoEx,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetClassNameW, GetForegroundWindow,
    GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};
use windows::core::{BOOL, PWSTR};

use crate::winlist::{self, RawWindow};

struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenProcess and is closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open(pid: u32) -> Option<Process> {
    if pid == 0 {
        return None;
    }
    // SAFETY: query access plus SYNCHRONIZE (to tell a live process from an
    // exited one); the handle is owned by Process.
    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) }
        .ok()
        .map(Process)
}

/// The creation time of a running process (FILETIME ticks), None when the
/// pid is gone, has exited, or cannot be opened.
pub fn start_time(pid: u32) -> Option<u64> {
    let p = open(pid)?;
    // A process object outlives its process while anyone holds a handle.
    // Signalled means exited. (GetProcessTimes' exit time is undefined while
    // the process runs, so it cannot answer this.)
    // SAFETY: a zero timeout wait on a handle we own.
    if unsafe { WaitForSingleObject(p.0, 0) } != WAIT_TIMEOUT {
        return None;
    }
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: four valid out pointers for the duration of the call.
    unsafe { GetProcessTimes(p.0, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
    let t = winlist::filetime(created.dwLowDateTime, created.dwHighDateTime);
    (t != 0).then_some(t)
}

/// [`start_time`] remembered per pid for one read (a tree has thousands of
/// nodes from a handful of processes).
pub fn memo_start_time() -> impl Fn(u32) -> Option<u64> {
    let seen = std::cell::RefCell::new(std::collections::HashMap::new());
    move |pid| *seen.borrow_mut().entry(pid).or_insert_with(|| start_time(pid))
}

/// Full image path of a process (for `--private NAME`).
pub fn image_path(pid: u32) -> Option<String> {
    let p = open(pid)?;
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: buf holds len u16s; len is updated to the written length.
    unsafe { QueryFullProcessImageNameW(p.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

pub fn hwnd(raw: isize) -> HWND {
    HWND(raw as *mut c_void)
}

pub fn pid_of(h: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: valid out pointer; an invalid hwnd yields pid 0.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

unsafe extern "system" fn collect(h: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the &mut Vec<HWND> passed to EnumWindows or
    // EnumChildWindows below, alive for the call.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
    out.push(h);
    BOOL(1)
}

/// Every top-level window, topmost first.
pub fn raw_windows() -> Vec<RawWindow> {
    let mut hwnds: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `hwnds`, which outlives the call.
    if unsafe { EnumWindows(Some(collect), LPARAM(&mut hwnds as *mut Vec<HWND> as isize)) }.is_err() {
        return Vec::new();
    }
    hwnds.into_iter().map(raw_window).collect()
}

pub fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: buf is a valid out buffer; a stale handle yields 0 characters.
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// The titles of the app's windows that are not the one in front, from its
/// windows topmost first (`winlist::other_windows`)
/// and where they are; `region` is what the picture shows.
pub fn other_windows(hwnds: &[(isize, [f64; 4])], region: [f64; 4]) -> Vec<(isize, String)> {
    let windows: Vec<winlist::AppWindow> = hwnds
        .iter()
        // SAFETY: read-only queries on a window handle; a stale handle fails harmlessly.
        .map(|&(h, rect)| unsafe {
            winlist::AppWindow {
                hwnd: h,
                owner: GetWindow(hwnd(h), GW_OWNER).map_or(0, |o| o.0 as isize),
                title: title(h),
                always_on_top: GetWindowLongPtrW(hwnd(h), GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0,
                rect,
            }
        })
        .collect();
    // SAFETY: no arguments; null when no window is in front.
    let others = winlist::other_windows(&windows, unsafe { GetForegroundWindow() }.0 as isize, region);
    others.into_iter().map(|h| (h, title(h))).collect()
}

/// A window's title: for the element table, and for the windows `--private
/// NAME` considered when none matched.
pub fn title(raw: isize) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: buf is a valid out buffer; a stale handle yields 0 characters.
    let n = unsafe { GetWindowTextW(hwnd(raw), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Every window inside a window.
pub fn children(h: HWND) -> Vec<HWND> {
    let mut children: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `children`, which outlives the call.
    let _ = unsafe { EnumChildWindows(Some(h), Some(collect), LPARAM(&mut children as *mut Vec<HWND> as isize)) };
    children
}

/// A classic edit box that can be seen and typed into, no password box.
pub fn is_edit(h: HWND) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows::Win32::UI::WindowsAndMessaging::GWL_STYLE;
    let class = class_name(h).to_ascii_lowercase();
    if class != "edit" && !class.starts_with("windowsforms10.edit.") {
        return false;
    }
    const PASSWORD_OR_READONLY: u32 = 0x0020 | 0x0800;
    // SAFETY: read-only queries on a window handle; a stale handle fails harmlessly.
    unsafe {
        let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        style & PASSWORD_OR_READONLY == 0 && IsWindowVisible(h).as_bool() && IsWindowEnabled(h).as_bool()
    }
}

/// The style bits of a window, such as ES_MULTILINE of an edit box.
pub fn style(h: HWND) -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::GWL_STYLE;
    // SAFETY: a read-only query on a window handle; a stale handle gives 0.
    unsafe { GetWindowLongPtrW(h, GWL_STYLE) as u32 }
}

/// Where a window is on the screen.
pub fn rect(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    // SAFETY: valid out pointer; a stale handle fails.
    unsafe { GetWindowRect(h, &mut r) }.is_ok().then_some(r)
}

/// A Store app frame's child windows as (class, pid, hwnd); empty for any
/// other window (only the frame is ever re-attributed, see winlist::owner).
fn hosted(h: HWND, class: &str) -> Vec<(String, u32, isize)> {
    if class != winlist::FRAME_HOST_CLASS {
        return Vec::new();
    }
    children(h)
        .into_iter()
        .map(|c| (class_name(c), pid_of(c), c.0 as isize))
        .collect()
}

/// A window of a web page an app shows (WebView2): the control that holds it,
/// or one of the windows Chromium puts inside.
pub fn is_page_window(h: isize) -> bool {
    class_name(hwnd(h)).starts_with("Chrome_")
}

/// The app shows a web page in this window: Chrome_WidgetWin_0 is WebView2's
/// window in the app itself. A browser's own windows have other names.
pub fn shows_page(h: HWND) -> bool {
    let mut children: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `children`, which outlives the call.
    let _ = unsafe { EnumChildWindows(Some(h), Some(collect), LPARAM(&mut children as *mut Vec<HWND> as isize)) };
    children
        .into_iter()
        // SAFETY: a plain query; false for a stale handle.
        .any(|c| class_name(c) == "Chrome_WidgetWin_0" && unsafe { IsWindowVisible(c) }.as_bool())
}

/// [`winlist::opener`] of a top-level window.
fn opener(h: HWND, pid: u32) -> u32 {
    let mut chain = Vec::new();
    let mut at = h;
    // SAFETY: plain queries; a stale handle has no owner.
    while let Ok(next) = unsafe { GetWindow(at, GW_OWNER) }
        && !next.is_invalid()
        && chain.len() < 16
    {
        chain.push(pid_of(next));
        at = next;
    }
    winlist::opener(pid, &chain, &image_path)
}

/// The window, or the control in it, is `pid`'s own or in a window that
/// another process of the same program opened for it.
pub fn belongs_to(h: HWND, pid: u32) -> bool {
    let own = pid_of(h);
    // SAFETY: a plain query; a stale handle gives null.
    let top = unsafe { GetAncestor(h, GA_ROOT) };
    let opener = if pid_of(top) == own { opener(top, own) } else { 0 };
    pid != 0 && pid == if opener != 0 { opener } else { own }
}

/// The app process a top-level window belongs to, and the window UI
/// Automation starts from (a Store app's CoreWindow, else the window).
pub fn owner_of(h: HWND) -> (u32, isize) {
    let class = class_name(h);
    let pid = pid_of(h);
    let raw = RawWindow {
        hwnd: h.0 as isize,
        pid,
        hosted: hosted(h, &class),
        frame_host: frame_host(pid, &class),
        class,
        opener: opener(h, pid),
        ..Default::default()
    };
    winlist::owner(&raw)
}

/// The window's process is ApplicationFrameHost.exe; only asked for windows
/// of the Store frame class (an image path read per frame, not per window).
fn frame_host(pid: u32, class: &str) -> bool {
    class == winlist::FRAME_HOST_CLASS && image_path(pid).is_some_and(|p| winlist::is_frame_host_image(&p))
}

fn raw_window(h: HWND) -> RawWindow {
    // SAFETY: read-only queries on a window handle; a stale handle fails harmlessly.
    unsafe {
        let mut cloaked = 0u32;
        let cloaked =
            DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4).is_ok() && cloaked != 0;
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(h, &mut r);
        }
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let class = class_name(h);
        let pid = pid_of(h);
        RawWindow {
            hwnd: h.0 as isize,
            pid,
            hosted: hosted(h, &class),
            frame_host: frame_host(pid, &class),
            class,
            opener: opener(h, pid),
            visible: IsWindowVisible(h).as_bool(),
            cloaked,
            iconic: IsIconic(h).as_bool(),
            tool: ex & WS_EX_TOOLWINDOW.0 != 0 && ex & WS_EX_APPWINDOW.0 == 0,
            bounds: [r.left, r.top, r.right, r.bottom],
        }
    }
}

/// Visible top-level windows with their app instance, topmost first.
pub fn windows() -> Vec<(isize, WindowInfo)> {
    winlist::window_infos(&raw_windows(), &start_time)
}

/// Whether this process's own Windows session is locked. No answer: no.
pub fn locked() -> bool {
    let mut buf = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: two out-parameters. The answer is read only when it is a whole
    // level 1 answer, and freed after that.
    unsafe {
        if WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buf, &mut len).is_err() {
            return false;
        }
        let info = buf.0 as *const WTSINFOEXW;
        let locked = len as usize >= size_of::<WTSINFOEXW>()
            && (*info).Level == 1
            && (*info).Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK;
        WTSFreeMemory(buf.0 as *mut c_void);
        locked
    }
}

/// The real process probe for the frame guard. It holds on to each process it
/// found running: how one ended can only be read through a handle from before.
#[derive(Default)]
pub struct WinProbe {
    seen: RefCell<HashMap<u32, (u64, Process)>>,
}

impl ProcessProbe for WinProbe {
    fn start_time(&self, pid: u32) -> Option<u64> {
        let started = start_time(pid)?;
        let mut seen = self.seen.borrow_mut();
        if seen.get(&pid).is_none_or(|(at, _)| *at != started)
            && let Some(process) = open(pid)
        {
            seen.insert(pid, (started, process));
        }
        Some(started)
    }

    fn crashed(&self, target: TargetBinding) -> bool {
        let seen = self.seen.borrow();
        let Some((_, process)) = seen.get(&target.pid).filter(|(at, _)| *at == target.start_time) else {
            return false;
        };
        let mut code = 0;
        // SAFETY: a handle of our own and a valid out pointer. A process that
        // still runs has the code 259, which is no crash.
        unsafe { GetExitCodeProcess(process.0, &mut code) }.is_ok() && winlist::is_crash(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_a_process_ended_is_known_once_it_was_seen_running() {
        use std::io::Write;
        for (code, crashed) in [("0", false), ("1", false), ("-1073741819", true)] {
            let mut child = std::process::Command::new("cmd")
                .args(["/D", "/Q"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let probe = WinProbe::default();
            let pid = child.id();
            let target = TargetBinding {
                pid,
                start_time: probe.start_time(pid).unwrap(),
            };
            assert!(!probe.crashed(target), "it still runs");
            writeln!(child.stdin.take().unwrap(), "exit {code}").unwrap();
            child.wait().unwrap();
            assert_eq!(probe.start_time(pid), None);
            assert_eq!(probe.crashed(target), crashed, "{code}");
            let other = TargetBinding {
                start_time: target.start_time + 1,
                ..target
            };
            assert!(!probe.crashed(other), "another process with the same number");
            assert!(!WinProbe::default().crashed(target), "never seen running");
        }
    }

    #[test]
    fn a_live_process_has_a_stable_start_time_and_an_exited_one_has_none() {
        let me = std::process::id();
        let t = start_time(me).expect("own start time");
        assert_eq!(start_time(me), Some(t), "the same instance answers the same time");
        assert!(image_path(me).unwrap().to_ascii_lowercase().ends_with(".exe"));

        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        // `child` still holds its handle, so the pid cannot be reused yet:
        // the exited process must answer None anyway. (From public #75.)
        assert_eq!(start_time(pid), None);
        assert_eq!(start_time(0), None);
    }

    #[test]
    fn an_ordinary_window_is_its_own_owner() {
        for w in raw_windows()
            .into_iter()
            .filter(|w| w.class != winlist::FRAME_HOST_CLASS && w.opener == 0)
            .take(20)
        {
            assert_eq!(owner_of(hwnd(w.hwnd)), (w.pid, w.hwnd));
        }
    }
}
