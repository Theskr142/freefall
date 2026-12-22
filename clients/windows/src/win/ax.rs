//! UI Automation on the bound target only: ElementFromHandleBuildCache on each
//! of the target's top-level windows with one cache request (control view,
//! subtree), then `uia::to_ax`. Field values are read afterwards for plain
//! text fields only; a password field, and anything under one, is never read.
//! What is scrolled or collapsed out of view is not kept (`uia::read_subtree`).
//!
//! A Store app is read from its CoreWindow (winlist::owner), never from the
//! frame host that draws every Store app.
//!
//! Acting never touches the pointer: InvokePattern, TogglePattern,
//! SelectionItemPattern, ExpandCollapsePattern, ValuePattern.SetValue and
//! SetFocus on the element the session picked from the table, and as the last
//! press choice LegacyIAccessible DoDefaultAction (classic Win32 controls with
//! none of those patterns). One action is chosen in `uia::plan_act`; never a
//! password field.

use freefall_client_core::backend::{Accessibility, AxAction, NOT_RESPONDING};
use freefall_client_core::privacy::{AxNode, TargetBinding};
use freefall_client_core::protocol::AxElement;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Ole::{SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetUBound, SafeArrayUnaccessData};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, ExpandCollapseState_Expanded, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest,
    IUIAutomationElement, IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationLegacyIAccessiblePattern, IUIAutomationRangeValuePattern, IUIAutomationScrollPattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker, IUIAutomationValuePattern,
    TreeScope_Children, TreeScope_Descendants, TreeScope_Subtree, UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId, UIA_E_TIMEOUT,
    UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_ExpandCollapsePatternId, UIA_HelpTextPropertyId,
    UIA_InvokePatternId, UIA_IsDialogPropertyId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId, UIA_LegacyIAccessiblePatternId, UIA_NamePropertyId, UIA_NativeWindowHandlePropertyId,
    UIA_PROPERTY_ID, UIA_ProcessIdPropertyId, UIA_RangeValuePatternId, UIA_ScrollPatternId, UIA_SelectionItemPatternId,
    UIA_TogglePatternId, UIA_ValuePatternId, UIA_WindowIsModalPropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GW_OWNER, GetAncestor, GetMenu, GetWindow, GetWindowThreadProcessId,
};
use windows::core::{BSTR, Interface};

use super::probe;
use crate::surface::{self, Axis, Gesture};
use crate::uia::{self, Patterns, UiaAct, UiaElement, property};
use crate::winlist;

// The pure module's ids are the SDK's: checked when this compiles for Windows.
const _: () = {
    use windows::Win32::UI::Accessibility::{UIA_SelectionItemIsSelectedPropertyId, UIA_ToggleToggleStatePropertyId};
    assert!(UIA_ToggleToggleStatePropertyId.0 == property::TOGGLE_STATE);
    assert!(UIA_SelectionItemIsSelectedPropertyId.0 == property::IS_SELECTED);
    assert!(UIA_BoundingRectanglePropertyId.0 == property::BOUNDING_RECTANGLE);
    assert!(UIA_ProcessIdPropertyId.0 == property::PROCESS_ID);
    assert!(UIA_ControlTypePropertyId.0 == property::CONTROL_TYPE);
    assert!(UIA_NamePropertyId.0 == property::NAME);
    assert!(UIA_IsEnabledPropertyId.0 == property::IS_ENABLED);
    assert!(UIA_AutomationIdPropertyId.0 == property::AUTOMATION_ID);
    assert!(UIA_HelpTextPropertyId.0 == property::HELP_TEXT);
    assert!(UIA_IsPasswordPropertyId.0 == property::IS_PASSWORD);
    assert!(UIA_IsOffscreenPropertyId.0 == property::IS_OFFSCREEN);
    assert!(UIA_ClassNamePropertyId.0 == property::CLASS_NAME);
    assert!(UIA_WindowIsModalPropertyId.0 == property::WINDOW_IS_MODAL);
    assert!(UIA_IsDialogPropertyId.0 == property::IS_DIALOG);
    assert!(UIA_NativeWindowHandlePropertyId.0 == property::NATIVE_WINDOW_HANDLE);
};

/// How far around its chosen entry a closed drop-down is looked for.
const CLOSED_LIST_DEPTH: usize = 4;

/// How long a press waits for a slow click; the brain gives a command 30 s.
const CLICK_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Presses a Windows Forms button with a posted click; None for anything else.
/// Such a button answers UI Automation only when its click code is over. If that
/// shows a dialog, the call waits for the dialog to close and UI Automation reads
/// nothing of the app until then. The same click as a message leaves both free.
/// A button that is off, or behind the dialog of its own window, is left to UI
/// Automation, which refuses it; the message would press it.
/// An error that says "click sent" must not lead to a second press: the brain
/// stops the task at it.
fn click_forms_button(live: &IUIAutomationElement) -> Option<Result<(), String>> {
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows::Win32::UI::WindowsAndMessaging::{
        BM_CLICK, GetClassNameW, IsWindow, PostMessageW, SMTO_NORMAL, SendMessageTimeoutW, WM_NULL,
    };
    // SAFETY: a property read on a live element, a class name into our buffer,
    // and messages without pointers to the element's own window.
    unsafe {
        let hwnd = live.CurrentNativeWindowHandle().ok().filter(|h| !h.is_invalid())?;
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n]).to_ascii_lowercase();
        let on = IsWindowEnabled(hwnd).as_bool() && IsWindowEnabled(GetAncestor(hwnd, GA_ROOT)).as_bool();
        if !class.starts_with("windowsforms10.button.") || !on {
            return None;
        }
        if let Err(e) = PostMessageW(Some(hwnd), BM_CLICK, WPARAM(0), LPARAM(0)) {
            return Some(Err(err("act")(e)));
        }
        // Until the app answers again, so the next picture shows what a slow
        // click did; an open dialog answers at once. Twice, because an app that
        // was busy answers the first before it gets to the click. No answer from
        // a button that is gone is fine: the click closed its window.
        let end = Instant::now() + CLICK_WAIT;
        for _ in 0..2 {
            std::thread::sleep(Duration::from_millis(30));
            let left = end.saturating_duration_since(Instant::now()).as_millis() as u32;
            if SendMessageTimeoutW(hwnd, WM_NULL, WPARAM(0), LPARAM(0), SMTO_NORMAL, left.max(1), None).0 == 0 {
                if IsWindow(Some(hwnd)).as_bool() {
                    let s = CLICK_WAIT.as_secs();
                    return Some(Err(format!(
                        "click sent, effect unknown: the app has not answered for {s} seconds"
                    )));
                }
                break;
            }
        }
        Some(Ok(()))
    }
}

