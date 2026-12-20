//! UI Automation elements to the core's normalized accessibility nodes. Pure:
//! the real backend reads these fields with IUIAutomation (cached properties,
//! a cache request scoped to the target's top-level windows) and hands them
//! here, so the mapping and the privacy rules are tested on any OS.

use freefall_client_core::backend::AxAction;
use freefall_client_core::privacy::{AxNode, TargetBinding};
use freefall_client_core::protocol::AxElement;

/// UIA_*ControlTypeId values.
pub mod control {
    pub const BUTTON: i32 = 50000;
    pub const CHECK_BOX: i32 = 50002;
    pub const COMBO_BOX: i32 = 50003;
    pub const EDIT: i32 = 50004;
    pub const HYPERLINK: i32 = 50005;
    pub const IMAGE: i32 = 50006;
    pub const LIST_ITEM: i32 = 50007;
    pub const MENU_ITEM: i32 = 50011;
    pub const RADIO_BUTTON: i32 = 50013;
    pub const SLIDER: i32 = 50015;
    pub const SPINNER: i32 = 50016;
    pub const TAB_ITEM: i32 = 50019;
    pub const TEXT: i32 = 50020;
    pub const TREE_ITEM: i32 = 50024;
    pub const DATA_ITEM: i32 = 50029;
    pub const DOCUMENT: i32 = 50030;
    pub const SPLIT_BUTTON: i32 = 50031;
    pub const WINDOW: i32 = 50032;
}

pub fn role(control_type: i32) -> &'static str {
    use control::*;
    match control_type {
        BUTTON | SPLIT_BUTTON => "button",
        EDIT => "field",
        DOCUMENT => "document", // a whole page or document: not a text field for the focus floor
        HYPERLINK => "link",
        TAB_ITEM => "tab",
        MENU_ITEM => "menuitem",
        DATA_ITEM => "cell",
        LIST_ITEM | TREE_ITEM => "row",
        CHECK_BOX => "checkbox",
        RADIO_BUTTON => "radio",
        COMBO_BOX => "combobox",
        SLIDER | SPINNER => "slider",
        TEXT => "text",
        IMAGE => "image",
        WINDOW => "window",
        _ => "group",
    }
}

/// UIA_*PropertyId values the backend's one cache request holds. The value
/// (ValuePattern.Value) is deliberately not cached: it is read afterwards for
/// text fields only, and never for a password field or anything under it.
pub mod property {
    pub const BOUNDING_RECTANGLE: i32 = 30001;
    pub const PROCESS_ID: i32 = 30002;
    pub const CONTROL_TYPE: i32 = 30003;
    pub const NAME: i32 = 30005;
    pub const IS_ENABLED: i32 = 30010;
    pub const AUTOMATION_ID: i32 = 30011;
    pub const HELP_TEXT: i32 = 30013;
    pub const IS_PASSWORD: i32 = 30019;
    pub const IS_OFFSCREEN: i32 = 30022;
    pub const CLASS_NAME: i32 = 30012;
    /// WindowPattern.IsModal.
    pub const WINDOW_IS_MODAL: i32 = 30077;
    /// Windows 10 1809 and later; added to the cache request when the
    /// system knows it (an older one refuses the id).
    pub const IS_DIALOG: i32 = 30174;

    pub const CACHED: [i32; 9] = [
        BOUNDING_RECTANGLE,
        PROCESS_ID,
        CONTROL_TYPE,
        NAME,
        IS_ENABLED,
        AUTOMATION_ID,
        HELP_TEXT,
        IS_PASSWORD,
        IS_OFFSCREEN,
    ];

    /// Cached too, each only when the system accepts it: they tell a dialog
    /// (`uia::is_dialog`), and an unknown one reads as "not a dialog".
    pub const DIALOG: [i32; 3] = [CLASS_NAME, WINDOW_IS_MODAL, IS_DIALOG];
}

/// The window class of a classic Win32 dialog box (MessageBox, the common
/// dialogs, DialogBox).
pub const DIALOG_CLASS: &str = "#32770";

/// A dialog or alert: UIA's IsDialog (set by apps and browsers for
/// role="dialog" and role="alertdialog"), a modal window (WindowPattern
/// IsModal), or a classic Win32 dialog box window. Its name and text are the
/// `dialog` of every element in it.
pub fn is_dialog(e: &UiaElement) -> bool {
    dialog_like(e.control_type, &e.class_name, e.is_dialog, e.is_modal)
}

/// `is_dialog` from the cached properties it reads, for `Cached::is_dialog`.
pub fn dialog_like(control_type: i32, class_name: &str, is_dialog: bool, is_modal: bool) -> bool {
    is_dialog || is_modal || (control_type == control::WINDOW && class_name == DIALOG_CLASS)
}

/// Longest field value put in an element table.
pub const MAX_VALUE_CHARS: usize = 200;

/// Is the value of this element read for the table? Text fields and combo
/// boxes only, never a password field, never anything under one.
pub fn reads_value(control_type: i32, is_password: bool, under_password: bool) -> bool {
    !is_password && !under_password && matches!(control_type, control::EDIT | control::COMBO_BOX)
}

/// A field value as the table holds it: at most MAX_VALUE_CHARS characters.
pub fn clip_value(v: &str) -> String {
    v.chars().take(MAX_VALUE_CHARS).collect()
}

/// The control patterns an element supports, asked at act time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Patterns {
    pub invoke: bool,
    pub toggle: bool,
    pub selection_item: bool,
    pub expand_collapse: bool,
    pub value: bool,
    /// LegacyIAccessiblePattern: classic Win32 controls that offer none of
    /// the patterns above still have a default action (from public #75).
    pub default_action: bool,
}

