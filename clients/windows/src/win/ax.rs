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
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern, IUIAutomationSelectionItemPattern,
    IUIAutomationTextPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern, TreeScope_Children,
    TreeScope_Subtree, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ClassNamePropertyId,
    UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId, UIA_HasKeyboardFocusPropertyId, UIA_HelpTextPropertyId,
    UIA_InvokePatternId, UIA_IsDialogPropertyId, UIA_IsEnabledPropertyId, UIA_IsPasswordPropertyId,
    UIA_IsReadOnlyAttributeId, UIA_LegacyIAccessiblePatternId, UIA_NamePropertyId, UIA_NativeWindowHandlePropertyId,
    UIA_PROPERTY_ID, UIA_ProcessIdPropertyId, UIA_SelectionItemPatternId, UIA_TextPatternId, UIA_TogglePatternId,
    UIA_ValuePatternId, UIA_WindowIsModalPropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GW_OWNER, GetAncestor, GetWindow};
use windows::core::BSTR;

use super::probe;
use crate::uia::{self, MAX_DEPTH, MAX_NODES, Patterns, UiaAct, UiaElement, property};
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
    assert!(UIA_NativeWindowHandlePropertyId.0 == property::NATIVE_WINDOW_HANDLE);
};

/// The longest document whose text is compared, in characters.
const MAX_DOCUMENT: i32 = 20_000;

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