/// The thread that answers for a window.
fn thread(hwnd: isize) -> u32 {
    // SAFETY: a window handle; one that is gone gives 0.
    unsafe { GetWindowThreadProcessId(probe::hwnd(hwnd), None) }
}

fn timed_out(e: &windows::core::Error) -> bool {
    e.code().0 as u32 == UIA_E_TIMEOUT
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("uia: {what}: {e}")
}

/// A cached element of the target, as `uia::read_subtree` walks it.
struct CachedElement(IUIAutomationElement);

impl uia::Cached for CachedElement {
    fn is_offscreen(&self) -> Option<bool> {
        // SAFETY: a cached read on an element from this thread's UIA client.
        unsafe { self.0.CachedIsOffscreen() }.ok().map(|b| b.as_bool())
    }

    fn is_password(&self) -> bool {
        // SAFETY: as above.
        unsafe { self.0.CachedIsPassword() }
            .map(|b| b.as_bool())
            .unwrap_or(true) // unknown: treat as secret
    }

    fn is_dialog(&self) -> bool {
        // SAFETY: as above; cached reads only, as `read` does for UiaElement.
        unsafe {
            uia::dialog_like(
                self.0.CachedControlType().map(|c| c.0).unwrap_or(0),
                &self.0.CachedClassName().map(|s| s.to_string()).unwrap_or_default(),
                cached_bool(&self.0, property::IS_DIALOG),
                cached_bool(&self.0, property::WINDOW_IS_MODAL),
            )
        }
    }

    fn rect(&self) -> [i64; 4] {
        // SAFETY: as above.
        let r = unsafe { self.0.CachedBoundingRectangle() }.unwrap_or_default();
        [
            r.left as i64,
            r.top as i64,
            (r.right - r.left) as i64,
            (r.bottom - r.top) as i64,
        ]
    }

    fn children(&self) -> impl Iterator<Item = Self> {
        // SAFETY: as above; the list is the element's cached children.
        let list = unsafe { self.0.GetCachedChildren() }.ok();
        let n = list.as_ref().and_then(|l| unsafe { l.Length() }.ok()).unwrap_or(0);
        (0..n).filter_map(move |i| unsafe { list.as_ref()?.GetElement(i) }.ok().map(CachedElement))
    }
}

/// A cached boolean property; false when it is not cached, not supported or
/// not a boolean.
unsafe fn cached_bool(e: &IUIAutomationElement, id: i32) -> bool {
    // SAFETY: a cached read on an element from this thread's UIA client.
    unsafe { e.GetCachedPropertyValue(UIA_PROPERTY_ID(id)) }
        .ok()
        .and_then(|v| bool::try_from(&v).ok())
        .unwrap_or(false)
}

/// The window of a classic slider. UI Automation offers it as a text value that
/// says it worked and moves nothing.
unsafe fn trackbar(e: &IUIAutomationElement) -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    // SAFETY: a property read on a live element and a class name into our buffer.
    unsafe {
        let hwnd = e.CurrentNativeWindowHandle().ok().filter(|h| !h.is_invalid())?;
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n]).to_ascii_lowercase();
        class.contains("msctls_trackbar32").then_some(hwnd)
    }
}

/// Moves a classic slider and tells its program, as a drag does.
unsafe fn set_trackbar(hwnd: HWND, to: f64) -> Result<(), String> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetParent, GetWindowLongW, GetWindowThreadProcessId, PostMessageW, SMTO_ABORTIFHUNG,
        SendMessageTimeoutW, WM_HSCROLL, WM_USER, WM_VSCROLL,
    };
    const TBM_GETPOS: u32 = WM_USER;
    const TBM_GETRANGEMIN: u32 = WM_USER + 1;
    const TBM_GETRANGEMAX: u32 = WM_USER + 2;
    const TBM_SETPOS: u32 = WM_USER + 5;
    const TBS_VERT: i32 = 2;
    const TB_THUMBPOSITION: usize = 4;
    const TB_ENDSCROLL: usize = 8;
    // SAFETY: messages without pointers, to the slider's own window and its parent.
    unsafe {
        let send = |message: u32, w: usize, l: isize| {
            let mut out = 0usize;
            let done = SendMessageTimeoutW(
                hwnd,
                message,
                WPARAM(w),
                LPARAM(l),
                SMTO_ABORTIFHUNG,
                2000,
                Some(&mut out),
            );
            if done.0 == 0 {
                return Err("bad_command: the slider does not answer".to_string());
            }
            Ok(out as i32)
        };
        let (low, high) = (send(TBM_GETRANGEMIN, 0, 0)?, send(TBM_GETRANGEMAX, 0, 0)?);
        if !(f64::from(low)..=f64::from(high)).contains(&to) {
            return Err(format!("value_refused: this slider goes from {low} to {high}"));
        }
        send(TBM_SETPOS, 1, to.round() as isize)?;
        let at = send(TBM_GETPOS, 0, 0)?;
        if f64::from(at) != to.round() {
            return Err("value_refused: the value did not change".into());
        }
        let vertical = GetWindowLongW(hwnd, GWL_STYLE) & TBS_VERT != 0;
        let scroll = if vertical { WM_VSCROLL } else { WM_HSCROLL };
        let owner = |w| {
            let mut pid = 0;
            GetWindowThreadProcessId(w, Some(&mut pid));
            pid
        };
        // Posted: what the program does about it may take a while.
        if let Ok(parent) = GetParent(hwnd)
            && owner(parent) == owner(hwnd)
        {
            for word in [TB_THUMBPOSITION | (at as usize & 0xffff) << 16, TB_ENDSCROLL] {
                let _ = PostMessageW(Some(parent), scroll, WPARAM(word), LPARAM(hwnd.0 as isize));
            }
        }
        Ok(())
    }
}

