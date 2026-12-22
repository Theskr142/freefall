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
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, ExpandCollapseState_Expanded, IUIAutomation, IUIAutomation2,
    IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationLegacyIAccessiblePattern, IUIAutomationScrollPattern, IUIAutomationSelectionItemPattern,
    IUIAutomationTogglePattern, IUIAutomationTreeWalker, IUIAutomationValuePattern, TreeScope_Subtree,
    UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId,
    UIA_E_TIMEOUT, UIA_ExpandCollapsePatternId, UIA_HelpTextPropertyId, UIA_InvokePatternId, UIA_IsDialogPropertyId,
    UIA_IsEnabledPropertyId, UIA_IsPasswordPropertyId, UIA_LegacyIAccessiblePatternId, UIA_NamePropertyId,
    UIA_PROPERTY_ID, UIA_ProcessIdPropertyId, UIA_ScrollPatternId, UIA_SelectionItemPatternId, UIA_TogglePatternId,
    UIA_ValuePatternId, UIA_WindowIsModalPropertyId,
};
use windows::core::{BSTR, Interface};

use super::probe;
use crate::surface::{self, Axis, Gesture};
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
/// How far around its chosen entry a closed drop-down is looked for.
const CLOSED_LIST_DEPTH: usize = 4;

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

/// Do one chosen action on a live element of the bound target.
unsafe fn perform(live: &IUIAutomationElement, act: &UiaAct) -> windows::core::Result<()> {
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
            UiaAct::SetValue(v) => live
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .and_then(|p| p.SetValue(&BSTR::from(v.as_str()))),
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
        // SAFETY: a live element of the bound target.
        unsafe { perform(&live, &act) }.map_err(err("act"))?;
        Ok(act.via())
    }
}

/// The element at a screen point and the ones around it, for a click or a
/// scroll by position where posted messages do nothing ([`crate::surface`]).
pub struct AtPoint {
    uia: IUIAutomation,
    walker: IUIAutomationTreeWalker,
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
    /// takes posted messages, or says nothing to UI Automation. The caller
    /// has checked that the window under the point is the target's.
    pub fn act(&self, gesture: Gesture, target: TargetBinding) -> Result<Option<&'static str>, String> {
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
            if !innermost.CurrentFrameworkId().is_ok_and(|f| f == surface::FRAMEWORK) {
                return Ok(None);
            }
            if innermost.CurrentProcessId().unwrap_or(0) as u32 != target.pid {
                return Err("off_target_window".into()); // another app came in between
            }
            let mut next = Some(innermost);
            for _ in 0..MAX_DEPTH {
                let Some(e) = next else { break };
                if e.CurrentProcessId().unwrap_or(0) as u32 != target.pid {
                    break; // the frame host around a Store app
                }
                let r = e.CurrentBoundingRectangle().map_err(err("rectangle"))?;
                let rect = [r.left, r.top, r.right - r.left, r.bottom - r.top].map(f64::from);
                if !surface::covers(rect, point.x as f64, point.y as f64) {
                    break; // the elements around it are not under the point
                }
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
                .take(MAX_DEPTH)
                .any(|e| e.CurrentIsPassword().is_ok_and(|b| b.as_bool()));
            let is_password = e.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(true); // unknown: treat as secret
            let found = UiaElement {
                control_type,
                is_enabled: e.CurrentIsEnabled().is_ok_and(|b| b.as_bool()),
                is_password: is_password || in_password,
                patterns: WinAx::patterns(e),
                ..Default::default()
            };
            let act = surface::click(&found, Self::expanded(e))?;
            perform(e, &act).map_err(|e| {
                if e.code().0 as u32 == UIA_E_TIMEOUT {
                    // It may still happen: nobody must press a second time.
                    "click sent, effect unknown: the app has not answered for 20 seconds".into()
                } else {
                    err("click")(e)
                }
            })?;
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
