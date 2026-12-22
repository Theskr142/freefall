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
    /// A menu: an open popup when it is a top-level window of its own (see
    /// `layer`), but WPF's menu bar and a web page's role=menu are menus too.
    pub const MENU: i32 = 50009;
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

/// The layer an element opens on top of the app, for itself and everything
/// under it. The element table lists what is in it first, so a covered
/// control with the same name behind it is not taken for it.
/// - "menu": a menu that is a top-level window of its own, as an open popup
///   is (a context menu, a menu bar's drop-down). A menu inside a window is
///   never marked: it can be always on screen (WPF's menu bar, a web page's
///   role=menu).
/// - "dialog": a window that is modal (WindowPattern.IsModal: a message box,
///   a "Save changes?" prompt, a file dialog), unless it is a top-level
///   window with no owner window. That one is the app's own window (the main
///   window of a dialog-based app), not something open on top of it.
pub fn layer(e: &UiaElement) -> Option<&'static str> {
    match e.control_type {
        control::MENU if e.top_level => Some("menu"),
        control::WINDOW if e.is_modal && (e.owned || !e.top_level) => Some("dialog"),
        _ => None,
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
    pub const CLASS_NAME: i32 = 30012;
    /// WindowPattern.IsModal.
    pub const WINDOW_IS_MODAL: i32 = 30077;
    /// Windows 10 1809 and later; added to the cache request when the
    /// system knows it (an older one refuses the id).
    pub const IS_DIALOG: i32 = 30174;

    pub const NATIVE_WINDOW_HANDLE: i32 = 30020;
    pub const CACHED: [i32; 9] = [
        BOUNDING_RECTANGLE,
        PROCESS_ID,
        CONTROL_TYPE,
        NAME,
        IS_ENABLED,
        AUTOMATION_ID,
        HELP_TEXT,
        IS_PASSWORD,
        NATIVE_WINDOW_HANDLE,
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
    e.is_dialog || e.is_modal || (e.control_type == control::WINDOW && e.class_name == DIALOG_CLASS)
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

/// Each top-level window of the target is read as its own root, and UI
/// Automation may list an owned window (a dialog) below its owner as well,
/// so its controls would be read twice. Take out the copy below another
/// root, and keep the root.
///
/// Only a matching nonzero window handle identifies a copy. Keep both
/// reads if the standalone root is missing part of the nested tree or
/// would lose a readable control or its dialog context.
pub fn drop_nested_windows(roots: &mut [UiaElement], frame: [u32; 2]) {
    if roots.len() < 2 {
        return;
    }

    // element_table drops a control whose centre is outside the frame.
    // Even a one-pixel difference can cross that boundary.
    fn inside([x, y, w, h]: [i64; 4], frame: [u32; 2]) -> bool {
        (0..i64::from(frame[0])).contains(&x.saturating_add(w / 2))
            && (0..i64::from(frame[1])).contains(&y.saturating_add(h / 2))
    }

    fn covers(root: &UiaElement, copy: &UiaElement, frame: [u32; 2]) -> bool {
        // A count alone can mistake an unrelated extra node for a lost
        // control. Check each child in tree order, without reading values.
        if root.window != copy.window || root.process_id != copy.process_id || root.control_type != copy.control_type {
            return false;
        }
        if copy.is_password {
            return true; // Neither walk can see this part of the copy.
        }
        if root.is_password {
            return false;
        }
        // A matching handle identifies the window, but the standalone
        // read can lack a control's cached names or bounds. Require the
        // fields used by locate, including its one-pixel tolerance. Keep
        // conflicting enabled states ambiguous as well.
        root.name == copy.name
            && root.help_text == copy.help_text
            && root.automation_id == copy.automation_id
            && root.rect.iter().zip(copy.rect).all(|(a, b)| a.abs_diff(b) <= 1)
            && (!inside(copy.rect, frame) || inside(root.rect, frame))
            && root.is_enabled == copy.is_enabled
            && (!is_dialog(copy) || is_dialog(root))
            && root.children.len() >= copy.children.len()
            && root
                .children
                .iter()
                .zip(&copy.children)
                .all(|(r, c)| covers(r, c, frame))
    }

    // Decide on the original trees before pruning any of them. A dialog
    // under another dialog must give the same result in either root order.
    fn plan(e: &UiaElement, own: isize, roots: &[UiaElement], frame: [u32; 2], in_dialog: bool, keep: &mut Vec<bool>) {
        let in_dialog = in_dialog || is_dialog(e);
        for c in &e.children {
            // An unmarked or untitled child can inherit its enclosing
            // dialog's text. That context is absent from a separate root.
            let inherits = in_dialog && (c.is_password || !is_dialog(c) || c.name.trim().is_empty());
            let duplicate = c.window != 0 && c.window != own && !inherits && roots.iter().any(|r| covers(r, c, frame));
            keep.push(!duplicate);
            if !duplicate && !c.is_password {
                plan(c, own, roots, frame, in_dialog, keep);
            }
        }
    }
    fn prune(e: &mut UiaElement, keep: &mut impl Iterator<Item = bool>) {
        e.children.retain_mut(|c| {
            let retain = keep.next().unwrap_or(true);
            if retain && !c.is_password {
                prune(c, keep);
            }
            retain
        });
    }
    let mut keep = Vec::new();
    for r in roots.iter().filter(|r| !r.is_password) {
        plan(r, r.window, roots, frame, false, &mut keep);
    }
    let mut keep = keep.into_iter();
    for r in roots.iter_mut().filter(|r| !r.is_password) {
        prune(r, &mut keep);
    }
}

/// Whether a control with no element that reports the keyboard focus is one
/// box or button itself: a classic Win32 edit box, rich edit box or button.
/// Anything else can be a whole page or window drawn in one control.
pub fn takes_keys_itself(control_type: i32, class_name: &str) -> bool {
    match control_type {
        control::EDIT | control::BUTTON => true,
        control::DOCUMENT => class_name.to_ascii_lowercase().starts_with("richedit"),
        _ => false,
    }
}

/// How a box's whole text is read, for the check before an approved command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Typed {
    /// No box, or nothing of it may be read.
    No,
    Box,
    /// A document: only when a person can type in it.
    Document {
        boxes_inside: bool,
    },
}

pub fn typed(e: &UiaElement) -> Typed {
    fn boxes(e: &UiaElement) -> bool {
        let is_box = |c: &UiaElement| matches!(c.control_type, control::EDIT | control::DOCUMENT);
        e.children.iter().any(|c| is_box(c) || boxes(c))
    }
    match e.control_type {
        _ if e.is_password => Typed::No,
        control::EDIT | control::COMBO_BOX => Typed::Box,
        control::DOCUMENT => Typed::Document { boxes_inside: boxes(e) },
        _ => Typed::No,
    }
}

/// Bounds of one read, so a huge app cannot stall the session.
pub const MAX_NODES: usize = 3000;
pub const MAX_DEPTH: usize = 40;

/// Does the read leave out something under an element at `depth`, the
/// `nodes`-th read? `children`: how many it has, None when they cannot be listed.
pub fn leaves_out(depth: usize, nodes: usize, children: Option<usize>) -> bool {
    children.is_none_or(|n| n > 0 && (depth >= MAX_DEPTH || nodes + n > MAX_NODES))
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
    /// UIA_NativeWindowHandlePropertyId: the window this node is, 0 when it
    /// is not a window of its own or the handle is unknown.
    pub window: isize,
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
    /// The top-level window it was read from (HWND), 0 when unknown.
    pub top_window: isize,
    /// BoundingRectangle mapped to frame pixels by the backend.
    pub rect: [i64; 4],
    /// UIA_ClassNamePropertyId.
    pub class_name: String,
    /// UIA_IsDialogPropertyId.
    pub is_dialog: bool,
    /// UIA_WindowIsModalPropertyId.
    pub is_modal: bool,
    /// The root of a top-level window read by the backend.
    pub top_level: bool,
    /// The top-level window has an owner window (GW_OWNER).
    pub owned: bool,
    pub children: Vec<UiaElement>,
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
        layer: layer(e).map(str::to_string),
        window: (e.top_window != 0).then_some(e.top_window as i64),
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
/// role and names, same top-level window, rect within a pixel. None when it
/// is gone, and None when more than one control matches: twins cannot be told
/// apart, so neither is acted on.
pub fn locate<'a>(
    roots: &'a [UiaElement],
    el: &AxElement,
    start_time: &dyn Fn(u32) -> Option<u64>,
    target: TargetBinding,
) -> Option<&'a UiaElement> {
    /// Keeps the first match in `first` and returns the second, if any.
    fn walk<'a>(
        e: &'a UiaElement,
        el: &AxElement,
        start_time: &dyn Fn(u32) -> Option<u64>,
        target: TargetBinding,
        first: &mut Option<&'a UiaElement>,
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
            && n.window == el.window
            && (n.title.as_ref(), n.label.as_ref(), n.id.as_ref())
                == (el.title.as_ref(), el.label.as_ref(), el.id.as_ref())
            && close(n.rect[0], el.x)
            && close(n.rect[1], el.y)
            && close(n.rect[2], el.w)
            && close(n.rect[3], el.h)
        {
            if first.is_some() {
                return Some(e);
            }
            *first = Some(e);
        }
        e.children.iter().find_map(|c| walk(c, el, start_time, target, first))
    }
    let mut first = None;
    let twin = roots.iter().find_map(|r| walk(r, el, start_time, target, &mut first));
    if twin.is_some() { None } else { first }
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