/// Sets a slider or number box, and says so when its value did not change.
unsafe fn set_range(e: &IUIAutomationElement, to: f64, slider: bool) -> Result<(), String> {
    // SAFETY: pattern calls on a live element of the bound target.
    unsafe {
        if let Some(hwnd) = trackbar(e) {
            return set_trackbar(hwnd, to);
        }
        let range = e
            .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)
            .map_err(err("act"))?;
        let value = || range.CurrentValue().map_err(err("act"));
        let (low, high) = (
            range.CurrentMinimum().map_err(err("act"))?,
            range.CurrentMaximum().map_err(err("act"))?,
        );
        // A number box need not have limits, and then says 0 for them.
        if slider && !(low..=high).contains(&to) {
            return Err(format!("value_refused: this slider goes from {low} to {high}"));
        }
        let before = value()?;
        // A number box as text, when it takes text: Firefox sets the number and
        // does not tell its page.
        let text = e
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok()
            .filter(|p| !slider && p.CurrentIsReadOnly().is_ok_and(|r| !r.as_bool()));
        match text {
            Some(p) => p.SetValue(&BSTR::from(to.to_string())),
            None => range.SetValue(to),
        }
        .map_err(err("act"))?;
        // Set all the same: an empty number box says 0 too.
        if before == to {
            return Ok(());
        }
        // A browser moves it a moment later.
        for _ in 0..20 {
            if value()? != before {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Err("value_refused: the value did not change".into())
    }
}

/// A cached property of a pattern; None when the element does not have it.
/// Without the flag Windows answers with a default, which reads as "off".
unsafe fn cached_state<T: for<'a> TryFrom<&'a windows::Win32::System::Variant::VARIANT>>(
    e: &IUIAutomationElement,
    id: i32,
) -> Option<T> {
    // SAFETY: a cached read on an element from this thread's UIA client.
    unsafe { e.GetCachedPropertyValueEx(UIA_PROPERTY_ID(id), true) }
        .ok()
        .and_then(|v| T::try_from(&v).ok())
}

/// The classic edit box behind a field, an editable drop-down or a number box.
unsafe fn edit_box(e: &IUIAutomationElement, target: TargetBinding) -> Option<HWND> {
    // SAFETY: property reads on a live element and plain window queries.
    unsafe {
        if let Some(at) = e.CurrentNativeWindowHandle().ok().filter(|h| !h.is_invalid()) {
            if probe::is_edit(at) {
                return Some(at);
            }
            // A drop-down or number box is a window around its one text box.
            let boxes: Vec<HWND> = probe::children(at).into_iter().filter(|h| probe::is_edit(*h)).collect();
            return (boxes.len() == 1).then(|| boxes[0]);
        }
        // File Explorer's rename box does not name its window: it is the one
        // in the same place.
        let r = e.CurrentBoundingRectangle().ok()?;
        let near = |a: i32, b: i32| (a - b).abs() <= 3;
        probe::raw_windows()
            .into_iter()
            .filter(|w| w.pid == target.pid && w.on_screen())
            .flat_map(|w| probe::children(probe::hwnd(w.hwnd)))
            .find(|h| {
                probe::is_edit(*h)
                    && probe::rect(*h).is_some_and(|b| {
                        near(b.left, r.left) && near(b.top, r.top) && near(b.right, r.right) && near(b.bottom, r.bottom)
                    })
            })
    }
}

/// Whether this field, which holds `text`, has one line ([`uia::has_one_line`]).
/// `field`: its classic edit box, when it has one.
unsafe fn one_line(e: &IUIAutomationElement, text: &str, field: Option<HWND>, control_type: i32) -> bool {
    // SAFETY: a property read on a live element.
    unsafe {
        let aria = e.CurrentAriaProperties().map(|a| a.to_string()).unwrap_or_default();
        uia::has_one_line(text, control_type, field.map(probe::style), &aria)
    }
}

/// The control that has the keyboard in the app of `h`, null for none.
fn keyboard_in(h: HWND) -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo};
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain queries; a stale handle has no thread.
    match unsafe { GetGUIThreadInfo(GetWindowThreadProcessId(h, None), &mut gui) } {
        Ok(()) => gui.hwndFocus,
        Err(_) => HWND::default(),
    }
}

/// The window of this box is in front, or one that belongs to it.
fn in_front(h: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOTOWNER, GetForegroundWindow};
    // SAFETY: plain queries; a stale handle gives null.
    unsafe { GetAncestor(GetForegroundWindow(), GA_ROOTOWNER) == GetAncestor(h, GA_ROOTOWNER) }
}