pub struct WinAx {
    /// Background mode (#747): focus-stealing UIA actions are refused.
    background: bool,
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    /// Live elements of the last read, indexed by `UiaElement::handle`.
    store: Vec<IUIAutomationElement>,
    last: Vec<UiaElement>,
    /// The last read left something out.
    cut: bool,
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
                cut: false,
            })
        }
    }

    /// One cached element to the pure struct; its value read only when allowed.
    /// `top_window`: the window whose tree this is. A dialog that UI Automation
    /// lists under its owner is a window of its own, there as well.
    fn read(
        &mut self,
        e: &IUIAutomationElement,
        top_window: isize,
        under_password: bool,
        depth: usize,
    ) -> Result<UiaElement, String> {
        // SAFETY: cached reads on an element from this thread's UIA client.
        unsafe {
            let control_type = e.CachedControlType().map(|c| c.0).unwrap_or(0); // unknown: "group", never listed as a control
            let is_password = e.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(true); // unknown: treat as secret
            let r = e.CachedBoundingRectangle().unwrap_or_default();
            let window = e.CachedNativeWindowHandle().map(|h| h.0 as isize).unwrap_or(0);
            let top_window = match GetAncestor(probe::hwnd(window), GA_ROOT) {
                own if depth > 0 && window != 0 && !own.is_invalid() => own.0 as isize,
                _ => top_window,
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
            let children = e.GetCachedChildren();
            let n = match &children {
                Ok(c) => c.Length().ok(),
                Err(e) if e.code().is_ok() => Some(0), // no list at all: it has none
                Err(_) => None,
            };
            self.cut |= uia::leaves_out(depth, self.store.len(), n.map(|n| n.max(0) as usize));
            if depth < MAX_DEPTH
                && let Ok(children) = children
            {
                for i in 0..n.unwrap_or(0) {
                    if self.store.len() >= MAX_NODES {
                        self.cut = true;
                        break;
                    }
                    if let Ok(c) = children.GetElement(i) {
                        let child = self.read(&c, top_window, under_password || is_password, depth + 1)?;
                        out.children.push(child);
                    } else {
                        self.cut = true;
                    }
                }
            }
            Ok(out)
        }
    }

    /// The whole text of a box, read now. None: it cannot be told.
    fn whole_text(&self, e: &UiaElement) -> Option<String> {
        let live = self.store.get(e.handle)?;
        // SAFETY: pattern queries and reads on a live element.
        unsafe {
            let text = live
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .and_then(|p| p.DocumentRange());
            if let uia::Typed::Document { boxes_inside } = uia::typed(e) {
                let text = text.ok()?;
                let read_only = text
                    .GetAttributeValue(UIA_IsReadOnlyAttributeId)
                    .ok()
                    .and_then(|v| bool::try_from(&v).ok());
                // A web page: its boxes are read on their own.
                if read_only == Some(true) || read_only.is_none() && boxes_inside {
                    return Some(String::new());
                }
                let all = text.GetText(MAX_DOCUMENT + 1).ok()?;
                return (all.len() <= MAX_DOCUMENT as usize).then(|| all.to_string());
            }
            let value = live
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .and_then(|p| p.CurrentValue())
                .or_else(|_| text.and_then(|t| t.GetText(-1)));
            match value {
                Ok(v) => Some(v.to_string()),
                // A list to pick from has no text of its own.
                Err(_) => (e.control_type == uia::control::COMBO_BOX).then(String::new),
            }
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
        self.cut = false;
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
                Err(_) => {
                    self.cut = true;
                    continue; // closed between the list and the read
                }
            };
            let mut e = self.read(&root, hwnd, false, 0)?;
            // For uia::layer: a popup menu is a top-level window of its own,
            // and a dialog of another window has that window as its owner.
            e.top_level = true;
            // SAFETY: a window handle of the target; GetWindow only reads it.
            e.owned = unsafe { GetWindow(probe::hwnd(hwnd), GW_OWNER) }.is_ok_and(|o| !o.is_invalid());
            map_rects(&mut e, region, frame);
            self.last.push(e);
        }
        // An owned dialog can also be listed under its owner: read it once.
        uia::drop_nested_windows(&mut self.last, frame);
        let start = probe::memo_start_time();
        Ok(self.last.iter().map(|e| uia::to_ax(e, &start)).collect())
    }

    fn typed(&mut self) -> Result<Vec<String>, String> {
        fn walk(ax: &WinAx, e: &UiaElement, out: &mut Vec<String>) -> Option<()> {
            if e.is_password {
                return Some(()); // and nothing under it
            }
            if uia::typed(e) != uia::Typed::No {
                out.push(ax.whole_text(e)?);
            }
            e.children.iter().try_for_each(|c| walk(ax, c, out))
        }
        fn levels(e: &UiaElement) -> usize {
            1 + e.children.iter().map(levels).max().unwrap_or(0)
        }
        if self.cut {
            let levels = self.last.iter().map(levels).max().unwrap_or(0);
            return Err(format!(
                "only a part of the app was read: {} elements, {levels} levels",
                self.store.len()
            ));
        }
        let mut out = Vec::new();
        let read = self.last.iter().try_for_each(|e| walk(self, e, &mut out));
        read.map(|()| out).ok_or_else(|| "a text box cannot be read".into())
    }

    fn focused(&mut self, target: TargetBinding, control: i64) -> Option<String> {
        let h = probe::hwnd(control as isize);
        let ours = |e: &IUIAutomationElement| {
            // SAFETY: a read on an element from this thread's UIA client.
            unsafe { e.CurrentProcessId() }.is_ok_and(|pid| pid as u32 == target.pid)
        };
        let name = |e: &IUIAutomationElement| -> Option<String> {
            // SAFETY: reads on an element from this thread's UIA client.
            unsafe {
                let (kind, r) = (e.CurrentControlType().ok()?.0, e.CurrentBoundingRectangle().ok()?);
                let (name, id) = (e.CurrentName().ok()?, e.CurrentAutomationId().ok()?);
                let place = [r.left, r.top, r.right, r.bottom];
                Some(format!("{kind} {place:?} {id:?} {name:?}"))
            }
        };
        // SAFETY: queries on a window of the target, checked by `ours`.
        unsafe {
            let root = self.uia.ElementFromHandle(h).ok().filter(ours)?;
            let has_keys = self
                .uia
                .CreatePropertyCondition(UIA_HasKeyboardFocusPropertyId, &true.into())
                .ok()?;
            let found = root.FindAll(TreeScope_Subtree, &has_keys).ok()?;
            let n = found.Length().ok()?;
            if n > 0 {
                // A list and the row in it can both say so.
                let all: Option<Vec<String>> = (0..n)
                    .map(|i| found.GetElement(i).ok().filter(ours).and_then(|e| name(&e)))
                    .collect();
                return Some(all?.join("\n"));
            }
            // An app in the background: Windows reports no focus there.
            let (kind, class) = (root.CurrentControlType().ok()?.0, root.CurrentClassName().ok()?);
            let any = self.uia.CreateTrueCondition().ok()?;
            let parts = root.FindAll(TreeScope_Children, &any).ok()?.Length().ok()?;
            (parts == 0 && uia::takes_keys_itself(kind, &class.to_string()))
                .then(|| name(&root))
                .flatten()
        }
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
        // SAFETY: pattern calls on a live element of the bound target.
        unsafe {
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