/// The UIA properties the backend caches for each element.
#[derive(Debug, Clone, Default)]
pub struct UiaElement {
    /// Index of the live IUIAutomationElement in the backend's store.
    pub handle: usize,
    pub patterns: Patterns,
    pub control_type: i32,
    pub name: String,
    pub automation_id: String,
    pub help_text: String,
    /// ValuePattern.Value; never read for password fields.
    pub value: Option<String>,
    pub is_enabled: bool,
    /// UIA_IsPasswordPropertyId.
    pub is_password: bool,
    pub process_id: u32,
    /// BoundingRectangle mapped to frame pixels by the backend.
    pub rect: [i64; 4],
    /// UIA_ClassNamePropertyId.
    pub class_name: String,
    /// UIA_IsDialogPropertyId.
    pub is_dialog: bool,
    /// UIA_WindowIsModalPropertyId.
    pub is_modal: bool,
    pub children: Vec<UiaElement>,
}

/// Bounds of one read, so a huge app cannot stall the session: it ends once
/// MAX_NODES elements are kept, or MAX_SEEN were looked at (kept or not).
pub const MAX_NODES: usize = 3000;
pub const MAX_SEEN: usize = 60_000;
pub const MAX_DEPTH: usize = 40;

/// What one read has used of its bounds, over all of the target's windows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Budget {
    pub kept: usize,
    pub seen: usize,
}

impl Budget {
    fn spent(&self) -> bool {
        self.kept >= MAX_NODES || self.seen >= MAX_SEEN
    }
}

/// One element of a window's cached subtree as the read walks it: the
/// backend's IUIAutomationElement.
pub trait Cached: Sized {
    /// UIA_IsOffscreenPropertyId: scrolled or collapsed out of view. None
    /// when it cannot be read.
    fn is_offscreen(&self) -> Option<bool>;
    /// UIA_IsPasswordPropertyId; unknown is a secret.
    fn is_password(&self) -> bool;
    /// A dialog by `dialog_like`: what is under it is read whatever its view,
    /// since its text becomes the `dialog` of every element in it.
    fn is_dialog(&self) -> bool;
    /// BoundingRectangle as `[left, top, width, height]` in screen pixels.
    fn rect(&self) -> [i64; 4];
    fn children(&self) -> impl Iterator<Item = Self>;
}

/// Is an element its provider calls offscreen in view all the same, going by
/// its box? It is when the box is more than a line and centred in `view`:
/// what shows of the elements in view above it (None: nothing bounds it).
fn shown(rect: [i64; 4], view: Option<[i64; 4]>) -> bool {
    let (cx, cy) = (rect[0] + rect[2] / 2, rect[1] + rect[3] / 2);
    rect[2] > 1 && rect[3] > 1 && view.is_none_or(|v| cx >= v[0] && cy >= v[1] && cx < v[0] + v[2] && cy < v[1] + v[3])
}

/// `view` for what is under an element in view: the part of it the element's
/// box covers. A box with no area bounds nothing, and a box apart from
/// `view` (a menu opened beside its item) is in view by itself.
fn narrow(view: Option<[i64; 4]>, rect: [i64; 4]) -> Option<[i64; 4]> {
    if rect[2] <= 0 || rect[3] <= 0 {
        return view;
    }
    let Some(v) = view else { return Some(rect) };
    let (left, top) = (v[0].max(rect[0]), v[1].max(rect[1]));
    let (right, bottom) = (
        (v[0] + v[2]).min(rect[0] + rect[2]),
        (v[1] + v[3]).min(rect[1] + rect[3]),
    );
    Some(if right > left && bottom > top {
        [left, top, right - left, bottom - top]
    } else {
        rect
    })
}

/// A window's cached subtree to the pure structs. `read` reads one element
/// (told whether it is under a password field); its children are set here.
/// The root is read with `view` None.
///
/// An element scrolled or collapsed out of view is not kept: it would be
/// listed where it is not shown, and a long list scrolled to its end would
/// use up the read before its visible rows. It is out of view when UI
/// Automation calls it offscreen and its box bears that out (`shown`). A
/// provider also calls an element offscreen that has no size of its own and
/// is given the box of what holds it (Chromium: the hidden checkbox of a
/// drawn switch): that one is read as before.
///
/// An element out of view is looked at all the same, and kept when something
/// under it is in view (a page section scrolled away that holds a pinned
/// bar). A window's root is always kept, and an element that cannot say
/// whether it is offscreen is read as before. So is all that is under a
/// dialog (`under_dialog`): a warning scrolled out of the dialog's view is
/// still part of the dialog text the gate reads for its OK button.
pub fn read_subtree<E: Cached>(
    e: &E,
    under_password: bool,
    under_dialog: bool,
    depth: usize,
    view: Option<[i64; 4]>,
    budget: &mut Budget,
    read: &mut dyn FnMut(&E, bool) -> UiaElement,
) -> Option<UiaElement> {
    budget.seen += 1;
    let rect = e.rect();
    let in_view = depth == 0 || under_dialog || e.is_offscreen() != Some(true) || shown(rect, view);
    // A visible descendant needs its ancestors too. Reserve this slot
    // before walking the children and return it if the branch is dropped.
    budget.kept += 1;
    let mut children = Vec::new();
    if depth < MAX_DEPTH && !budget.spent() {
        let under = under_password || e.is_password();
        let dialog = under_dialog || e.is_dialog();
        let view = if in_view { narrow(view, rect) } else { view };
        for c in e.children() {
            if budget.spent() {
                break;
            }
            children.extend(read_subtree(&c, under, dialog, depth + 1, view, budget, read));
        }
    }
    if !in_view && children.is_empty() {
        budget.kept -= 1;
        return None;
    }
    let mut out = read(e, under_password);
    out.children = children;
    Some(out)
}

fn non_empty(s: &str) -> Option<String> {
    (!s.trim().is_empty()).then(|| s.to_string())
}