/// Moves the keyboard to another control of a window that is behind another
/// app: that app stays in front. Windows waits until the app is done with it,
/// and a box that is left may open a message box first. So this waits in a
/// thread of its own, two seconds at most: a new picture shows the message box.
fn move_keyboard(to: HWND) -> Result<(), String> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{
        MSG, PM_NOREMOVE, PeekMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NULL,
    };
    const WAIT_MS: u32 = 2000;
    // SAFETY: a message without data; a stale handle fails.
    if unsafe { SendMessageTimeoutW(to, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, WAIT_MS, None) }.0 == 0 {
        return Err(NOT_RESPONDING.into());
    }
    let (done, moved) = std::sync::mpsc::channel();
    let to = to.0 as isize;
    std::thread::spawn(move || {
        let to = probe::hwnd(to);
        // SAFETY: plain calls; the two threads share their input only in between.
        unsafe {
            // A thread has its own message queue after the first look at it.
            let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
            let (own, theirs) = (GetCurrentThreadId(), GetWindowThreadProcessId(to, None));
            if AttachThreadInput(own, theirs, true).as_bool() {
                let _ = SetFocus(Some(to));
                let _ = AttachThreadInput(own, theirs, false);
            }
        }
        let _ = done.send(());
    });
    let limit = std::time::Duration::from_millis(WAIT_MS.into());
    moved.recv_timeout(limit).map_err(|_| "stale_target".into())
}

/// The next key, often Return, goes to the control with the keyboard: give it
/// to the box that gets the text. An app that lost the front has it nowhere,
/// and the key goes to the box used last. One that opened behind another app
/// keeps it in a control all the same. While a dialog is open its app switches
/// the window behind it off, and a box there gets nothing: a new picture shows
/// the dialog.
unsafe fn give_keyboard(live: &IUIAutomationElement, field: HWND) -> Result<(), String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    // SAFETY: plain queries; a stale handle is off.
    if !unsafe { IsWindowEnabled(GetAncestor(field, GA_ROOT)) }.as_bool() {
        return Err("stale_target".into());
    }
    let (now, front) = (keyboard_in(field), in_front(field));
    // SAFETY: plain queries. Another window of the app: the person may be typing there.
    let same = unsafe { GetAncestor(now, GA_ROOT) == GetAncestor(field, GA_ROOT) };
    if now == field || !(front || same) {
        return Ok(());
    }
    if front {
        // SAFETY: a live element of the target.
        let _ = unsafe { live.SetFocus() };
    } else {
        move_keyboard(field)?;
    }
    for _ in 0..10 {
        if keyboard_in(field) == field {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Err("stale_target".into())
}

/// Puts a text into a classic edit box the way typing does. A text set through
/// UI Automation shows up, but some boxes do not tell their program: a drop-down
/// and a box with several lines. The program then goes on with the old text.
unsafe fn replace_text(hwnd: HWND, text: &str) -> Result<(), String> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{SMTO_NORMAL, SendMessageTimeoutW, WM_GETTEXT, WM_GETTEXTLENGTH};
    const EM_SETSEL: u32 = 0x00B1;
    const EM_REPLACESEL: u32 = 0x00C2;
    /// What the program does about the text may take a while; the brain gives a
    /// command 30 s.
    const WAIT_MS: u32 = 20_000;
    let send = |message, w: usize, l: isize| {
        let mut answer = 0;
        // SAFETY: Windows copies the text of these messages between the
        // programs; the buffers live until the call returns.
        let sent = unsafe {
            SendMessageTimeoutW(
                hwnd,
                message,
                WPARAM(w),
                LPARAM(l),
                SMTO_NORMAL,
                WAIT_MS,
                Some(&mut answer),
            )
        };
        (sent.0 != 0).then_some(answer)
    };
    let shown = || {
        let mut buf = vec![0u16; send(WM_GETTEXTLENGTH, 0, 0)? + 1];
        let n = send(WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize)?;
        Some(String::from_utf16_lossy(&buf[..n.min(buf.len())]))
    };
    let before = shown().ok_or(NOT_RESPONDING)?;
    // Added text goes in behind the old one, as typing does. Putting in all of it
    // again would cut a long text at the box's limit, and lose its end.
    let (from, to, new) = match text.strip_prefix(before.as_str()) {
        Some(new) => {
            let end = before.encode_utf16().count();
            (end, end as isize, new)
        }
        None => (0, -1, text),
    };
    let units: Vec<u16> = new.encode_utf16().chain([0]).collect();
    if send(EM_SETSEL, from, to).is_none() {
        return Err(NOT_RESPONDING.into());
    }
    if send(EM_REPLACESEL, 1, units.as_ptr() as isize).is_none() {
        return Err("text sent, effect unknown: the app has not answered for 20 seconds".into());
    }
    uia::took_text(&before, text, &shown().unwrap_or_else(|| text.into()))
}

pub struct WinAx {
    /// Background mode (#747): focus-stealing UIA actions are refused.
    background: bool,
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    /// Live elements of the last read, indexed by `UiaElement::handle`.
    store: Vec<IUIAutomationElement>,
    last: Vec<UiaElement>,
    /// The last tree left something out at MAX_NODES or MAX_DEPTH.
    cut: bool,
}

