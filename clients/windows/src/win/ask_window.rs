//! The tray's question window (what it says and when it answers by itself is
//! in `crate::question`). It lies in front of everything and never takes the
//! keyboard by itself: whoever types keeps typing where they were.
//!
//! The tray's window procedure gets its messages: `ID_YES`, `ID_NO` and Esc
//! (IDCANCEL) as WM_COMMAND, the close button as WM_CLOSE and `TIMER`.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    DEFAULT_GUI_FONT, GetDC, GetMonitorInfoW, GetStockObject, GetTextMetricsW, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint, MonitorFromWindow, PtInRect, ReleaseDC, SelectObject,
    TEXTMETRICW,
};
use windows::Win32::System::Power::{POWERBROADCAST_SETTING, RegisterPowerSettingNotification};
use windows::Win32::UI::Controls::ShowScrollBar;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows::Win32::UI::Shell::{QUNS_NOT_PRESENT, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{GUID, PCWSTR, w};

use crate::question::{Question, Sight, TICK};

pub const ID_YES: usize = 301;
pub const ID_NO: usize = 302;
const ID_HEAD: usize = 303;
const ID_TEXT: usize = 304;
/// The timer that runs while a question is open.
pub const TIMER: usize = 3;

const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0);
const EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0);
/// Edit control messages (winuser.h), as in the tray.
const EM_GETLINECOUNT: u32 = 0x00BA;

/// GUID_SESSION_DISPLAY_STATUS (winnt.h): the display is off, on or dimmed.
const DISPLAY_STATUS: GUID = GUID::from_u128(0x2b84c20e_ad23_4ddf_93db_05ffbd7efca5);
/// Windows said that the display is off. It asleep is not a locked PC.
static DISPLAY_OFF: AtomicBool = AtomicBool::new(false);

const WIDTH: i32 = 440;
const EDGE: i32 = 12;
const HEAD: i32 = 32;
const BUTTON: (i32, i32) = (104, 28);
/// Where the text starts, and what lies under it.
const ABOVE: i32 = EDGE + HEAD + 6;
const BELOW: i32 = 10 + BUTTON.1 + EDGE;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn item(window: HWND, id: usize) -> HWND {
    unsafe { GetDlgItem(Some(window), id as i32) }.unwrap_or_default()
}

/// Only what is new: a label set again flickers.
fn set_text(control: HWND, text: &str) {
    let text = wide(text);
    let mut now = vec![0u16; text.len() + 1];
    unsafe {
        let n = GetWindowTextW(control, &mut now) as usize;
        if now[..n] != text[..text.len() - 1] {
            let _ = SetWindowTextW(control, PCWSTR(text.as_ptr()));
        }
    }
}

/// The window, hidden. `class` has the tray's window procedure.
pub fn create(class: PCWSTR) -> windows::core::Result<HWND> {
    unsafe {
        let title = w!("Freefall asks");
        let window = CreateWindowExW(EX_STYLE, class, title, STYLE, 0, 0, WIDTH, 200, None, None, None, None)?;
        let text = WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32) | WS_BORDER | WS_VSCROLL;
        let button = |style: i32| WINDOW_STYLE(style as u32) | WS_TABSTOP;
        let width = WIDTH - 2 * EDGE;
        for (class, style, id, w, h) in [
            (w!("STATIC"), WINDOW_STYLE(0), ID_HEAD, width, HEAD),
            (w!("EDIT"), text, ID_TEXT, width, 60),
            (w!("BUTTON"), button(BS_PUSHBUTTON), ID_YES, BUTTON.0, BUTTON.1),
            // Enter alone is a no.
            (w!("BUTTON"), button(BS_DEFPUSHBUTTON), ID_NO, BUTTON.0, BUTTON.1),
        ] {
            let control = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                w!(""),
                WS_CHILD | WS_VISIBLE | style,
                EDGE,
                EDGE,
                w,
                h,
                Some(window),
                Some(HMENU(id as *mut c_void)),
                None,
                None,
            )?;
            let font = GetStockObject(DEFAULT_GUI_FONT);
            SendMessageW(control, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        }
        // `power` hears it at once and at every change.
        let _ = RegisterPowerSettingNotification(HANDLE(window.0), &DISPLAY_STATUS, DEVICE_NOTIFY_WINDOW_HANDLE);
        Ok(window)
    }
}

/// A WM_POWERBROADCAST.
pub fn power(wp: WPARAM, lp: LPARAM) {
    if wp.0 as u32 != PBT_POWERSETTINGCHANGE || lp.0 == 0 {
        return;
    }
    // SAFETY: for this message `lp` is the setting, for as long as it is handled.
    let setting = unsafe { &*(lp.0 as *const POWERBROADCAST_SETTING) };
    if setting.PowerSetting == DISPLAY_STATUS {
        DISPLAY_OFF.store(setting.Data[0] == 0, Ordering::Relaxed);
    }
}