/// The longest text a replace may overwrite. The planner sees a field on the
/// screen (and its first characters in the element list), so a longer text can
/// hold lines it never saw, which its new text would drop.
pub const REPLACE_LIMIT: usize = 2_000;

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
            AxAction::Insert(_) | AxAction::Replace(_) => false,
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
            UiaAct::SetValue(format!("{current}{}", crlf(text)))
        }
        AxAction::Replace(text) if p.value => {
            let current = current.ok_or("bad_command: could not read the current field value")?;
            if current.chars().count() > REPLACE_LIMIT {
                return Err(format!(
                    "replace_too_long: the field holds more than {REPLACE_LIMIT} characters; nothing was changed"
                ));
            }
            UiaAct::SetValue(crlf(text))
        }
        AxAction::Insert(_) | AxAction::Replace(_) => return Err("bad_command: element takes no text".into()),
    })
}

/// A classic text box shows a line break only for CR LF.
fn crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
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
    fn an_open_modal_window_or_menu_is_listed_first_and_marked() {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let start = |pid: u32| (pid == 10).then_some(99);
        let el = |control_type, name: &str, rect, children| UiaElement {
            control_type,
            name: name.into(),
            is_enabled: true,
            process_id: 10,
            rect,
            children,
            ..Default::default()
        };
        let toolbar = vec![
            el(control::BUTTON, "Save", [20, 40, 90, 26], vec![]),
            el(control::BUTTON, "Delete", [120, 40, 90, 26], vec![]),
        ];
        // WinAx::tree reads the target's top-level windows topmost first:
        // a modal prompt the main window owns, over the main window.
        let top = |mut e: UiaElement, owned| {
            e.top_level = true;
            e.owned = owned;
            e
        };
        let mut prompt = top(
            el(
                control::WINDOW,
                "Save changes?",
                [440, 220, 400, 180],
                vec![
                    el(control::BUTTON, "Save", [460, 300, 90, 26], vec![]),
                    el(control::BUTTON, "Don't Save", [560, 300, 90, 26], vec![]),
                ],
            ),
            true,
        );
        prompt.is_modal = true;
        let main = top(el(control::WINDOW, "Report", [0, 0, 1280, 800], toolbar.clone()), false);
        let rows = |roots: &[UiaElement]| {
            let nodes: Vec<_> = roots.iter().map(|r| to_ax(r, &start)).collect();
            element_table(&nodes, me, [1280, 800])
                .0
                .into_iter()
                .map(|e| (e.title.unwrap(), e.layer, e.y))
                .collect::<Vec<_>>()
        };
        let dialog = Some("dialog".to_string());
        assert_eq!(
            rows(&[prompt.clone(), main.clone()]),
            vec![
                ("Save".into(), dialog.clone(), 300),
                ("Don't Save".into(), dialog, 300),
                ("Save".into(), None, 40),
                ("Delete".into(), None, 40),
            ]
        );
        // The same modal window with no owner window is an app's own window
        // (a dialog-based app), and one that is not modal is a palette:
        // nothing is marked either way.
        prompt.owned = false;
        assert!(
            rows(&[prompt.clone(), main.clone()])
                .iter()
                .all(|(_, l, _)| l.is_none())
        );
        prompt.owned = true;
        prompt.is_modal = false;
        assert!(rows(&[prompt, main.clone()]).iter().all(|(_, l, _)| l.is_none()));

        // A context menu (a top-level popup) over a same-named button behind it.
        let menu = top(
            el(
                control::MENU,
                "Context",
                [300, 200, 160, 60],
                vec![
                    el(control::MENU_ITEM, "Copy", [300, 205, 160, 24], vec![]),
                    el(control::MENU_ITEM, "Delete", [300, 235, 160, 24], vec![]),
                ],
            ),
            true,
        );
        let menu_layer = Some("menu".to_string());
        assert_eq!(
            rows(&[menu, main])[..3],
            [
                ("Copy".into(), menu_layer.clone(), 205),
                ("Delete".into(), menu_layer, 235),
                ("Save".into(), None, 40),
            ]
        );
    }

    #[test]
    fn a_menu_inside_a_window_is_never_taken_for_an_open_one() {
        let me = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let start = |pid: u32| (pid == 10).then_some(99);
        let el = |control_type, name: &str, rect, children| UiaElement {
            control_type,
            name: name.into(),
            is_enabled: true,
            process_id: 10,
            rect,
            children,
            ..Default::default()
        };
        let item = |name: &str, x| el(control::MENU_ITEM, name, [x, 0, 50, 22], vec![]);
        // A WPF window with no menu open: its menu bar is a Menu, not a
        // MenuBar; a toolbar under it; a page with a role=menu nav in it.
        let mut window = el(
            control::WINDOW,
            "Report",
            [0, 0, 1280, 800],
            vec![
                el(
                    control::MENU,
                    "",
                    [0, 0, 1280, 22],
                    vec![item("File", 0), item("Edit", 50), item("View", 100)],
                ),
                el(control::BUTTON, "Save", [0, 30, 60, 26], vec![]),
                el(control::BUTTON, "View", [70, 30, 60, 26], vec![]),
                el(
                    control::DOCUMENT,
                    "Page",
                    [0, 60, 1280, 740],
                    vec![el(
                        control::MENU,
                        "Site",
                        [0, 70, 200, 30],
                        vec![el(control::MENU_ITEM, "Home", [0, 70, 80, 30], vec![])],
                    )],
                ),
            ],
        );
        window.top_level = true;
        let rows = |w: &UiaElement| {
            element_table(&[to_ax(w, &start)], me, [1280, 800])
                .0
                .into_iter()
                .map(|e| (e.title.unwrap(), e.layer))
                .collect::<Vec<_>>()
        };
        let names = |r: &[(String, Option<String>)]| r.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>();
        let table = rows(&window);
        assert!(table.iter().all(|(_, l)| l.is_none()), "nothing is open: {table:?}");
        // Reading order, as without layers: the bar's View, then the toolbar's.
        assert_eq!(names(&table), ["File", "Edit", "View", "Save", "View", "Page", "Home"]);

        // A modal window inside the window (an in-app dialog) is open on top.
        let mut sheet = el(
            control::WINDOW,
            "Rename",
            [400, 300, 300, 120],
            vec![el(control::BUTTON, "Save", [420, 380, 80, 26], vec![])],
        );
        sheet.is_modal = true;
        window.children.push(sheet);
        let table = rows(&window);
        assert_eq!(table[0], ("Save".into(), Some("dialog".into())), "{table:?}");
        assert!(table[1..].iter().all(|(_, l)| l.is_none()), "{table:?}");
    }

    #[test]
    fn only_open_menus_and_modal_dialogs_open_a_layer() {
        let at = |control_type, is_modal, top_level, owned| {
            layer(&UiaElement {
                control_type,
                is_modal,
                top_level,
                owned,
                ..Default::default()
            })
        };
        // A popup menu is a top-level window of its own; one inside a window is not open.
        assert_eq!(at(control::MENU, false, true, false), Some("menu"));
        assert_eq!(at(control::MENU, false, true, true), Some("menu"));
        assert_eq!(at(control::MENU, false, false, false), None);
        // A modal window: owned at the top level, or inside a window.
        assert_eq!(at(control::WINDOW, true, true, true), Some("dialog"));
        assert_eq!(at(control::WINDOW, true, false, false), Some("dialog"));
        assert_eq!(at(control::WINDOW, true, true, false), None, "an app's own window");
        assert_eq!(at(control::WINDOW, false, true, true), None);
        assert_eq!(at(control::BUTTON, true, true, true), None);
        assert_eq!(at(control::MENU_ITEM, false, true, false), None);
        assert_eq!(role(control::MENU), "group", "the menu itself is never a row");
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
    fn locate_picks_neither_of_two_twins() {
        let (window, me) = fixture();
        let start = |pid: u32| (pid == 10).then_some(99);
        let (table, _) = element_table(&[to_ax(&window, &start)], me, [400, 300]);
        let button = table.iter().find(|e| e.role == "button").unwrap();
        let found = |roots: &[UiaElement]| locate(roots, button, &start, me).map(|e| e.handle);
        // A copy of the button with another handle, placed before or after it.
        let twin = |change: &dyn Fn(&mut UiaElement)| {
            let mut t = window.children[2].clone();
            t.handle = 7;
            change(&mut t);
            t
        };
        let with = |t: UiaElement, first: bool| {
            let mut w = window.clone();
            w.children.insert(if first { 0 } else { w.children.len() }, t);
            w
        };
        assert_eq!(found(std::slice::from_ref(&window)), Some(2));
        let same: [&dyn Fn(&mut UiaElement); 3] = [
            &|_| {},
            &|t| t.is_enabled = false,
            // One pixel apart is inside the tolerance.
            &|t| t.rect[0] += 1,
        ];
        for change in same {
            for first in [false, true] {
                assert_eq!(found(&[with(twin(change), first)]), None);
            }
        }
        // A twin inside the match, and one under another root.
        let mut nested = window.clone();
        nested.children[2].children.push(twin(&|_| {}));
        assert_eq!(found(&[nested]), None);
        assert_eq!(found(&[window.clone(), twin(&|_| {})]), None);
        assert_eq!(found(&[twin(&|_| {}), window.clone()]), None);
        // Controls: whatever tells the two apart, or keeps the copy out of
        // the walk, leaves the one button.
        let apart: [&dyn Fn(&mut UiaElement); 7] = [
            &|t| t.rect[0] += 2,
            &|t| t.automation_id = "other".into(),
            &|t| t.name = "Press me too".into(),
            &|t| t.help_text = "Help".into(),
            &|t| t.control_type = control::EDIT,
            &|t| t.is_password = true,
            &|t| t.process_id = 11,
        ];
        for change in apart {
            for first in [false, true] {
                assert_eq!(found(&[with(twin(change), first)]), Some(2));
            }
        }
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
    fn a_replace_never_overwrites_a_text_too_long_to_have_been_seen() {
        let (window, _) = fixture();
        let field = &window.children[1];
        let replace = AxAction::Replace("new".into());
        for old in [String::new(), "old".into(), "é".repeat(REPLACE_LIMIT)] {
            let act = plan_act(field, &replace, Some(&old), true).unwrap();
            assert_eq!(act, UiaAct::SetValue("new".into()));
        }
        let list = plan_act(field, &AxAction::Replace("milk\neggs".into()), Some("old"), true).unwrap();
        assert_eq!(list, UiaAct::SetValue("milk\r\neggs".into()));
        for old in ["é".repeat(REPLACE_LIMIT + 1), "a line\r\n".repeat(625)] {
            let err = plan_act(field, &replace, Some(&old), true).unwrap_err();
            assert!(err.starts_with("replace_too_long:"), "{err}");
        }
        // A text that could not be read may be a long one.
        assert!(plan_act(field, &replace, None, true).is_err());
        // Adding keeps the old text, so it has no such limit.
        let long = "a".repeat(5_000);
        let add = plan_act(field, &AxAction::Insert("b".into()), Some(&long), true).unwrap();
        assert_eq!(add, UiaAct::SetValue(format!("{long}b")));
    }

    #[test]
    fn locate_stays_in_the_window_the_element_was_read_from() {
        let (window, me) = fixture();
        let start = |_: u32| Some(me.start_time);
        // The same window layout twice, under two window handles.
        fn read_from(e: &UiaElement, top_window: isize, handles: usize) -> UiaElement {
            UiaElement {
                handle: e.handle + handles,
                top_window,
                children: e.children.iter().map(|c| read_from(c, top_window, handles)).collect(),
                ..e.clone()
            }
        }
        let (a, b) = (read_from(&window, 0xA0, 0), read_from(&window, 0xB0, 100));
        let (table, _) = element_table(&[to_ax(&a, &start)], me, [400, 300]);
        let button = table.iter().find(|e| e.role == "button").unwrap();
        assert_eq!(button.window, Some(0xA0));
        let found = |roots: &[UiaElement]| locate(roots, button, &start, me).map(|e| e.handle);
        let own = found(std::slice::from_ref(&a));
        assert!(own.is_some());
        assert_eq!(found(&[a.clone(), b.clone()]), own);
        assert_eq!(found(&[b.clone(), a]), own, "the other window came in front");
        assert_eq!(found(&[b]), None, "only the other window is left");
        assert_eq!(found(&[window]), None, "a read without a window handle");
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
        let list = AxAction::Insert("milk\neggs\r\nbread".into());
        assert_eq!(
            plan_act(field, &list, Some("Buy:\r\n"), true).unwrap(),
            UiaAct::SetValue("Buy:\r\nmilk\r\neggs\r\nbread".into())
        );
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
    fn a_box_below_the_last_level_read_is_noticed() {
        assert!(!leaves_out(MAX_DEPTH - 1, 100, Some(1)));
        assert!(leaves_out(MAX_DEPTH, 100, Some(1)), "one level too deep");
        assert!(!leaves_out(MAX_DEPTH, 100, Some(0)), "nothing below");
        assert!(leaves_out(3, 100, None), "its parts cannot be listed");
        assert!(!leaves_out(3, MAX_NODES - 2, Some(2)));
        assert!(leaves_out(3, MAX_NODES - 2, Some(3)));
    }
    #[test]
    fn keys_go_to_a_control_itself_only_when_it_is_one_box_or_button() {
        assert!(takes_keys_itself(control::EDIT, "Edit"));
        assert!(takes_keys_itself(control::BUTTON, "Button"));
        assert!(takes_keys_itself(control::DOCUMENT, "RICHEDIT50W"));
        assert!(!takes_keys_itself(control::DOCUMENT, "Chrome_RenderWidgetHostHWND"));
        assert!(!takes_keys_itself(control::WINDOW, "Chrome_WidgetWin_1"));
        assert!(!takes_keys_itself(50033, "InputSiteWindowClass"), "a pane");
    }
    #[test]
    fn whole_texts_are_read_from_boxes_and_documents_never_from_a_password() {
        let el = |control_type, is_password, children| UiaElement {
            control_type,
            is_password,
            children,
            ..Default::default()
        };
        let edit = || el(control::EDIT, false, vec![]);
        let inner = el(control::TEXT, false, vec![edit()]);
        assert_eq!(typed(&edit()), Typed::Box);
        assert_eq!(typed(&el(control::EDIT, true, vec![])), Typed::No);
        assert_eq!(typed(&el(control::BUTTON, false, vec![edit()])), Typed::No);
        for (children, boxes_inside) in [(vec![], false), (vec![inner], true)] {
            let page = el(control::DOCUMENT, false, children);
            assert_eq!(typed(&page), Typed::Document { boxes_inside });
        }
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

    const ME: TargetBinding = TargetBinding {
        pid: 10,
        start_time: 99,
    };

    /// A window of the target: `window` is its handle, 0 when unknown.
    fn win(window: isize, name: &str, children: Vec<UiaElement>) -> UiaElement {
        UiaElement {
            window,
            control_type: control::WINDOW,
            name: name.into(),
            is_enabled: true,
            process_id: ME.pid,
            rect: [0, 0, 400, 300],
            children,
            ..Default::default()
        }
    }

    /// A "Save" button; `handle` tells one read of it from another.
    fn save(handle: usize) -> UiaElement {
        UiaElement {
            handle,
            control_type: control::BUTTON,
            name: "Save".into(),
            is_enabled: true,
            process_id: ME.pid,
            rect: [300, 250, 80, 30],
            ..Default::default()
        }
    }

    /// The handles of every "Save" read, in tree order.
    fn saves(roots: &[UiaElement]) -> Vec<usize> {
        fn walk(e: &UiaElement, out: &mut Vec<usize>) {
            if e.name == "Save" {
                out.push(e.handle);
            }
            e.children.iter().for_each(|c| walk(c, out));
        }
        let mut out = Vec::new();
        roots.iter().for_each(|r| walk(r, &mut out));
        out
    }

    /// The "Save" rows of the table, and the read that a lookup of the first one reaches.
    fn listed(roots: &[UiaElement]) -> (usize, Option<usize>) {
        let start = |_: u32| Some(ME.start_time);
        let nodes: Vec<_> = roots.iter().map(|r| to_ax(r, &start)).collect();
        let (table, _) = element_table(&nodes, ME, [400, 300]);
        let rows: Vec<_> = table.iter().filter(|e| e.title.as_deref() == Some("Save")).collect();
        let found = rows.first().and_then(|row| locate(roots, row, &start, ME));
        (rows.len(), found.map(|e| e.handle))
    }

    fn deduped(mut roots: Vec<UiaElement>) -> Vec<UiaElement> {
        drop_nested_windows(&mut roots, [400, 300]);
        roots
    }

    #[test]
    fn a_dialog_listed_under_its_owner_is_read_once() {
        let dialog = |handle| win(0xD1, "Save As", vec![save(handle)]);
        let owner = || win(0xA0, "Notes", vec![save(5), dialog(11)]);
        for owner_first in [true, false] {
            let roots = if owner_first {
                vec![owner(), dialog(21)]
            } else {
                vec![dialog(21), owner()]
            };
            // As read: the dialog's button twice, so a lookup picks neither.
            assert_eq!(saves(&roots).len(), 3);
            let roots = deduped(roots);
            // The copy under the owner is gone; both roots and the owner's own button stay.
            assert_eq!(roots.len(), 2, "no root is taken out");
            let mut left = saves(&roots);
            left.sort();
            assert_eq!(left, [5, 21]);
            let names: Vec<_> = roots.iter().map(|r| r.name.as_str()).collect();
            assert_eq!(
                names,
                if owner_first {
                    ["Notes", "Save As"]
                } else {
                    ["Save As", "Notes"]
                }
            );
        }
        // With only the dialog's button, the table has one row and the lookup reaches the root's read.
        let roots = vec![win(0xA0, "Notes", vec![dialog(11)]), dialog(21)];
        assert_eq!(listed(&roots), (2, None), "as read: twins");
        assert_eq!(listed(&deduped(roots)), (1, Some(21)));
        // A dialog of the dialog, listed under both: each window once.
        let inner = |handle| win(0xD2, "Confirm", vec![save(handle)]);
        let roots = deduped(vec![
            win(0xA0, "Notes", vec![win(0xD1, "Save As", vec![inner(1)])]),
            win(0xD1, "Save As", vec![inner(2)]),
            inner(3),
        ]);
        assert_eq!((roots.len(), saves(&roots)), (3, vec![3]));
    }

    #[test]
    fn the_remaining_save_button_keeps_its_dialog_context() {
        let message = UiaElement {
            control_type: control::TEXT,
            name: "Replace the existing file?".into(),
            process_id: ME.pid,
            ..Default::default()
        };
        let dialog = |handle| UiaElement {
            is_dialog: true,
            ..win(0xD1, "Save As", vec![message.clone(), save(handle)])
        };
        let roots = deduped(vec![win(0xA0, "Notes", vec![dialog(11)]), dialog(21)]);
        let nodes: Vec<_> = roots.iter().map(|r| to_ax(r, &|_| Some(ME.start_time))).collect();
        let (table, _) = element_table(&nodes, ME, [400, 300]);
        let mut buttons = table.iter().filter(|e| e.title.as_deref() == Some("Save"));
        assert_eq!(
            buttons.next().unwrap().dialog.as_deref(),
            Some("Save As Replace the existing file?")
        );
        assert!(buttons.next().is_none());
    }

    #[test]
    fn separate_windows_and_unknown_handles_are_never_merged() {
        let unchanged = |roots: Vec<UiaElement>| {
            let before = format!("{roots:?}");
            assert_eq!(format!("{:?}", deduped(roots)), before);
        };
        // One ordinary window, and a dialog read as its own root only.
        unchanged(vec![win(0xA0, "Notes", vec![save(1)])]);
        unchanged(vec![win(0xA0, "Notes", vec![]), win(0xD1, "Save As", vec![save(1)])]);
        // Two windows alike in title, role and frame are still two: twins, refused.
        let two = vec![win(0xA0, "Notes", vec![save(1)]), win(0xB0, "Notes", vec![save(2)])];
        assert_eq!(listed(&two), (2, None));
        unchanged(two);
        // The same text and frame under another handle is another window.
        unchanged(vec![
            win(0xA0, "Notes", vec![win(0xD2, "Save As", vec![save(1)])]),
            win(0xD1, "Save As", vec![save(2)]),
        ]);
        // Unknown handles (0) say nothing: on both roots, on the root, on the copy.
        for (root, copy) in [(0, 0), (0, 0xD1), (0xD1, 0)] {
            unchanged(vec![
                win(0, "Notes", vec![win(copy, "Save As", vec![save(1)])]),
                win(root, "Save As", vec![save(2)]),
            ]);
        }
        // A part of a window that reports its own window's handle stays.
        unchanged(vec![win(0xA0, "Notes", vec![win(0xA0, "Pane", vec![save(1)])])]);
    }

    #[test]
    fn a_partial_dialog_read_cannot_erase_the_message_on_a_button() {
        let message = UiaElement {
            control_type: control::TEXT,
            name: "Replace the existing file?".into(),
            process_id: ME.pid,
            ..Default::default()
        };
        let dialog = |handle| UiaElement {
            is_dialog: true,
            ..win(0xD1, "Save As", vec![message.clone(), save(handle)])
        };
        let owner = win(0xA0, "Notes", vec![dialog(11)]);
        let mut modal = dialog(21);
        modal.is_dialog = false;
        modal.is_modal = true;
        let mut unmarked = modal.clone();
        unmarked.is_modal = false;
        let mut untitled = dialog(21);
        untitled.name.clear();
        let mut silent = dialog(21);
        silent.children[0].name.clear();
        for owner_first in [true, false] {
            let pair = |root| {
                if owner_first {
                    deduped(vec![owner.clone(), root])
                } else {
                    deduped(vec![root, owner.clone()])
                }
            };
            // A different UIA property can still identify the same dialog.
            assert_eq!(listed(&pair(modal.clone())), (1, Some(21)));
            for root in [&unmarked, &untitled, &silent] {
                let roots = pair(root.clone());
                let nodes: Vec<_> = roots.iter().map(|r| to_ax(r, &|_| Some(ME.start_time))).collect();
                let (table, _) = element_table(&nodes, ME, [400, 300]);
                assert!(table.iter().any(|e| e.title.as_deref() == Some("Save")
                    && e.dialog.as_deref() == Some("Save As Replace the existing file?")));
                assert_eq!(listed(&roots), (2, None));
            }
        }
    }

    #[test]
    fn a_child_window_can_inherit_its_owners_dialog_text() {
        let panel = |handle| win(0xD1, "Options", vec![save(handle)]);
        let owner = UiaElement {
            class_name: DIALOG_CLASS.into(),
            ..win(0xA0, "Save As", vec![win(0, "Pane", vec![panel(11)])])
        };
        let roots = deduped(vec![owner, panel(21)]);
        let nodes: Vec<_> = roots.iter().map(|r| to_ax(r, &|_| Some(ME.start_time))).collect();
        let (table, _) = element_table(&nodes, ME, [400, 300]);
        assert!(
            table
                .iter()
                .any(|e| e.title.as_deref() == Some("Save") && e.dialog.as_deref() == Some("Save As"))
        );
        assert_eq!(listed(&roots), (2, None));
    }

    #[test]
    fn a_standalone_read_must_preserve_the_controls_identity() {
        let button = |handle| UiaElement {
            help_text: "Save the file".into(),
            automation_id: "save".into(),
            ..save(handle)
        };
        let dialog = |button| win(0xD1, "Save As", vec![button]);
        let owner = win(0xA0, "Notes", vec![dialog(button(11))]);
        let start = |_: u32| Some(ME.start_time);
        let nodes = [to_ax(&owner, &start)];
        let (table, _) = element_table(&nodes, ME, [400, 300]);
        let original = &table[0];

        for owner_first in [true, false] {
            let pair = |button| {
                let root = dialog(button);
                if owner_first {
                    deduped(vec![owner.clone(), root])
                } else {
                    deduped(vec![root, owner.clone()])
                }
            };
            let found = |roots: &[UiaElement]| locate(roots, original, &start, ME).map(|e| e.handle);
            let mut close = button(21);
            close.rect[0] += 1;
            assert_eq!(found(&pair(close)), Some(21));

            let changes: [fn(&mut UiaElement); 6] = [
                |e| e.name.clear(),
                |e| e.help_text.clear(),
                |e| e.automation_id.clear(),
                |e| e.name = "Discard".into(),
                |e| e.rect[0] += 2,
                |e| e.rect[2] -= 2,
            ];
            for change in changes {
                let mut other = button(21);
                change(&mut other);
                let roots = pair(other);
                assert_eq!(found(&roots), Some(11));
                let nodes: Vec<_> = roots.iter().map(|r| to_ax(r, &start)).collect();
                let (table, _) = element_table(&nodes, ME, [400, 300]);
                assert!(table.iter().any(|row| row.title == original.title
                    && row.label == original.label
                    && row.id == original.id
                    && row.x == original.x
                    && row.w == original.w));
            }
            // An enabled-state disagreement cannot pick a winner by itself.
            let mut disabled = button(21);
            disabled.is_enabled = false;
            assert_eq!(listed(&pair(disabled)), (2, None));
        }
    }

    #[test]
    fn a_one_pixel_shift_cannot_remove_the_only_button_inside_the_frame() {
        let dialog = |handle, x| {
            let mut button = save(handle);
            button.rect[0] = x;
            win(0xD1, "Save As", vec![button])
        };
        // The 80-pixel button's centre moves from 399 to 400 in a 400-wide frame.
        let owner = win(0xA0, "Notes", vec![dialog(11, 359)]);
        let roots = vec![owner, dialog(21, 360)];
        assert_eq!(listed(&roots), (1, None));
        assert_eq!(listed(&deduped(roots)), (1, None));
    }

    #[test]
    fn filtered_dialog_reads_do_not_replace_readable_controls() {
        let dialog = |handle| win(0xD1, "Save As", vec![save(handle)]);
        let owner = win(0xA0, "Notes", vec![dialog(11)]);
        for owner_first in [true, false] {
            let pair = |root| {
                if owner_first {
                    vec![owner.clone(), root]
                } else {
                    vec![root, owner.clone()]
                }
            };
            assert_eq!(listed(&deduped(pair(dialog(21)))), (1, Some(21)));

            let mut protected = dialog(21);
            protected.is_password = true;
            assert_eq!(listed(&deduped(pair(protected))), (1, Some(11)));

            // A missing cached password flag hides the whole subtree. A
            // missing or foreign process id also keeps it out of the table.
            for at_root in [true, false] {
                for (secure, pid) in [(true, ME.pid), (false, 0), (false, ME.pid + 1)] {
                    let mut root = dialog(21);
                    let node = if at_root { &mut root } else { &mut root.children[0] };
                    node.is_password = secure;
                    node.process_id = pid;
                    // An unrelated extra control cannot make up for the filtered one.
                    root.children.push(win(0, "Folders", vec![]));
                    let roots = pair(root);
                    assert_eq!(listed(&roots), (1, Some(11)));
                    assert_eq!(listed(&deduped(roots)), (1, Some(11)));
                }
            }
        }
    }

    #[test]
    fn the_only_readable_copy_is_never_taken_out() {
        let full = |handle| win(0xD1, "Save As", vec![save(handle), win(0, "Folders", vec![])]);
        let cut = || win(0xD1, "Save As", vec![]);
        // The dialog's own root is missing: what the owner lists is all there is.
        let roots = deduped(vec![win(0xA0, "Notes", vec![full(11)])]);
        assert_eq!(saves(&roots), [11]);
        // Its root was cut short: the fuller copy under the owner stays, and so does the root.
        for owner_first in [true, false] {
            let owner = win(0xA0, "Notes", vec![full(11)]);
            let roots = deduped(if owner_first {
                vec![owner, cut()]
            } else {
                vec![cut(), owner]
            });
            assert_eq!((roots.len(), saves(&roots)), (2, vec![11]));
            assert_eq!(listed(&roots), (1, Some(11)));
        }
        // The copy under the owner was the one cut short: the full root stays.
        let roots = deduped(vec![win(0xA0, "Notes", vec![cut()]), full(21)]);
        assert_eq!((roots.len(), saves(&roots)), (2, vec![21]));
        assert!(roots[0].children.is_empty());
    }
}