impl WinAx {
    pub fn new(background: bool) -> Result<WinAx, String> {
        // SAFETY: COM is initialized (MTA) by win::init.
        unsafe {
            // Gives up on a frozen app after 2 s, and on an action after 20 s.
            // The older CUIAutomation waits for minutes.
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).map_err(err("CUIAutomation8"))?;
            let cache = uia.CreateCacheRequest().map_err(err("cache request"))?;
            for id in property::CACHED {
                cache.AddProperty(UIA_PROPERTY_ID(id)).map_err(err("cache property"))?;
            }
            for id in property::DIALOG.into_iter().chain(property::STATE) {
                // An older system refuses IsDialog: the others still tell a dialog.
                let _ = cache.AddProperty(UIA_PROPERTY_ID(id));
            }
            cache.SetTreeScope(TreeScope_Subtree).map_err(err("tree scope"))?;
            cache
                .SetTreeFilter(&uia.ControlViewCondition().map_err(err("control view"))?)
                .map_err(err("tree filter"))?;
            Ok(WinAx {
                background,
                uia,
                cache,
                store: Vec::new(),
                last: Vec::new(),
                cut: false,
            })
        }
    }

    /// One cached element to the pure struct; its value read only when allowed.
    /// `top_window` is set for an element with a window of its own only: a dialog
    /// that UI Automation lists under its owner is one (`set_window` adds the rest).
    fn read(&mut self, e: &CachedElement, under_password: bool) -> UiaElement {
        let (is_password, rect) = (uia::Cached::is_password(e), uia::Cached::rect(e));
        let e = &e.0;
        // SAFETY: cached reads on an element from this thread's UIA client.
        unsafe {
            let control_type = e.CachedControlType().map(|c| c.0).unwrap_or(0); // unknown: "group", never listed as a control
            let window = e.CachedNativeWindowHandle().map(|h| h.0 as isize).unwrap_or(0);
            let top_window = match GetAncestor(probe::hwnd(window), GA_ROOT) {
                own if window != 0 && !own.is_invalid() => own.0 as isize,
                _ => 0,
            };
            let mut out = UiaElement {
                handle: self.store.len(),
                window,
                control_type,
                name: e.CachedName().map(|s| s.to_string()).unwrap_or_default(),
                automation_id: e.CachedAutomationId().map(|s| s.to_string()).unwrap_or_default(),
                help_text: e.CachedHelpText().map(|s| s.to_string()).unwrap_or_default(),
                is_enabled: e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(false),
                is_password,
                process_id: e.CachedProcessId().unwrap_or(0) as u32,
                top_window,
                class_name: e.CachedClassName().map(|s| s.to_string()).unwrap_or_default(),
                is_dialog: cached_bool(e, property::IS_DIALOG),
                is_modal: cached_bool(e, property::WINDOW_IS_MODAL),
                toggle: cached_state(e, property::TOGGLE_STATE),
                selected: cached_state(e, property::IS_SELECTED),
                // Screen rect for now; mapped to frame pixels by `tree`.
                rect,
                ..Default::default()
            };
            self.store.push(e.clone());
            if uia::reads_value(control_type, is_password, under_password)
                && let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                && let Ok(v) = p.CurrentValue()
            {
                out.value = Some(uia::clip_value(&v.to_string()));
            }
            out
        }
    }

    fn patterns(e: &IUIAutomationElement) -> Patterns {
        // SAFETY: pattern queries on a live element; failures mean "not supported".
        unsafe {
            Patterns {
                invoke: e
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .is_ok(),
                toggle: e
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .is_ok(),
                selection_item: e
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .is_ok(),
                expand_collapse: e
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .is_ok(),
                value: e
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .is_ok(),
                range: e
                    .GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)
                    .is_ok()
                    || trackbar(e).is_some(),
                default_action: e
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.CurrentDefaultAction())
                    .is_ok_and(|a| !a.is_empty()),
            }
        }
    }
}

/// Do one chosen action on a live element of the bound target. A press that
/// gets no answer may still happen: the error says so, and nobody presses twice.
/// `adds`: the text goes in beside what the field holds.
unsafe fn perform(live: &IUIAutomationElement, act: &UiaAct, slider: bool, adds: bool) -> Result<(), String> {
    // SAFETY: pattern calls on a live element; the caller checked whose it is.
    unsafe {
        match act {
            UiaAct::Invoke => live
                .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .and_then(|p| p.Invoke()),
            UiaAct::Toggle => live
                .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                .and_then(|p| p.Toggle()),
            UiaAct::Select => live
                .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                .and_then(|p| p.Select()),
            UiaAct::Expand => live
                .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                .and_then(|p| p.Expand()),
            UiaAct::Collapse => live
                .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                .and_then(|p| p.Collapse()),
            UiaAct::DefaultAction => live
                .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                .and_then(|p| p.DoDefaultAction()),
            UiaAct::Focus => live.SetFocus(),
            UiaAct::SetRange(n) => return set_range(live, *n, slider),
            UiaAct::SetValue(v) => live
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .and_then(|p| p.SetValue(&BSTR::from(v.as_str()))),
        }
    }
    .map_err(|e| match act {
        // It may still happen. A number or a whole text set twice does no
        // harm; text put in a second time, or a second press, does.
        UiaAct::Focus | UiaAct::SetRange(_) if timed_out(&e) => NOT_RESPONDING.into(),
        UiaAct::SetValue(_) if timed_out(&e) && !adds => NOT_RESPONDING.into(),
        UiaAct::SetValue(_) if timed_out(&e) => {
            "text sent, effect unknown: the app has not answered for 20 seconds".into()
        }
        _ if timed_out(&e) => "click sent, effect unknown: the app has not answered for 20 seconds".into(),
        _ => err("act")(e),
    })
}

