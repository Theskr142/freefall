//! UI Automation on the bound target only: ElementFromHandleBuildCache on each
//! of the target's top-level windows with one cache request (control view,
//! subtree), then `uia::to_ax`. Field values are read afterwards for plain
//! text fields only; a password field, and anything under one, is never read.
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

use freefall_client_core::backend::{Accessibility, AxAction};
use freefall_client_core::privacy::{AxNode, TargetBinding};
use freefall_client_core::protocol::AxElement;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern, IUIAutomationSelectionItemPattern,
    IUIAutomationTogglePattern, IUIAutomationValuePattern, TreeScope_Subtree, UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId,
    UIA_HelpTextPropertyId, UIA_InvokePatternId, UIA_IsDialogPropertyId, UIA_IsEnabledPropertyId,
    UIA_IsPasswordPropertyId, UIA_LegacyIAccessiblePatternId, UIA_NamePropertyId, UIA_PROPERTY_ID,
    UIA_ProcessIdPropertyId, UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
    UIA_WindowIsModalPropertyId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GA_ROOT, GA_ROOTOWNER, GUITHREADINFO, GWL_STYLE, GetAncestor, GetForegroundWindow,
    GetGUIThreadInfo, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, SMTO_NORMAL,
    SendMessageTimeoutW, WM_GETTEXT, WM_GETTEXTLENGTH,
};
use windows::core::{BOOL, BSTR};

use super::probe;
use crate::uia::{self, Patterns, UiaAct, UiaElement, property};
use crate::winlist;

// The pure module's ids are the SDK's: checked when this compiles for Windows.
const _: () = {
    assert!(UIA_BoundingRectanglePropertyId.0 == property::BOUNDING_RECTANGLE);
    assert!(UIA_ProcessIdPropertyId.0 == property::PROCESS_ID);
    assert!(UIA_ControlTypePropertyId.0 == property::CONTROL_TYPE);
    assert!(UIA_NamePropertyId.0 == property::NAME);
    assert!(UIA_IsEnabledPropertyId.0 == property::IS_ENABLED);
    assert!(UIA_AutomationIdPropertyId.0 == property::AUTOMATION_ID);
    assert!(UIA_HelpTextPropertyId.0 == property::HELP_TEXT);
    assert!(UIA_IsPasswordPropertyId.0 == property::IS_PASSWORD);
    assert!(UIA_ClassNamePropertyId.0 == property::CLASS_NAME);
    assert!(UIA_WindowIsModalPropertyId.0 == property::WINDOW_IS_MODAL);
    assert!(UIA_IsDialogPropertyId.0 == property::IS_DIALOG);
};

/// Bounds of one read, so a huge app cannot stall the session.
const MAX_NODES: usize = 3000;
const MAX_DEPTH: usize = 40;

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("uia: {what}: {e}")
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

/// Every window inside a window.
fn children(h: HWND) -> Vec<HWND> {
    unsafe extern "system" fn collect(h: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam is the &mut Vec<HWND> passed to EnumChildWindows below.
        unsafe { &mut *(lparam.0 as *mut Vec<HWND>) }.push(h);
        BOOL(1)
    }
    let mut children: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `children`, which outlives the call.
    let _ = unsafe { EnumChildWindows(Some(h), Some(collect), LPARAM(&mut children as *mut Vec<HWND> as isize)) };
    children
}