/// `start_time` answers the start time of a pid (GetProcessTimes), so each
/// node carries the app instance it belongs to and the core can drop nodes
/// of any other process.
pub fn to_ax(e: &UiaElement, start_time: &dyn Fn(u32) -> Option<u64>) -> AxNode {
    AxNode {
        role: role(e.control_type).to_string(),
        title: non_empty(&e.name),
        label: non_empty(&e.help_text),
        placeholder: None,
        id: non_empty(&e.automation_id),
        value: if e.is_password { None } else { e.value.clone() },
        enabled: e.is_enabled,
        secure: e.is_password,
        owner: start_time(e.process_id).map(|start_time| TargetBinding {
            pid: e.process_id,
            start_time,
        }),
        rect: e.rect,
        dialog: !e.is_password && is_dialog(e),
        children: if e.is_password {
            Vec::new()
        } else {
            e.children.iter().map(|c| to_ax(c, start_time)).collect()
        },
    }
}

/// A BoundingRectangle (`[left, top, width, height]` in screen pixels) to
/// pixels of the frame that shows `region` (global points; on Windows the
/// client is per-monitor DPI aware, so points are physical pixels) at `frame`.
pub fn frame_rect(screen: [f64; 4], region: [f64; 4], frame: [u32; 2]) -> [i64; 4] {
    let sx = frame[0] as f64 / region[2];
    let sy = frame[1] as f64 / region[3];
    [
        ((screen[0] - region[0]) * sx).round() as i64,
        ((screen[1] - region[1]) * sy).round() as i64,
        (screen[2] * sx).round() as i64,
        (screen[3] * sy).round() as i64,
    ]
}

/// The live element the session picked from the table: walked with the same
/// rules as the table (other processes and password subtrees skipped), same
/// role and names, rect within a pixel. None when it is gone.
pub fn locate<'a>(
    roots: &'a [UiaElement],
    el: &AxElement,
    start_time: &dyn Fn(u32) -> Option<u64>,
    target: TargetBinding,
) -> Option<&'a UiaElement> {
    fn walk<'a>(
        e: &'a UiaElement,
        el: &AxElement,
        start_time: &dyn Fn(u32) -> Option<u64>,
        target: TargetBinding,
    ) -> Option<&'a UiaElement> {
        if e.is_password || start_time(e.process_id) != Some(target.start_time) || e.process_id != target.pid {
            return None;
        }
        let n = to_ax(
            &UiaElement {
                children: Vec::new(),
                ..e.clone()
            },
            start_time,
        );
        let close = |a: i64, b: i64| (a - b).abs() <= 1;
        if n.role == el.role
            && (n.title.as_ref(), n.label.as_ref(), n.id.as_ref())
                == (el.title.as_ref(), el.label.as_ref(), el.id.as_ref())
            && close(n.rect[0], el.x)
            && close(n.rect[1], el.y)
            && close(n.rect[2], el.w)
            && close(n.rect[3], el.h)
        {
            return Some(e);
        }
        e.children.iter().find_map(|c| walk(c, el, start_time, target))
    }
    roots.iter().find_map(|r| walk(r, el, start_time, target))
}

/// What the backend does through UI Automation for one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiaAct {
    Invoke,
    Toggle,
    Select,
    Expand,
    /// LegacyIAccessiblePattern.DoDefaultAction: the last press fallback.
    DefaultAction,
    Focus,
    /// ValuePattern.SetValue with the whole new value.
    SetValue(String),
}

impl UiaAct {
    /// `observed.via` for the result.
    pub fn via(&self) -> &'static str {
        match self {
            UiaAct::Invoke | UiaAct::Toggle | UiaAct::Select | UiaAct::Expand | UiaAct::DefaultAction => "ax-press",
            UiaAct::Focus => "ax-focus",
            UiaAct::SetValue(_) => "ax-value",
        }
    }
}