/// Choose an entry of an open WPF drop-down and close the list, as a click does.
/// None: `shown` is no such entry. The pop-up window with the list has an element
/// of its own for each entry. All it offers is "Double Click", which says it
/// worked and chooses nothing; the entry under the drop-down can be chosen.
unsafe fn choose_from_open_list(uia: &IUIAutomation, shown: &IUIAutomationElement) -> Option<Result<(), String>> {
    // SAFETY: reads and two pattern calls on live elements of `shown`'s app.
    unsafe {
        let is = |e: &IUIAutomationElement, kind: i32| e.CurrentControlType().is_ok_and(|c| c.0 == kind);
        if !is(shown, uia::control::LIST_ITEM) || !shown.CurrentFrameworkId().is_ok_and(|f| f == "WPF") {
            return None;
        }
        let walker = uia.ControlViewWalker().ok()?;
        let parent = |e: &IUIAutomationElement| walker.GetParentElement(e).ok();
        let mut around = std::iter::successors(parent(shown), parent).take(uia::MAX_DEPTH);
        around.find(|e| e.CurrentClassName().is_ok_and(|c| c == "Popup"))?;
        let window = around.find(|e| is(e, uia::control::WINDOW))?;
        let has = |id, value: i32| uia.CreatePropertyCondition(id, &VARIANT::from(value));
        let find = || {
            let open = uia.CreateAndCondition(
                &has(UIA_ControlTypePropertyId, uia::control::COMBO_BOX)?,
                &has(
                    UIA_ExpandCollapseExpandCollapseStatePropertyId,
                    ExpandCollapseState_Expanded.0,
                )?,
            )?;
            let list = window.FindFirst(TreeScope_Descendants, &open)?;
            let row = has(UIA_ControlTypePropertyId, uia::control::LIST_ITEM)?;
            let entries = list.FindAll(TreeScope_Children, &row)?;
            let place = shown.CurrentBoundingRectangle()?;
            let mut entries = (0..entries.Length()?).filter_map(|i| entries.GetElement(i).ok());
            let entry = entries.find(|e| e.CurrentBoundingRectangle().is_ok_and(|r| r == place));
            Ok::<_, windows::core::Error>(entry.map(|entry| (entry, list)))
        };
        let choose = || {
            let found = find().ok().flatten();
            let (entry, list) = found.ok_or("bad_command: element has no press action")?;
            perform(&entry, &UiaAct::Select, false, false)?;
            let _ = list
                .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                .and_then(|p| p.Collapse());
            Ok(())
        };
        Some(choose())
    }
}

fn map_rects(e: &mut UiaElement, region: [f64; 4], frame: [u32; 2]) {
    let r = e.rect;
    e.rect = uia::frame_rect([r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64], region, frame);
    for c in &mut e.children {
        map_rects(c, region, frame);
    }
}

/// The window each element is in: its own, or the one its parent is in.
fn set_window(e: &mut UiaElement, parent: isize) {
    if e.top_window == 0 {
        e.top_window = parent;
    }
    for c in &mut e.children {
        set_window(c, e.top_window);
    }
}

/// Empty when the app does not say.
fn runtime_id(e: &IUIAutomationElement) -> Vec<i32> {
    // SAFETY: the array is ours to free; its data is read while it is locked.
    unsafe {
        let Ok(ids) = e.GetRuntimeId() else {
            return Vec::new();
        };
        let mut data = std::ptr::null_mut();
        let mut id = Vec::new();
        if let (Ok(end), Ok(())) = (SafeArrayGetUBound(ids, 1), SafeArrayAccessData(ids, &mut data)) {
            // An empty array may come without any data.
            if end >= 0 {
                id = std::slice::from_raw_parts(data as *const i32, end as usize + 1).to_vec();
            }
            let _ = SafeArrayUnaccessData(ids);
        }
        let _ = SafeArrayDestroy(ids);
        id
    }
}

impl Accessibility for WinAx {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.store.clear();
        self.last.clear();
        self.cut = false;
        if probe::start_time(target.pid) != Some(target.start_time) {
            return Err("uia: the target app exited".into());
        }
        // Only the target's own top-level windows: no other process is read.
        let mut budget = uia::Budget::default();
        // File Explorer's desktop and taskbars are left out (winlist::ax_windows).
        let windows = probe::windows();
        let classes: Vec<(isize, String)> = winlist::paint_order(&windows, target)
            .into_iter()
            .rev()
            .map(|(hwnd, _)| (hwnd, probe::class_name(probe::hwnd(hwnd))))
            .collect();
        let classes: Vec<(isize, &str)> = classes.iter().map(|(h, c)| (*h, c.as_str())).collect();
        let mut frozen = Vec::new();
        let read = winlist::ax_windows(&classes);
        let mut placed = winlist::paint_order(&windows, target);
        placed.reverse();
        placed.retain(|(h, _)| read.contains(h));
        let others = probe::other_windows(&placed, region);
        for hwnd in read {
            // A Store app is read from its CoreWindow: the frame around it
            // belongs to the frame host, and to_ax drops other processes' nodes.
            let (pid, from) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid {
                continue; // changed owner between the list and the read
            }
            // Another process of the same program, for a dialog it opened.
            let helper = probe::pid_of(probe::hwnd(from));
            if helper == 0 {
                continue; // closed
            }
            // One answer a thread: its other windows are frozen with it.
            if frozen.contains(&thread(hwnd)) {
                continue;
            }
            // SAFETY: a window of the target, checked just above.
            let root = match unsafe { self.uia.ElementFromHandleBuildCache(probe::hwnd(from), &self.cache) } {
                Ok(r) => r,
                Err(e) if timed_out(&e) => {
                    frozen.push(thread(hwnd));
                    continue;
                }
                Err(_) => continue, // closed between the list and the read
            };
            let mut read = |e: &CachedElement, under_password| self.read(e, under_password);
            if let Some(mut e) = uia::read_subtree(&CachedElement(root), false, false, 0, None, &mut budget, &mut read)
            {
                // An app may answer for its open menu with its main window.
                let own = e.window;
                let hwnd = if placed.iter().any(|(h, _)| *h == own) {
                    own
                } else {
                    hwnd
                };
                uia::adopt(&mut e, helper, target.pid);
                // For uia::layer: a popup menu is a top-level window of its own,
                // and a dialog of another window has that window as its owner.
                e.top_level = true;
                e.top_window = 0;
                set_window(&mut e, hwnd);
                // SAFETY: a window handle of the target; GetWindow only reads it.
                e.owned = unsafe { GetWindow(probe::hwnd(hwnd), GW_OWNER) }.is_ok_and(|o| !o.is_invalid());
                map_rects(&mut e, region, frame);
                e.other_window = others.iter().find(|(h, _)| *h == hwnd).map(|(_, title)| title.clone());
                self.last.push(e);
            }
        }
        self.cut = budget.cut;
        if !frozen.is_empty() {
            if self.last.is_empty() {
                return Err(NOT_RESPONDING.into());
            }
            self.cut = true; // File Explorer can freeze in one window and answer in the others
        }
        // An owned dialog can also be listed under its owner: read it once.
        uia::drop_nested_windows(&mut self.last, frame);
        uia::list_once(&mut self.last, &|handle| {
            self.store.get(handle).map(runtime_id).unwrap_or_default()
        });
        let start = probe::memo_start_time();
        Ok(self.last.iter().map(|e| uia::to_ax(e, &start)).collect())
    }

    fn cut_short(&self) -> bool {
        self.cut
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        let start = probe::memo_start_time();
        let found = uia::locate(&self.last, element, &start, target)
            .ok_or("stale_target")?
            .clone();
        let live = self.store.get(found.handle).ok_or("stale_target")?.clone();
        let mut e = found;
        e.patterns = Self::patterns(&live);
        // Not a read-only field; the current text, to append to (never read for a password field:
        // plan_act refuses those before anything is read or written).
        let current = if matches!(action, AxAction::Insert(_) | AxAction::Replace(_)) && !e.is_password {
            // SAFETY: ValuePattern on a live, non-password element of the target.
            unsafe {
                let p = live
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .ok();
                if let Some(p) = &p
                    && p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true)
                {
                    return Err("bad_command: the field is read-only".into());
                }
                p.and_then(|p| p.CurrentValue().ok()).map(|v| v.to_string())
            }
        } else {
            None
        };
        let act = uia::plan_act(&e, action, current.as_deref(), self.background)?;
        if matches!(act, UiaAct::Invoke | UiaAct::DefaultAction)
            && let Some(clicked) = click_forms_button(&live)
        {
            return clicked.map(|()| act.via());
        }
        if act == UiaAct::DefaultAction
            // SAFETY: a live element of the bound target.
            && let Some(chosen) = unsafe { choose_from_open_list(&self.uia, &live) }
        {
            return chosen.map(|()| act.via());
        }
        // SAFETY: a live element, and an edit box checked to be the target's.
        unsafe {
            if let UiaAct::SetValue(text) = &act {
                let field = edit_box(&live, target).filter(|h| probe::belongs_to(*h, target.pid));
                if text.is_empty()
                    && let Some(old) = current.as_deref().filter(|t| !t.is_empty())
                    && !one_line(&live, old, field, e.control_type)
                {
                    return Err("field_not_emptied: this field can have several lines".into());
                }
                if let Some(field) = field {
                    give_keyboard(&live, field)?;
                    return replace_text(field, text).map(|()| act.via());
                }
            }
        }
        let adds = matches!(action, AxAction::Insert(_));
        // SAFETY: a live element of the bound target.
        unsafe { perform(&live, &act, e.control_type == uia::control::SLIDER, adds) }?;
        Ok(act.via())
    }
}