/// A classic edit box that can be seen and typed into, no password box.
fn is_edit(h: HWND) -> bool {
    let class = probe::class_name(h).to_ascii_lowercase();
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

/// Where a window is on the screen.
fn rect(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    // SAFETY: valid out pointer; a stale handle fails.
    unsafe { GetWindowRect(h, &mut r) }.is_ok().then_some(r)
}

/// The classic edit box behind a field, an editable drop-down or a number box.
unsafe fn edit_box(e: &IUIAutomationElement, target: TargetBinding) -> Option<HWND> {
    // SAFETY: property reads on a live element and plain window queries.
    unsafe {
        if let Some(at) = e.CurrentNativeWindowHandle().ok().filter(|h| !h.is_invalid()) {
            if is_edit(at) {
                return Some(at);
            }
            // A drop-down or number box is a window around its one text box.
            let boxes: Vec<HWND> = children(at).into_iter().filter(|h| is_edit(*h)).collect();
            return (boxes.len() == 1).then(|| boxes[0]);
        }
        // File Explorer's rename box does not name its window: it is the one
        // in the same place.
        let r = e.CurrentBoundingRectangle().ok()?;
        let near = |a: i32, b: i32| (a - b).abs() <= 3;
        probe::raw_windows()
            .into_iter()
            .filter(|w| w.pid == target.pid && w.on_screen())
            .flat_map(|w| children(probe::hwnd(w.hwnd)))
            .find(|h| {
                is_edit(*h)
                    && rect(*h).is_some_and(|b| {
                        near(b.left, r.left) && near(b.top, r.top) && near(b.right, r.right) && near(b.bottom, r.bottom)
                    })
            })
    }
}

/// The keyboard is in this box.
fn has_keyboard(h: HWND) -> bool {
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain queries into our own struct; a stale handle fails.
    unsafe { GetGUIThreadInfo(GetWindowThreadProcessId(h, None), &mut gui) }.is_ok() && gui.hwndFocus == h
}

/// The window of this box is in front, or one that belongs to it.
fn in_front(h: HWND) -> bool {
    // SAFETY: plain queries; a stale handle gives null.
    unsafe { GetAncestor(GetForegroundWindow(), GA_ROOTOWNER) == GetAncestor(h, GA_ROOTOWNER) }
}

/// Gives a box the keyboard, as UI Automation does before it sets a text: the
/// next key, often Return, is meant for this box. While a dialog is open its
/// app switches the window behind it off, and a box there gets nothing: a new
/// picture shows the dialog.
unsafe fn give_keyboard(live: &IUIAutomationElement, field: HWND) -> Result<(), String> {
    // SAFETY: plain queries; a stale handle is off.
    if !unsafe { IsWindowEnabled(GetAncestor(field, GA_ROOT)) }.as_bool() {
        return Err("stale_target".into());
    }
    if has_keyboard(field) {
        return Ok(());
    }
    // SAFETY: a live element of the target.
    let _ = unsafe { live.SetFocus() };
    for _ in 0..10 {
        if has_keyboard(field) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if in_front(field) {
        return Err("stale_target".into());
    }
    Ok(())
}

/// Puts a text into a classic edit box the way typing does. A text set through
/// UI Automation shows up, but some boxes do not tell their program: a drop-down
/// and a box with several lines. The program then goes on with the old text.
unsafe fn replace_text(hwnd: HWND, text: &str) -> Result<(), String> {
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
    let before = shown().ok_or("uia: act: the app does not answer")?;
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
        return Err("uia: act: the app does not answer".into());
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
}

impl WinAx {
    pub fn new(background: bool) -> Result<WinAx, String> {
        // SAFETY: COM is initialized (MTA) by win::init.
        unsafe {
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(err("CUIAutomation"))?;
            let cache = uia.CreateCacheRequest().map_err(err("cache request"))?;
            for id in property::CACHED {
                cache.AddProperty(UIA_PROPERTY_ID(id)).map_err(err("cache property"))?;
            }
            for id in property::DIALOG {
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
            })
        }
    }

    /// One cached element to the pure struct; its value read only when allowed.
    fn read(&mut self, e: &IUIAutomationElement, under_password: bool, depth: usize) -> Result<UiaElement, String> {
        // SAFETY: cached reads on an element from this thread's UIA client.
        unsafe {
            let control_type = e.CachedControlType().map(|c| c.0).unwrap_or(0); // unknown: "group", never listed as a control
            let is_password = e.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(true); // unknown: treat as secret
            let r = e.CachedBoundingRectangle().unwrap_or_default();
            let mut out = UiaElement {
                handle: self.store.len(),
                control_type,
                name: e.CachedName().map(|s| s.to_string()).unwrap_or_default(),
                automation_id: e.CachedAutomationId().map(|s| s.to_string()).unwrap_or_default(),
                help_text: e.CachedHelpText().map(|s| s.to_string()).unwrap_or_default(),
                is_enabled: e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(false),
                is_password,
                process_id: e.CachedProcessId().unwrap_or(0) as u32,
                class_name: e.CachedClassName().map(|s| s.to_string()).unwrap_or_default(),
                is_dialog: cached_bool(e, property::IS_DIALOG),
                is_modal: cached_bool(e, property::WINDOW_IS_MODAL),
                // Screen rect for now; mapped to frame pixels by `tree`.
                rect: [
                    r.left as i64,
                    r.top as i64,
                    (r.right - r.left) as i64,
                    (r.bottom - r.top) as i64,
                ],
                ..Default::default()
            };
            self.store.push(e.clone());
            if uia::reads_value(control_type, is_password, under_password)
                && let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                && let Ok(v) = p.CurrentValue()
            {
                out.value = Some(uia::clip_value(&v.to_string()));
            }
            if depth < MAX_DEPTH
                && self.store.len() < MAX_NODES
                && let Ok(children) = e.GetCachedChildren()
            {
                let n = children.Length().unwrap_or(0);
                for i in 0..n {
                    if self.store.len() >= MAX_NODES {
                        break;
                    }
                    if let Ok(c) = children.GetElement(i) {
                        let child = self.read(&c, under_password || is_password, depth + 1)?;
                        out.children.push(child);
                    }
                }
            }
            Ok(out)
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
                default_action: e
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.CurrentDefaultAction())
                    .is_ok_and(|a| !a.is_empty()),
            }
        }
    }
}