/// Pick the pattern for an action, without the pointer. `current` is the
/// field's ValuePattern.Value read just before (never for a password field);
/// typed text is appended to it. `background` is the session mode: in
/// Background mode the client must not steal foreground focus (#747), so
/// actions whose whole point is focusing are refused with a recoverable
/// `background_focus` error the planner can work around (invoke by
/// coordinate, or switch modes). Invoke/SetValue still run: refusing
/// them would break background element work entirely, and whether the
/// target window incidentally activates is the app's doing, reported
/// honestly in the issue thread for the maintainer's call.
pub fn plan_act(e: &UiaElement, action: &AxAction, current: Option<&str>, background: bool) -> Result<UiaAct, String> {
    if e.is_password {
        return Err("bad_command: secure text fields are never read or typed by element".into());
    }
    if background {
        let wants_focus = match action {
            AxAction::Focus => true,
            // Press on a field plans to Focus (below): same refusal.
            AxAction::Press => matches!(role(e.control_type), "field" | "combobox" | "document"),
            AxAction::Insert(_) => false,
        };
        if wants_focus {
            return Err("background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode".into());
        }
    }
    let p = e.patterns;
    let field = matches!(role(e.control_type), "field" | "combobox" | "document");
    Ok(match action {
        AxAction::Focus => UiaAct::Focus,
        AxAction::Press if p.invoke => UiaAct::Invoke,
        AxAction::Press if p.toggle => UiaAct::Toggle,
        AxAction::Press if p.selection_item => UiaAct::Select,
        AxAction::Press if p.expand_collapse => UiaAct::Expand,
        // "press #N" on a text field focuses it (the planner prompt says so).
        AxAction::Press if field => UiaAct::Focus,
        // Only when no modern pattern is there: one action, chosen here, never a try-and-fall-through.
        AxAction::Press if p.default_action => UiaAct::DefaultAction,
        AxAction::Press => return Err("bad_command: element has no press action".into()),
        AxAction::Insert(text) if p.value => {
            let current = current.ok_or("bad_command: could not read the current field value")?;
            UiaAct::SetValue(format!("{current}{text}"))
        }
        AxAction::Insert(_) => return Err("bad_command: element takes no text".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::privacy::element_table;

    #[test]
    fn a_document_is_not_a_text_field() {
        // The brain treats "field" as a text field that keeps focus; a
        // Document is a whole web page or document.
        assert_eq!(role(control::DOCUMENT), "document");
        assert_eq!(role(control::EDIT), "field");
    }

    #[test]
    fn maps_controls_and_never_lists_password_fields_or_other_processes() {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let el = |control_type, name: &str, pid, rect| UiaElement {
            control_type,
            name: name.into(),
            is_enabled: true,
            process_id: pid,
            rect,
            ..Default::default()
        };
        let mut pw = el(control::EDIT, "Password", 10, [0, 40, 100, 20]);
        pw.is_password = true;
        pw.value = Some("hunter2".into());
        let mut window = el(control::WINDOW, "Sign in", 10, [0, 0, 400, 300]);
        window.children = vec![
            el(control::EDIT, "User", 10, [0, 10, 100, 20]),
            pw,
            el(control::BUTTON, "OK", 10, [0, 80, 50, 20]),
            el(control::BUTTON, "Injected", 11, [0, 120, 50, 20]),
        ];
        let start = |pid: u32| Some(if pid == 10 { 99 } else { 1 });
        let node = to_ax(&window, &start);
        assert_eq!(node.children[1].value, None);
        let (table, _) = element_table(&[node], me, [400, 300]);
        let names: Vec<_> = table
            .iter()
            .map(|e| (e.role.as_str(), e.title.clone().unwrap()))
            .collect();
        assert_eq!(names, vec![("field", "User".to_string()), ("button", "OK".to_string())]);
        assert_eq!(role(control::SPLIT_BUTTON), "button");
        assert_eq!(role(12345), "group");
    }

    #[test]
    fn a_button_in_a_dialog_carries_its_text() {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let start = |pid: u32| (pid == 10).then_some(99);
        let el = |control_type, name: &str, rect| UiaElement {
            control_type,
            name: name.into(),
            is_enabled: true,
            process_id: 10,
            rect,
            ..Default::default()
        };
        type Mark = fn(&mut UiaElement);
        let dialogs: [(&str, Mark); 4] = [
            ("IsDialog", |d| d.is_dialog = true),
            ("modal window", |d| d.is_modal = true),
            ("Win32 dialog box", |d| d.class_name = DIALOG_CLASS.into()),
            ("pane with IsDialog (a web dialog)", |d| {
                d.control_type = 50033; // Pane
                d.is_dialog = true;
            }),
        ];
        for (what, mark) in dialogs {
            let mut d = el(control::WINDOW, "Delete report?", [50, 50, 300, 200]);
            mark(&mut d);
            d.children = vec![
                el(control::TEXT, "This cannot be undone.", [60, 60, 200, 20]),
                el(control::BUTTON, "OK", [60, 150, 50, 20]),
            ];
            let mut main = el(control::WINDOW, "Reports", [0, 0, 400, 300]);
            main.children = vec![el(control::BUTTON, "New", [10, 10, 50, 20]), d];
            let (table, _) = element_table(&[to_ax(&main, &start)], me, [400, 300]);
            let dialog = |t: &str| {
                table
                    .iter()
                    .find(|e| e.title.as_deref() == Some(t))
                    .unwrap()
                    .dialog
                    .clone()
            };
            assert_eq!(
                dialog("OK").as_deref(),
                Some("Delete report? This cannot be undone."),
                "{what}"
            );
            assert_eq!(dialog("New"), None, "{what}: outside the dialog");
        }
        // An ordinary window, and a pane that only has the dialog class name, are not dialogs.
        let mut pane = el(50033, "x", [0, 0, 1, 1]);
        pane.class_name = DIALOG_CLASS.into();
        assert!(!is_dialog(&el(control::WINDOW, "Reports", [0, 0, 1, 1])) && !is_dialog(&pane));
    }

    #[test]
    fn rects_map_into_the_frame() {
        // A 2560-wide region shown in a 1280-wide frame, offset by its origin.
        assert_eq!(
            frame_rect([300.0, 200.0, 100.0, 40.0], [100.0, 100.0, 2560.0, 1600.0], [1280, 800]),
            [100, 50, 50, 20]
        );
        assert_eq!(
            frame_rect([0.0, 0.0, 10.0, 10.0], [0.0, 0.0, 100.0, 100.0], [100, 100]),
            [0, 0, 10, 10]
        );
    }

    fn fixture() -> (UiaElement, TargetBinding) {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let mut field = UiaElement {
            handle: 1,
            control_type: control::EDIT,
            name: "Name".into(),
            is_enabled: true,
            process_id: 10,
            rect: [10, 20, 200, 24],
            ..Default::default()
        };
        field.patterns.value = true;
        let mut button = UiaElement {
            handle: 2,
            control_type: control::BUTTON,
            name: "Press me".into(),
            is_enabled: true,
            process_id: 10,
            rect: [10, 100, 90, 30],
            ..Default::default()
        };
        button.patterns.invoke = true;
        let mut pw = UiaElement {
            handle: 3,
            control_type: control::EDIT,
            name: "Press me".into(),
            is_password: true,
            is_enabled: true,
            process_id: 10,
            rect: [10, 100, 90, 30],
            ..Default::default()
        };
        pw.patterns = Patterns {
            invoke: true,
            value: true,
            ..Default::default()
        };
        let window = UiaElement {
            handle: 0,
            control_type: control::WINDOW,
            name: "Fixture".into(),
            is_enabled: true,
            process_id: 10,
            rect: [0, 0, 400, 300],
            children: vec![pw, field, button],
            ..Default::default()
        };
        (window, me)
    }

    #[test]
    fn locate_finds_the_table_element_and_never_a_password_field() {
        let (window, me) = fixture();
        let start = |pid: u32| (pid == 10).then_some(99);
        let (table, _) = element_table(&[to_ax(&window, &start)], me, [400, 300]);
        let button = table.iter().find(|e| e.role == "button").unwrap();
        // The password field has the same name and rect; it is skipped, the button found.
        assert_eq!(
            locate(std::slice::from_ref(&window), button, &start, me)
                .unwrap()
                .handle,
            2
        );
        let mut moved = button.clone();
        moved.y += 5;
        assert!(locate(std::slice::from_ref(&window), &moved, &start, me).is_none());
        let reused = TargetBinding { pid: 10, start_time: 1 };
        assert!(
            locate(std::slice::from_ref(&window), button, &start, reused).is_none(),
            "pid reused"
        );
    }

    #[test]
    fn actions_pick_a_pattern_without_the_pointer() {
        let (window, _) = fixture();
        let [pw, field, button] = [&window.children[0], &window.children[1], &window.children[2]];
        assert_eq!(plan_act(button, &AxAction::Press, None, false).unwrap(), UiaAct::Invoke);
        assert_eq!(
            plan_act(button, &AxAction::Focus, None, false).unwrap().via(),
            "ax-focus"
        );
        assert!(plan_act(button, &AxAction::Insert("x".into()), None, false).is_err());
        assert_eq!(plan_act(field, &AxAction::Press, None, false).unwrap(), UiaAct::Focus);
        let insert = AxAction::Insert("lo".into());
        let set = plan_act(field, &insert, Some("hel"), false).unwrap();
        assert_eq!((set.via(), set), ("ax-value", UiaAct::SetValue("hello".into())));
        let empty = plan_act(field, &insert, Some(""), false).unwrap();
        assert_eq!(empty, UiaAct::SetValue("lo".into()));
        assert!(plan_act(field, &insert, None, false).is_err());
        assert!(plan_act(pw, &AxAction::Insert("secret".into()), None, false).is_err());
        assert!(plan_act(pw, &AxAction::Press, None, false).is_err());
        let mut check = UiaElement {
            control_type: control::CHECK_BOX,
            ..Default::default()
        };
        check.patterns.toggle = true;
        assert_eq!(plan_act(&check, &AxAction::Press, None, false).unwrap(), UiaAct::Toggle);
        let text = UiaElement {
            control_type: control::TEXT,
            ..Default::default()
        };
        assert!(plan_act(&text, &AxAction::Press, None, false).is_err());
    }

    #[test]
    fn default_action_is_the_last_press_fallback_and_never_for_passwords() {
        // A classic Win32 control with only LegacyIAccessible: pressable without the pointer.
        let mut legacy = UiaElement {
            control_type: control::BUTTON,
            ..Default::default()
        };
        legacy.patterns.default_action = true;
        let act = plan_act(&legacy, &AxAction::Press, None, false).unwrap();
        assert_eq!((act.via(), act), ("ax-press", UiaAct::DefaultAction));
        // A modern pattern always wins; a text field is still focused, not "pressed".
        legacy.patterns.invoke = true;
        assert_eq!(
            plan_act(&legacy, &AxAction::Press, None, false).unwrap(),
            UiaAct::Invoke
        );
        let mut field = UiaElement {
            control_type: control::EDIT,
            ..Default::default()
        };
        field.patterns.default_action = true;
        assert_eq!(plan_act(&field, &AxAction::Press, None, false).unwrap(), UiaAct::Focus);
        // Never on a password field, and never for typing.
        let mut pw = UiaElement {
            control_type: control::EDIT,
            is_password: true,
            ..Default::default()
        };
        pw.patterns.default_action = true;
        assert!(plan_act(&pw, &AxAction::Press, None, false).is_err());
        let mut other = UiaElement {
            control_type: control::BUTTON,
            ..Default::default()
        };
        other.patterns.default_action = true;
        assert!(plan_act(&other, &AxAction::Insert("x".into()), None, false).is_err());
    }

    #[test]
    fn values_are_read_for_plain_fields_only() {
        assert!(reads_value(control::EDIT, false, false));
        assert!(!reads_value(control::EDIT, true, false), "password field");
        assert!(!reads_value(control::EDIT, false, true), "under a password field");
        assert!(!reads_value(control::BUTTON, false, false));
        assert!(!reads_value(control::DOCUMENT, false, false), "documents can be huge");
        assert_eq!(clip_value(&"x".repeat(500)).len(), MAX_VALUE_CHARS);
        assert!(
            !property::CACHED.contains(&30045) && !property::DIALOG.contains(&30045),
            "the value is never in the cache request"
        );
    }
    #[test]
    fn background_refuses_focus_stealing_actions() {
        // #747: in Background mode, Focus and Press-on-a-field (which plans
        // to Focus) would steal the foreground window. Refuse recoverably.
        let button = UiaElement {
            control_type: control::BUTTON,
            patterns: Patterns {
                invoke: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let field = UiaElement {
            control_type: control::EDIT,
            patterns: Patterns {
                value: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let err = plan_act(&button, &AxAction::Focus, None, true).unwrap_err();
        assert!(err.starts_with("background_focus"), "{err}");
        let err = plan_act(&field, &AxAction::Press, None, true).unwrap_err();
        assert!(err.starts_with("background_focus"), "{err}");
        // Invoke and SetValue still run in Background.
        assert_eq!(plan_act(&button, &AxAction::Press, None, true).unwrap(), UiaAct::Invoke);
        assert!(matches!(
            plan_act(&field, &AxAction::Insert("x".into()), Some(""), true).unwrap(),
            UiaAct::SetValue(_)
        ));
        // Drive mode (background=false) keeps Focus.
        assert_eq!(plan_act(&button, &AxAction::Focus, None, false).unwrap(), UiaAct::Focus);
    }

    const LIST: i32 = 50008;
    const TOOL_BAR: i32 = 50021;
    const GROUP: i32 = 50026;

    /// A cached element as its provider reports it, for `read_subtree`.
    #[derive(Default)]
    struct Fake {
        control_type: i32,
        name: String,
        offscreen: Option<bool>,
        password: bool,
        dialog: bool,
        rect: [i64; 4],
        children: Vec<Fake>,
    }

    impl Cached for &Fake {
        fn is_offscreen(&self) -> Option<bool> {
            self.offscreen
        }
        fn is_password(&self) -> bool {
            self.password
        }
        fn is_dialog(&self) -> bool {
            self.dialog
        }
        fn rect(&self) -> [i64; 4] {
            self.rect
        }
        fn children(&self) -> impl Iterator<Item = Self> {
            self.children.iter()
        }
    }

    /// An element in view.
    fn fake(control_type: i32, name: &str, rect: [i64; 4], children: Vec<Fake>) -> Fake {
        Fake {
            control_type,
            name: name.into(),
            offscreen: Some(false),
            rect,
            children,
            ..Default::default()
        }
    }

    /// Called offscreen by its provider, with all that is under it.
    fn out(mut e: Fake) -> Fake {
        e.offscreen = Some(true);
        e.children = e.children.into_iter().map(out).collect();
        e
    }

    /// One read of a window of pid 10, as the backend does it: what is kept,
    /// what the read used of its bounds, and which elements `read` was told
    /// are under a password field.
    fn read_fake(root: &Fake) -> (UiaElement, Budget, Vec<String>) {
        let (mut budget, mut under) = (Budget::default(), Vec::new());
        let e = read_subtree(
            &root,
            false,
            false,
            0,
            None,
            &mut budget,
            &mut |e: &&Fake, under_password| {
                if under_password {
                    under.push(e.name.clone());
                }
                UiaElement {
                    control_type: e.control_type,
                    name: e.name.clone(),
                    is_enabled: true,
                    is_password: e.password,
                    is_dialog: e.dialog,
                    process_id: 10,
                    rect: e.rect,
                    ..Default::default()
                }
            },
        )
        .expect("a window's root is always kept");
        (e, budget, under)
    }

    /// The table of one kept window, each row as "role title".
    fn listed(e: &UiaElement, frame: [u32; 2]) -> Vec<String> {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let (table, _) = element_table(&[to_ax(e, &|_| Some(99))], me, frame);
        table
            .iter()
            .map(|e| format!("{} {}", e.role, e.title.as_deref().unwrap_or_default()))
            .collect()
    }

    #[test]
    fn what_is_scrolled_or_collapsed_out_of_view_is_not_listed() {
        // A browser whose page is scrolled: the link "Pricing" is above the
        // page, so its rect lies over the address field. A closed combo box
        // has its options all the same, where its open list would be: over
        // the Send button.
        let options = fake(
            LIST,
            "Country",
            [120, 424, 200, 40],
            vec![
                fake(control::LIST_ITEM, "Albania", [120, 424, 200, 20], vec![]),
                fake(control::LIST_ITEM, "Belgium", [120, 444, 200, 20], vec![]),
            ],
        );
        let window = fake(
            control::WINDOW,
            "Example - Browser",
            [0, 0, 1280, 800],
            vec![
                fake(
                    TOOL_BAR,
                    "Toolbar",
                    [0, 30, 1280, 60],
                    vec![
                        fake(control::BUTTON, "Back", [8, 40, 32, 32], vec![]),
                        fake(control::EDIT, "Address and search bar", [100, 40, 900, 32], vec![]),
                    ],
                ),
                fake(
                    control::DOCUMENT,
                    "Example",
                    [0, 90, 1280, 710],
                    vec![
                        out(fake(control::HYPERLINK, "Pricing", [120, 50, 80, 20], vec![])),
                        fake(control::HYPERLINK, "Docs", [120, 300, 60, 20], vec![]),
                        fake(control::COMBO_BOX, "Country", [120, 400, 200, 24], vec![out(options)]),
                        fake(control::BUTTON, "Send", [120, 430, 80, 30], vec![]),
                    ],
                ),
            ],
        );
        let (e, budget, _) = read_fake(&window);
        assert_eq!(
            listed(&e, [1280, 800]),
            [
                "button Back",
                "field Address and search bar",
                "document Example",
                "link Docs",
                "combobox Country",
                "button Send"
            ]
        );
        assert_eq!(budget, Budget { kept: 8, seen: 12 });
    }

    #[test]
    fn a_long_list_scrolled_to_its_end_still_lists_what_is_in_view() {
        // 4000 rows, each with its text. The last ten show; the others are
        // scrolled out above the list, more of them than a read keeps. OK
        // comes after the list.
        let rows = (0..4000i64)
            .map(|i| {
                let (name, rect) = (format!("Row {i}"), [20, 100 + (i - 3990) * 20, 300, 20]);
                let row = fake(
                    control::LIST_ITEM,
                    &name,
                    rect,
                    vec![fake(control::TEXT, &name, rect, vec![])],
                );
                if i < 3990 { out(row) } else { row }
            })
            .collect();
        let window = fake(
            control::WINDOW,
            "Picker",
            [0, 0, 1280, 800],
            vec![
                fake(LIST, "Items", [20, 100, 300, 200], rows),
                fake(control::BUTTON, "OK", [1100, 740, 80, 30], vec![]),
            ],
        );
        let (e, budget, _) = read_fake(&window);
        let rows = listed(&e, [1280, 800]);
        let shown: Vec<_> = rows.iter().filter(|r| r.starts_with("row ")).collect();
        assert_eq!(
            (shown.len(), shown[0].as_str(), shown[9].as_str()),
            (10, "row Row 3990", "row Row 3999")
        );
        assert!(rows.iter().any(|r| r == "button OK"), "{rows:?}");
        // The 7980 elements out of view were looked at, and none was kept.
        assert_eq!(budget, Budget { kept: 23, seen: 8003 });
    }

    #[test]
    fn an_element_out_of_view_is_kept_for_what_is_in_view_under_it() {
        // A page header scrolled away, whose bar stays pinned to the top of
        // the page: the header says it is out of view, its bar says it is not.
        let header = Fake {
            offscreen: Some(true),
            ..fake(
                GROUP,
                "Header",
                [0, -200, 1280, 120],
                vec![
                    out(fake(control::HYPERLINK, "Old news", [20, -150, 80, 20], vec![])),
                    fake(
                        TOOL_BAR,
                        "Pinned bar",
                        [0, 90, 1280, 40],
                        vec![fake(control::HYPERLINK, "Home", [20, 100, 60, 20], vec![])],
                    ),
                ],
            )
        };
        let footer = fake(
            GROUP,
            "Footer",
            [0, 2000, 1280, 120],
            vec![fake(control::HYPERLINK, "Contact", [20, 2040, 80, 20], vec![])],
        );
        let window = fake(
            control::WINDOW,
            "Example - Browser",
            [0, 0, 1280, 800],
            vec![fake(
                control::DOCUMENT,
                "Example",
                [0, 90, 1280, 710],
                vec![header, out(footer)],
            )],
        );
        let (e, budget, _) = read_fake(&window);
        let names = |e: &UiaElement| e.children.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        let page = &e.children[0];
        assert_eq!(names(page), ["Header"]);
        assert_eq!(names(&page.children[0]), ["Pinned bar"]);
        assert_eq!(names(&page.children[0].children[0]), ["Home"]);
        assert_eq!(listed(&e, [1280, 800]), ["document Example", "link Home"]);
        assert_eq!(budget, Budget { kept: 5, seen: 8 });
    }

    #[test]
    fn an_element_called_offscreen_is_out_of_view_only_when_its_box_agrees() {
        // Chromium calls a control offscreen that has no size of its own, and
        // gives it the box of what holds it: the hidden checkbox of a drawn
        // switch, which is still what toggles it. Read as before.
        let checkbox = |name: &str, rect| out(fake(control::CHECK_BOX, name, rect, vec![]));
        // A menu opened beside its item is in view by itself: its rows are
        // judged against the menu's own box, not the item's.
        let menu = fake(
            LIST,
            "Products",
            [100, 130, 200, 300],
            vec![
                fake(control::HYPERLINK, "Tables", [100, 130, 200, 30], vec![]),
                out(fake(control::CHECK_BOX, "Only new", [100, 160, 200, 30], vec![])),
                out(fake(control::HYPERLINK, "Scrolled away", [100, 60, 200, 30], vec![])),
            ],
        );
        let page = fake(
            control::DOCUMENT,
            "Example",
            [0, 90, 1280, 710],
            vec![
                fake(control::MENU_ITEM, "Products", [100, 100, 80, 30], vec![menu]),
                fake(
                    GROUP,
                    "Dark mode",
                    [400, 300, 60, 34],
                    vec![checkbox("Dark mode", [400, 300, 60, 34])],
                ),
                // The same kind of switch further up the page, scrolled away with it.
                out(fake(
                    GROUP,
                    "Compact",
                    [400, -300, 60, 34],
                    vec![checkbox("Compact", [400, -300, 60, 34])],
                )),
                // Clipped to a line at the edge of the page: nothing of it shows.
                out(fake(control::HYPERLINK, "Clipped", [120, 90, 80, 1], vec![])),
            ],
        );
        let (e, budget, _) = read_fake(&fake(
            control::WINDOW,
            "Example - Browser",
            [0, 0, 1280, 800],
            vec![page],
        ));
        assert_eq!(
            listed(&e, [1280, 800]),
            [
                "document Example",
                "menuitem Products",
                "link Tables",
                "checkbox Only new",
                "checkbox Dark mode"
            ]
        );
        assert_eq!(budget, Budget { kept: 8, seen: 12 });
    }

    #[test]
    fn a_root_and_an_element_that_cannot_say_are_read_as_before() {
        let buttons = vec![
            Fake {
                offscreen: None,
                ..fake(control::BUTTON, "Cannot say", [10, 10, 80, 30], vec![])
            },
            fake(control::BUTTON, "Shown", [10, 50, 80, 30], vec![]),
            out(fake(control::BUTTON, "Scrolled away", [10, -40, 80, 30], vec![])),
        ];
        // A root is kept whatever it says of itself.
        let window = Fake {
            offscreen: Some(true),
            ..fake(control::WINDOW, "Window", [0, 0, 400, 300], buttons)
        };
        let (e, budget, _) = read_fake(&window);
        assert_eq!(listed(&e, [400, 300]), ["button Cannot say", "button Shown"]);
        assert_eq!(budget, Budget { kept: 3, seen: 4 });
        // With nothing in view under it, a root is kept alone: also a root
        // with no box (it bounds nothing, so a line under it is what is dropped).
        for (window, button) in [([0, 0, 400, 300], [10, -40, 80, 30]), ([0, 0, 0, 0], [10, 0, 80, 1])] {
            let away = fake(control::BUTTON, "Scrolled away", button, vec![]);
            let (e, budget, _) = read_fake(&out(fake(control::WINDOW, "Window", window, vec![away])));
            assert!(e.children.is_empty());
            assert_eq!(budget, Budget { kept: 1, seen: 2 });
        }
        // One that cannot say is kept even with its box out of view: only
        // an element that says it is offscreen is checked against the box.
        let unknown = Fake {
            offscreen: None,
            ..fake(control::BUTTON, "Cannot say, above", [10, -40, 80, 30], vec![])
        };
        let (e, budget, _) = read_fake(&fake(control::WINDOW, "Window", [0, 0, 400, 300], vec![unknown]));
        let names: Vec<&str> = e.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Cannot say, above"]);
        assert_eq!(budget, Budget { kept: 2, seen: 2 });
    }

    #[test]
    fn a_dialog_keeps_a_warning_scrolled_out_of_its_view_in_its_text() {
        // A web confirm (a pane UIA calls a dialog): its warning is scrolled
        // above the body, OK is in view. Main read all of it, so OK carried
        // the warning and the gate asked before OK; it still must. Also when
        // the dialog node itself is called offscreen and has no box.
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        for (offscreen, rect) in [(Some(false), [50, 50, 300, 200]), (Some(true), [0, 0, 0, 0])] {
            let body = fake(
                GROUP,
                "",
                [60, 80, 280, 100],
                vec![
                    out(fake(
                        control::TEXT,
                        "Delete 12 reports permanently.",
                        [60, 20, 200, 20],
                        vec![],
                    )),
                    fake(control::TEXT, "Press OK to go on.", [60, 90, 200, 20], vec![]),
                ],
            );
            let ok = fake(control::BUTTON, "OK", [60, 150, 50, 20], vec![]);
            let dialog = Fake {
                offscreen,
                dialog: true,
                ..fake(50033, "Confirm", rect, vec![body, ok]) // Pane
            };
            let (e, _, _) = read_fake(&fake(control::WINDOW, "Reports", [0, 0, 400, 300], vec![dialog]));
            let (table, _) = element_table(&[to_ax(&e, &|_| Some(99))], me, [400, 300]);
            let ok = table.iter().find(|r| r.title.as_deref() == Some("OK")).unwrap();
            assert_eq!(
                ok.dialog.as_deref(),
                Some("Confirm Delete 12 reports permanently. Press OK to go on."),
                "dialog offscreen {offscreen:?}"
            );
        }
        // Outside a dialog the same scrolled text is still not read.
        let body = fake(
            GROUP,
            "",
            [60, 80, 280, 100],
            vec![out(fake(control::TEXT, "Scrolled away", [60, 20, 200, 20], vec![]))],
        );
        let (e, _, _) = read_fake(&fake(control::WINDOW, "Reports", [0, 0, 400, 300], vec![body]));
        assert!(e.children.iter().all(|c| c.children.is_empty()));
    }

    #[test]
    fn what_is_under_a_password_field_is_still_told_so() {
        // `reads_value` never reads a value under a password element: also
        // when that element is out of view and kept for what is under it.
        let vault = Fake {
            password: true,
            offscreen: Some(true),
            ..fake(
                GROUP,
                "Vault",
                [0, 0, 0, 0],
                vec![fake(
                    control::EDIT,
                    "Pin",
                    [10, 10, 80, 30],
                    vec![fake(control::TEXT, "Hint", [10, 10, 80, 30], vec![])],
                )],
            )
        };
        let window = fake(
            control::WINDOW,
            "Window",
            [0, 0, 400, 300],
            vec![vault, fake(control::EDIT, "Name", [10, 50, 80, 30], vec![])],
        );
        let (e, _, under) = read_fake(&window);
        assert_eq!(under, ["Hint", "Pin"]);
        assert_eq!(listed(&e, [400, 300]), ["field Name"]);
    }

    #[test]
    fn a_read_ends_at_what_it_keeps_or_looks_at() {
        let buttons = |n: usize, y: i64| -> Vec<Fake> {
            (0..n)
                .map(|i| fake(control::BUTTON, &format!("Button {i}"), [0, y, 10, 10], vec![]))
                .collect()
        };
        // All in view: MAX_NODES are kept, as before.
        let wide = fake(control::WINDOW, "Wide", [0, 0, 10, 10], buttons(MAX_NODES + 500, 0));
        let (e, budget, _) = read_fake(&wide);
        assert_eq!(e.children.len(), MAX_NODES - 1);
        assert_eq!(
            budget,
            Budget {
                kept: MAX_NODES,
                seen: MAX_NODES
            }
        );
        // With one slot left, a pinned button and its hidden parent cannot
        // both fit. The next visible sibling can still use that slot.
        let mut children = buttons(MAX_NODES - 2, 0);
        children.push(Fake {
            offscreen: Some(true),
            ..fake(GROUP, "Scrolled", [0, -100, 10, 10], buttons(1, 0))
        });
        children.push(fake(control::BUTTON, "Last", [0, 0, 10, 10], vec![]));
        let (e, budget, _) = read_fake(&fake(control::WINDOW, "Full", [0, 0, 10, 10], children));
        assert_eq!(budget.kept, MAX_NODES);
        assert_eq!(e.children.last().unwrap().name, "Last");
        // All out of view: the read ends at MAX_SEEN, before the button after them.
        let mut children: Vec<Fake> = buttons(MAX_SEEN, -100).into_iter().map(out).collect();
        children.push(fake(control::BUTTON, "Last", [0, 0, 10, 10], vec![]));
        let (e, budget, _) = read_fake(&fake(control::WINDOW, "Long", [0, 0, 10, 10], children));
        assert!(e.children.is_empty());
        assert_eq!(
            budget,
            Budget {
                kept: 1,
                seen: MAX_SEEN
            }
        );
        // Deeper than MAX_DEPTH: cut there, as before.
        let mut deep = fake(GROUP, "Deepest", [0, 0, 10, 10], vec![]);
        for _ in 0..MAX_DEPTH + 5 {
            deep = fake(GROUP, "Group", [0, 0, 10, 10], vec![deep]);
        }
        assert_eq!(read_fake(&deep).1.kept, MAX_DEPTH + 1);
    }
}