/// `[left, top, width, height]` in screen pixels.
fn rect_of(e: &IUIAutomationElement) -> Option<[f64; 4]> {
    // SAFETY: a plain read on a live element.
    let r = unsafe { e.CurrentBoundingRectangle() }.ok()?;
    Some([r.left, r.top, r.right - r.left, r.bottom - r.top].map(f64::from))
}

/// The element at a screen point and the ones around it, for a click or a
/// scroll by position where posted messages do nothing ([`crate::surface`]).
pub struct AtPoint {
    uia: IUIAutomation,
    walker: IUIAutomationTreeWalker,
}

/// A menu bar of Windows' own. A window inside another has none: there GetMenu
/// gives its number, as for the page in Edge.
fn has_menu_bar(h: HWND) -> bool {
    // SAFETY: plain queries; both give null for a stale handle.
    unsafe { GetAncestor(h, GA_ROOT) == h && !GetMenu(h).is_invalid() }
}

/// An app says so for what it cannot do now, such as opening the menu bar of a
/// window that is not in front (UIA_E_INVALIDOPERATION).
fn cannot_now(e: String) -> String {
    match e.contains("0x80131509") {
        true => surface::refused("the control there cannot be used now"),
        false => e,
    }
}

impl AtPoint {
    pub fn new() -> Result<AtPoint, String> {
        // SAFETY: COM is initialized (MTA) by win::init.
        unsafe {
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).map_err(err("CUIAutomation8"))?;
            // By default an action gives its app the keyboard, which brings
            // the app to the front. Background mode never does that (#747).
            uia.cast::<IUIAutomation2>()
                .and_then(|u| u.SetAutoSetFocus(false))
                .map_err(err("SetAutoSetFocus"))?;
            let walker = uia.ControlViewWalker().map_err(err("walker"))?;
            Ok(AtPoint { uia, walker })
        }
    }

    /// Do the gesture through the control at its point. None: this surface
    /// takes posted messages, or says nothing to UI Automation. `window` is
    /// the target's window at the point, checked by the caller.
    pub fn act(&self, gesture: Gesture, window: HWND, target: TargetBinding) -> Result<Option<&'static str>, String> {
        let (x, y) = gesture.point();
        let point = POINT {
            x: x.floor() as i32,
            y: y.floor() as i32,
        };
        // SAFETY: plain reads on this thread's UIA client and live elements.
        unsafe {
            let Ok(innermost) = self.uia.ElementFromPoint(point) else {
                return Ok(None);
            };
            if innermost.CurrentProcessId().unwrap_or(0) as u32 != target.pid {
                // Another app is on top there. What the app itself has on top,
                // a page or an open list over it, cannot be told from outside.
                return if surface::ignores_messages(&probe::class_name(window)) {
                    Err(surface::refused("another window covers that point"))
                } else {
                    Ok(None)
                };
            }
            let framework = innermost.CurrentFrameworkId().map(|f| f.to_string());
            let control_type = innermost.CurrentControlType().map(|c| c.0);
            if !surface::ignores_mouse(
                &framework.unwrap_or_default(),
                control_type.unwrap_or_default(),
                &probe::class_name(GetAncestor(window, GA_ROOT)),
                has_menu_bar(window),
            ) {
                return Ok(None);
            }
            let mut next = Some(innermost);
            for _ in 0..uia::MAX_DEPTH {
                let Some(e) = next else { break };
                if e.CurrentProcessId().unwrap_or(0) as u32 != target.pid {
                    break; // the frame host around a Store app
                }
                let Some(rect) = rect_of(&e).filter(|r| surface::covers(*r, point.x as f64, point.y as f64)) else {
                    break; // the elements around it are not under the point
                };
                let done = match gesture {
                    Gesture::Click { .. } if self.shows_in_closed_list(&e) => None,
                    Gesture::Click { .. } => self.click(&e)?,
                    Gesture::Scroll { dx, dy, .. } => Self::scroll(&e, rect, dx, dy)?,
                    Gesture::Other { .. } => {
                        return Err(surface::refused(
                            "only a plain left click or a scroll works by position there",
                        ));
                    }
                };
                if done.is_some() {
                    return Ok(done);
                }
                next = self.walker.GetParentElement(&e).ok();
            }
        }
        Err(surface::refused(match gesture {
            Gesture::Scroll { .. } => "nothing at that point scrolls that way",
            _ => "there is no control at that point",
        }))
    }

    /// The entry a closed drop-down shows as its choice. A click there is for
    /// the drop-down around it: choosing the entry again would do nothing.
    unsafe fn shows_in_closed_list(&self, e: &IUIAutomationElement) -> bool {
        // SAFETY: plain reads on live elements.
        unsafe {
            if !e.CurrentControlType().is_ok_and(|c| c.0 == uia::control::LIST_ITEM) {
                return false;
            }
            let around = std::iter::successors(self.walker.GetParentElement(e).ok(), |e| {
                self.walker.GetParentElement(e).ok()
            });
            let list = around
                .take(CLOSED_LIST_DEPTH)
                .find(|e| e.CurrentControlType().is_ok_and(|c| c.0 == uia::control::COMBO_BOX));
            list.is_some_and(|list| !Self::expanded(&list))
        }
    }

    unsafe fn expanded(e: &IUIAutomationElement) -> bool {
        // SAFETY: a plain read on a live element.
        unsafe {
            e.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                .and_then(|p| p.CurrentExpandCollapseState())
                .is_ok_and(|s| s == ExpandCollapseState_Expanded)
        }
    }

    /// None: not a control, look at the element around it.
    unsafe fn click(&self, e: &IUIAutomationElement) -> Result<Option<&'static str>, String> {
        // SAFETY: reads and one pattern call on a live element of the target.
        unsafe {
            let control_type = e.CurrentControlType().map(|c| c.0).unwrap_or(0);
            if !surface::is_control(control_type) {
                return Ok(None);
            }
            // Also a button inside a password field: it can show the password.
            let around = std::iter::successors(self.walker.GetParentElement(e).ok(), |e| {
                self.walker.GetParentElement(e).ok()
            });
            let in_password = around
                .take(uia::MAX_DEPTH)
                .any(|e| e.CurrentIsPassword().is_ok_and(|b| b.as_bool()));
            let is_password = e.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(true); // unknown: treat as secret
            let found = UiaElement {
                control_type,
                is_enabled: e.CurrentIsEnabled().is_ok_and(|b| b.as_bool()),
                is_password: is_password || in_password,
                patterns: WinAx::patterns(e),
                ..Default::default()
            };
            let expanded = e
                .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                .and_then(|p| p.CurrentExpandCollapseState())
                .is_ok_and(|s| s == ExpandCollapseState_Expanded);
            let act = surface::click(&found, expanded)?;
            if act == UiaAct::DefaultAction
                && let Some(chosen) = choose_from_open_list(&self.uia, e)
            {
                return chosen.map(|()| Some(act.via()));
            }
            perform(e, &act, false, false).map_err(cannot_now)?;
            Ok(Some(act.via()))
        }
    }

    /// None: it does not scroll that way, look at the element around it.
    unsafe fn scroll(
        e: &IUIAutomationElement,
        rect: [f64; 4],
        dx: i64,
        dy: i64,
    ) -> Result<Option<&'static str>, String> {
        // SAFETY: reads and one pattern call on a live element of the target.
        unsafe {
            let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) else {
                return Ok(None);
            };
            let horizontal = Axis {
                scrollable: p.CurrentHorizontallyScrollable().is_ok_and(|b| b.as_bool()),
                percent: p.CurrentHorizontalScrollPercent().unwrap_or(surface::NO_SCROLL),
                view_size: p.CurrentHorizontalViewSize().unwrap_or(0.0),
                length: rect[2],
            };
            let vertical = Axis {
                scrollable: p.CurrentVerticallyScrollable().is_ok_and(|b| b.as_bool()),
                percent: p.CurrentVerticalScrollPercent().unwrap_or(surface::NO_SCROLL),
                view_size: p.CurrentVerticalViewSize().unwrap_or(0.0),
                length: rect[3],
            };
            let Some((h, v)) = surface::scroll(horizontal, vertical, dx, dy) else {
                return Ok(None);
            };
            p.SetScrollPercent(h, v).map_err(err("scroll"))?;
            Ok(Some("ax-value"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frozen_app_holds_up_a_read_for_seconds_only() {
        super::super::init().unwrap();
        let limits: IUIAutomation2 = WinAx::new(false).unwrap().uia.cast().unwrap();
        // SAFETY: plain reads of this client's own settings.
        let (connection, action) = unsafe { (limits.ConnectionTimeout(), limits.TransactionTimeout()) };
        assert!(connection.unwrap() <= 5_000);
        // The brain gives a line 30 s.
        assert!(action.unwrap() < 30_000);
    }
}