fn map_rects(e: &mut UiaElement, region: [f64; 4], frame: [u32; 2]) {
    let r = e.rect;
    e.rect = uia::frame_rect([r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64], region, frame);
    for c in &mut e.children {
        map_rects(c, region, frame);
    }
}

impl Accessibility for WinAx {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.store.clear();
        self.last.clear();
        if probe::start_time(target.pid) != Some(target.start_time) {
            return Err("uia: the target app exited".into());
        }
        // Only the target's own top-level windows: no other process is read.
        // File Explorer's desktop and taskbars are left out (winlist::ax_windows).
        let windows = probe::windows();
        let classes: Vec<(isize, String)> = winlist::paint_order(&windows, target)
            .into_iter()
            .rev()
            .map(|(hwnd, _)| (hwnd, probe::class_name(probe::hwnd(hwnd))))
            .collect();
        let classes: Vec<(isize, &str)> = classes.iter().map(|(h, c)| (*h, c.as_str())).collect();
        for hwnd in winlist::ax_windows(&classes) {
            // A Store app is read from its CoreWindow: the frame around it
            // belongs to the frame host, and to_ax drops other processes' nodes.
            let (pid, root) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid {
                continue; // changed owner between the list and the read
            }
            // SAFETY: a window of the target, checked just above.
            let root = match unsafe { self.uia.ElementFromHandleBuildCache(probe::hwnd(root), &self.cache) } {
                Ok(r) => r,
                Err(_) => continue, // closed between the list and the read
            };
            let mut e = self.read(&root, false, 0)?;
            map_rects(&mut e, region, frame);
            self.last.push(e);
        }
        let start = probe::memo_start_time();
        Ok(self.last.iter().map(|e| uia::to_ax(e, &start)).collect())
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        let start = probe::memo_start_time();
        let found = uia::locate(&self.last, element, &start, target)
            .ok_or("stale_target")?
            .clone();
        let live = self.store.get(found.handle).ok_or("stale_target")?.clone();
        let mut e = found;
        e.patterns = Self::patterns(&live);
        // The current text, to append to (never read for a password field:
        // plan_act refuses those before anything is read or written).
        let current = if matches!(action, AxAction::Insert(_)) && !e.is_password {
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
        // SAFETY: pattern calls on a live element of the bound target.
        unsafe {
            if let UiaAct::SetValue(text) = &act
                && let Some(field) = edit_box(&live, target).filter(|h| probe::pid_of(*h) == target.pid)
            {
                give_keyboard(&live, field)?;
                return replace_text(field, text).map(|()| act.via());
            }
            match &act {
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
                UiaAct::DefaultAction => live
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.DoDefaultAction()),
                UiaAct::Focus => live.SetFocus(),
                UiaAct::SetValue(v) => live
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .and_then(|p| p.SetValue(&BSTR::from(v.as_str()))),
            }
        }
        .map_err(err("act"))?;
        Ok(act.via())
    }
}