fn line_height(control: HWND) -> i32 {
    unsafe {
        let dc = GetDC(Some(control));
        let before = SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
        let mut metrics = TEXTMETRICW::default();
        let known = GetTextMetricsW(dc, &mut metrics).as_bool();
        SelectObject(dc, before);
        ReleaseDC(Some(control), dc);
        if known { metrics.tmHeight } else { 24 }
    }
}

fn move_to(control: HWND, x: i32, y: i32, size: (i32, i32)) {
    unsafe {
        let _ = MoveWindow(control, x, y, size.0, size.1, true);
    }
}

/// Show `question` on the screen the person works on, large enough for all of
/// its text, in the bottom right corner, or the top one when the pointer is
/// there: it must not lie under a click that is on its way.
pub fn show(window: HWND, question: &Question) {
    let text = item(window, ID_TEXT);
    set_text(text, &question.text);
    refresh(window, question);
    unsafe {
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(
            MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        );
        let area = monitor.rcWork;
        let lines = SendMessageW(text, EM_GETLINECOUNT, None, None).0 as i32;
        let most = area.bottom - area.top - 100 - ABOVE - BELOW;
        let needed = lines * line_height(text) + 10;
        let height = needed.min(most).max(40);
        let _ = ShowScrollBar(text, SB_VERT, needed > height);
        move_to(text, EDGE, ABOVE, (WIDTH - 2 * EDGE, height));
        let buttons = ABOVE + height + 10;
        let no = WIDTH - EDGE - BUTTON.0;
        move_to(item(window, ID_NO), no, buttons, BUTTON);
        move_to(item(window, ID_YES), no - 8 - BUTTON.0, buttons, BUTTON);
        let mut size = RECT {
            right: WIDTH,
            bottom: ABOVE + height + BELOW,
            ..Default::default()
        };
        let _ = AdjustWindowRectEx(&mut size, STYLE, false, EX_STYLE);
        let (w, h) = (size.right - size.left, size.bottom - size.top);
        let mut place = RECT {
            left: area.right - EDGE - w,
            top: area.bottom - EDGE - h,
            right: area.right - EDGE,
            bottom: area.bottom - EDGE,
        };
        let mut pointer = POINT::default();
        if GetCursorPos(&mut pointer).is_ok() && PtInRect(&place, pointer).as_bool() {
            place.top = area.top + EDGE;
        }
        let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
        let _ = SetWindowPos(window, Some(HWND_TOPMOST), place.left, place.top, w, h, flags);
        SetTimer(Some(window), TIMER, TICK.as_millis() as u32, None);
    }
}

/// The words and buttons as they are now.
pub fn refresh(window: HWND, question: &Question) {
    let (head, yes, no) = question.words();
    set_text(item(window, ID_HEAD), &head);
    set_text(item(window, ID_YES), yes);
    set_text(item(window, ID_NO), no);
    let button = item(window, ID_YES);
    unsafe {
        if IsWindowEnabled(button).as_bool() != question.yes_works() {
            let _ = EnableWindow(button, question.yes_works());
        }
    }
}

/// The person asked for it in the icon's menu: with the keyboard, on No.
pub fn bring(window: HWND) {
    unsafe {
        let _ = SetForegroundWindow(window);
        let _ = SetFocus(Some(item(window, ID_NO)));
    }
}

pub fn hide(window: HWND) {
    unsafe {
        let _ = KillTimer(Some(window), TIMER);
        let _ = ShowWindow(window, SW_HIDE);
    }
}

/// Whether the person has the window in front of them, looked at in 25 places
/// all over it. What cannot be told counts as not seen.
pub fn sight(window: HWND) -> Sight {
    unsafe {
        let (mut at, mut pointer) = (RECT::default(), POINT::default());
        if GetWindowRect(window, &mut at).is_err() || GetCursorPos(&mut pointer).is_err() {
            return Sight {
                seen: false,
                touched: false,
            };
        }
        let ours = |x: i32, y: i32| {
            let p = POINT { x, y };
            !MonitorFromPoint(p, MONITOR_DEFAULTTONULL).is_invalid()
                && GetAncestor(WindowFromPoint(p), GA_ROOT) == window
        };
        // Not right at the edge: the corners are round.
        let along = |from: i32, to: i32| (0..5).map(move |n| from + 10 + (to - from - 20) * n / 4);
        let mut cloaked = 1u32;
        let size = size_of::<u32>() as u32;
        let known = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size).is_ok();
        // Locked, a screen saver, another user, or a game that has the whole screen.
        let away = SHQueryUserNotificationState().map_or(true, |state| {
            state == QUNS_NOT_PRESENT || state == QUNS_RUNNING_D3D_FULL_SCREEN
        });
        Sight {
            seen: IsWindowVisible(window).as_bool()
                && known
                && cloaked == 0
                && !away
                && !DISPLAY_OFF.load(Ordering::Relaxed)
                && along(at.top, at.bottom).all(|y| along(at.left, at.right).all(|x| ours(x, y))),
            touched: PtInRect(&at, pointer).as_bool() || GetForegroundWindow() == window,
        }
    }
}
