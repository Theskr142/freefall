//! UI Automation elements to the core's normalized accessibility nodes. Pure:
//! the real backend reads these fields with IUIAutomation (cached properties,
//! a cache request scoped to the target's top-level windows) and hands them
//! here, so the mapping and the privacy rules are tested on any OS.

use std::collections::HashMap;

use freefall_client_core::backend::AxAction;
use freefall_client_core::privacy::{AxNode, MAX_VALUE_CHARS, TargetBinding};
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
    pub const IS_OFFSCREEN: i32 = 30022;
    pub const CLASS_NAME: i32 = 30012;
    /// WindowPattern.IsModal.
    pub const WINDOW_IS_MODAL: i32 = 30077;
    /// Windows 10 1809 and later; added to the cache request when the
    /// system knows it (an older one refuses the id).
    pub const IS_DIALOG: i32 = 30174;

    pub const NATIVE_WINDOW_HANDLE: i32 = 30020;
    pub const CACHED: [i32; 10] = [
        BOUNDING_RECTANGLE,
        PROCESS_ID,
        CONTROL_TYPE,
        NAME,
        IS_ENABLED,
        AUTOMATION_ID,
        HELP_TEXT,
        IS_PASSWORD,
        IS_OFFSCREEN,
        NATIVE_WINDOW_HANDLE,
    ];

    /// Cached too, each only when the system accepts it: they tell a dialog
    /// (`uia::is_dialog`), and an unknown one reads as "not a dialog".
    pub const DIALOG: [i32; 3] = [CLASS_NAME, WINDOW_IS_MODAL, IS_DIALOG];

    /// TogglePattern.ToggleState.
    pub const TOGGLE_STATE: i32 = 30086;
    /// SelectionItemPattern.IsSelected.
    pub const IS_SELECTED: i32 = 30079;
    /// Cached too: whether a switch is on (`uia::state`).
    pub const STATE: [i32; 2] = [TOGGLE_STATE, IS_SELECTED];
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

/// Is the value of this element read for the table? Text fields and combo
/// boxes only, never a password field, never anything under one.
pub fn reads_value(control_type: i32, is_password: bool, under_password: bool) -> bool {
    !is_password && !under_password && matches!(control_type, control::EDIT | control::COMBO_BOX)
}

/// One column of a file in File Explorer: an edit field inside the file's list
/// item, UISmartProperty for the name in the Content view (search results). It
/// is not a text box: typing into the name renames the file, and the box for
/// that has a class of its own beside the files.
fn is_file_column(row: &UiaElement, e: &UiaElement) -> bool {
    row.control_type == control::LIST_ITEM
        && e.control_type == control::EDIT
        && matches!(e.class_name.as_str(), "UIProperty" | "UISmartProperty")
        && e.process_id == row.process_id
}

/// What the columns of a file say beside its name: "12/22/2026 3:05 AM, Text
/// Document, 1 KB". None: no such columns.
fn file_columns(row: &UiaElement) -> Option<String> {
    let columns = row.children.iter().filter(|c| is_file_column(row, c));
    let says: Vec<String> = columns
        .filter(|c| c.automation_id != "System.ItemNameDisplay" && !c.is_password)
        .filter_map(|c| c.value.as_deref())
        // Explorer puts marks for the writing direction into its dates.
        .map(|v| v.replace(['\u{200e}', '\u{200f}'], ""))
        .filter(|v| !v.trim().is_empty())
        .collect();
    (!says.is_empty()).then(|| clip_value(&says.join(", ")))
}

/// Signs, not words: Live finds a control by its value too, and "Office" is not
/// the switch that is "off", nor "Page 1" the tab that is "1".
const ON: &str = "[✓]";
const OFF: &str = "[ ]";
const MIXED: &str = "[-]";

/// What a checkbox, switch, radio button or tab shows by a mark, which is
/// easily missed in a scaled-down picture: [`ON`], [`OFF`] or [`MIXED`]. A tab
/// says it only when it is the open one. None: the element has no such state,
/// or does not tell it.
fn state(e: &UiaElement) -> Option<&'static str> {
    match (e.control_type, e.toggle, e.selected) {
        (_, Some(0), _) | (control::RADIO_BUTTON, None, Some(false)) => Some(OFF),
        (_, Some(1), _) | (control::RADIO_BUTTON | control::TAB_ITEM, None, Some(true)) => Some(ON),
        (_, Some(2), _) => Some(MIXED),
        _ => None,
    }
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

/// The control patterns an element supports, asked at act time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Patterns {
    pub invoke: bool,
    pub toggle: bool,
    pub selection_item: bool,
    pub expand_collapse: bool,
    pub value: bool,
    /// RangeValuePattern, or a classic slider: set to a number.
    pub range: bool,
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
    /// TogglePattern.ToggleState: 0 off, 1 on, 2 in between. None: no toggle.
    pub toggle: Option<i32>,
    /// SelectionItemPattern.IsSelected. None: nothing to select.
    pub selected: Option<bool>,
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
    /// On the root of a window that is not the app's window in front
    /// (`winlist::other_windows`): its title.
    pub other_window: Option<String>,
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
    /// Something was left out at one of the bounds or at MAX_DEPTH.
    pub cut: bool,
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
    let under = under_password || e.is_password();
    let dialog = under_dialog || e.is_dialog();
    let view = if in_view { narrow(view, rect) } else { view };
    for c in e.children() {
        if depth >= MAX_DEPTH || budget.spent() {
            budget.cut = true;
            break;
        }
        children.extend(read_subtree(&c, under, dialog, depth + 1, view, budget, read));
    }
    if !in_view && children.is_empty() {
        budget.kept -= 1;
        return None;
    }
    let mut out = read(e, under_password);
    out.children = children;
    name_list_arrow(&mut out);
    Some(out)
}

fn non_empty(s: &str) -> Option<&str> {
    (!s.trim().is_empty()).then_some(s)
}

/// The top-level window an element was read from; None when that is not known.
fn top_window(e: &UiaElement) -> Option<i64> {
    (e.top_window != 0).then_some(e.top_window as i64)
}

/// What tells an element from every other one: its runtime id, place and name,
/// as an app may give two controls the same id. An empty id: not known.
type Key = (Vec<i32>, [i64; 4], String);

/// Each window of the app is read as a root of its own. An open menu or dialog
/// often sits below the window it belongs to as well, and Firefox answers for
/// its menu with a part of the page too, so a control can come twice. List it
/// once. A copy goes only when another one stays, so nothing gets lost: the one
/// that lies inside its own window, else the first. `id` answers the runtime id
/// of an element by its handle.
pub fn list_once(roots: &mut Vec<UiaElement>, id: &dyn Fn(usize) -> Vec<i32>) {
    if roots.len() < 2 {
        return;
    }
    fn within([x, y, w, h]: [i64; 4], [a, b, c, d]: [i64; 4]) -> bool {
        // A menu's window may not say where it is.
        c <= 0 || d <= 0 || x >= a && y >= b && x + w <= a + c && y + h <= b + d
    }
    /// `keys`: by handle. `stays`: the handle of the copy that stays, and
    /// whether it lies inside its window.
    fn note(
        e: &UiaElement,
        window: [i64; 4],
        id: &dyn Fn(usize) -> Vec<i32>,
        keys: &mut HashMap<usize, Key>,
        stays: &mut HashMap<Key, (usize, bool)>,
    ) {
        let (key, inside) = ((id(e.handle), e.rect, e.name.clone()), within(e.rect, window));
        if !key.0.is_empty() {
            let stay = stays.entry(key.clone()).or_insert((e.handle, inside));
            if inside && !stay.1 {
                *stay = (e.handle, true);
            }
            keys.insert(e.handle, key);
        }
        // Nothing below a password field is ever listed.
        if !e.is_password {
            for c in &e.children {
                note(c, window, id, keys, stays);
            }
        }
    }
    fn stays_here(e: &mut UiaElement, keys: &HashMap<usize, Key>, stays: &HashMap<Key, (usize, bool)>) -> bool {
        e.children.retain_mut(|c| stays_here(c, keys, stays));
        !e.children.is_empty() || keys.get(&e.handle).is_none_or(|k| stays[k].0 == e.handle)
    }
    let (mut keys, mut stays) = (HashMap::new(), HashMap::new());
    for r in roots.iter() {
        note(r, r.rect, id, &mut keys, &mut stays);
    }
    roots.retain_mut(|r| stays_here(r, &keys, &stays));
}

/// The controls of a window that process `helper` opened for the app count as
/// the app's own (`winlist::opener`).
pub fn adopt(e: &mut UiaElement, helper: u32, app: u32) {
    if e.process_id == helper {
        e.process_id = app;
    }
    for c in &mut e.children {
        adopt(c, helper, app);
    }
}

/// `start_time` answers the start time of a pid (GetProcessTimes), so each
/// node carries the app instance it belongs to and the core can drop nodes
/// of any other process.
pub fn to_ax(e: &UiaElement, start_time: &dyn Fn(u32) -> Option<u64>) -> AxNode {
    AxNode {
        role: role(e.control_type).to_string(),
        title: non_empty(&e.name).map(str::to_owned),
        label: non_empty(&e.help_text).map(str::to_owned),
        placeholder: None,
        id: non_empty(&e.automation_id).map(str::to_owned),
        value: match &e.value {
            _ if e.is_password => None,
            Some(text) => Some(text.clone()),
            None => file_columns(e).or_else(|| state(e).map(Into::into)),
        },
        enabled: e.is_enabled,
        secure: e.is_password,
        owner: start_time(e.process_id).map(|start_time| TargetBinding {
            pid: e.process_id,
            start_time,
        }),
        rect: e.rect,
        dialog: !e.is_password && is_dialog(e),
        layer: layer(e).map(str::to_string),
        window: top_window(e),
        other_window: e.other_window.clone(),
        children: if e.is_password {
            Vec::new()
        } else {
            let listed = e.children.iter().filter(|c| !is_file_column(e, c));
            listed.map(|c| to_ax(c, start_time)).collect()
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
        if e.is_password || e.process_id != target.pid || start_time(e.process_id) != Some(target.start_time) {
            return None;
        }
        // Borrow the same fields as to_ax. Cloning a candidate also copies its entire subtree.
        let close = |a: i64, b: i64| a.abs_diff(b) <= 1;
        if role(e.control_type) == el.role
            && top_window(e) == el.window
            && non_empty(&e.name) == el.title.as_deref()
            && non_empty(&e.help_text) == el.label.as_deref()
            && non_empty(&e.automation_id) == el.id.as_deref()
            && close(e.rect[0], el.x)
            && close(e.rect[1], el.y)
            && close(e.rect[2], el.w)
            && close(e.rect[3], el.h)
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

/// Windows calls the arrow of a drop-down list "Open", and "Close" while the
/// list is out: in a file dialog that makes three buttons "Open", and only the
/// last one opens the file. Say whose arrow it is: "File name: list".
pub fn name_list_arrow(e: &mut UiaElement) {
    if e.control_type != control::COMBO_BOX {
        return;
    }
    let whose = e.name.trim().trim_end_matches(':').trim_end();
    let name = if whose.is_empty() {
        "list".to_string()
    } else {
        format!("{whose}: list")
    };
    // A classic list, or the one of a program in Windows Forms. A button in the
    // list of a web page, such as "Clear", keeps its name.
    let class = e.class_name.to_ascii_lowercase();
    let classic = matches!(class.as_str(), "combobox" | "comboboxex32") || class.contains(".combobox.");
    let arrow = |c: &&mut UiaElement| {
        c.control_type == control::BUTTON && (c.automation_id == "DropDown" || classic && c.automation_id.is_empty())
    };
    for c in e.children.iter_mut().filter(arrow) {
        c.name.clone_from(&name);
    }
}

/// What a box shows after its text was replaced: an error when it kept the old
/// text or took only a part. A program may write it another way ("5" as "5.00").
pub fn took_text(before: &str, wanted: &str, shown: &str) -> Result<(), String> {
    let lines = |s: &str| s.replace("\r\n", "\n");
    let (before, wanted, shown) = (lines(before), lines(wanted), lines(shown));
    if shown == before && before != wanted {
        return Err("uia: act: the box did not take the text".into());
    }
    if shown != wanted && wanted.starts_with(&shown) {
        let old = if wanted.starts_with(&before) { &before } else { "" };
        let letters = |s: &str| s.chars().count().saturating_sub(old.chars().count());
        return Err(format!(
            "text sent, effect unknown: the box took only {} of {} letters",
            letters(&shown),
            letters(&wanted)
        ));
    }
    Ok(())
}

/// What the backend does through UI Automation for one action.
#[derive(Debug, Clone, PartialEq)]
pub enum UiaAct {
    Invoke,
    Toggle,
    Select,
    Expand,
    /// Only for a click by position on an open list or menu ([`crate::surface`]).
    Collapse,
    /// LegacyIAccessiblePattern.DoDefaultAction: the last press fallback.
    DefaultAction,
    Focus,
    /// ValuePattern.SetValue with the whole new value.
    SetValue(String),
    /// RangeValuePattern.SetValue: the slider or number box holds this number.
    SetRange(f64),
}

impl UiaAct {
    /// `observed.via` for the result.
    pub fn via(&self) -> &'static str {
        match self {
            UiaAct::Invoke
            | UiaAct::Toggle
            | UiaAct::Select
            | UiaAct::Expand
            | UiaAct::Collapse
            | UiaAct::DefaultAction => "ax-press",
            UiaAct::Focus => "ax-focus",
            UiaAct::SetValue(_) | UiaAct::SetRange(_) => "ax-value",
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
        // Before the text value: "3" after a "1" is 13, and a classic slider
        // accepts text and does not move.
        AxAction::Insert(text) if p.range && matches!(e.control_type, control::SLIDER | control::SPINNER) => {
            let number = text.trim().trim_end_matches('%').trim_end();
            let number = number.parse().ok().filter(|n: &f64| n.is_finite());
            UiaAct::SetRange(number.ok_or("value_refused: a slider or number box takes a plain number")?)
        }
        AxAction::Insert(text) if p.value => {
            let current = current.ok_or("bad_command: could not read the current field value")?;
            // The field can change again between the fresh UIA tree and this final read.
            if let Some(before) = &e.value
                && *before != clip_value(current)
            {
                return Err("stale_target".into());
            }
            // A classic text box shows a line break only for CR LF.
            let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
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
    fn a_control_is_found_in_the_window_it_was_listed_in() {
        let (ben, me) = fixture();
        let start = |pid: u32| (pid == 10).then_some(99);
        // Ann's window is the same one, exactly behind Ben's.
        fn in_window(mut e: UiaElement, top_window: isize, handles: usize) -> UiaElement {
            (e.top_window, e.handle) = (top_window, e.handle + handles);
            e.children = e
                .children
                .into_iter()
                .map(|c| in_window(c, top_window, handles))
                .collect();
            e
        }
        let mut ann = in_window(ben.clone(), 0xA0, 100);
        ann.other_window = Some("Ann - Chat".into());
        let ben = in_window(ben, 0xB0, 0);
        let roots = [ben, ann];
        let nodes: Vec<_> = roots.iter().map(|r| to_ax(r, &start)).collect();
        let (table, _) = element_table(&nodes, me, [1280, 800]);
        let found: Vec<_> = table
            .iter()
            .filter(|e| e.role == "button")
            .map(|e| (e.other_window.as_deref(), locate(&roots, e, &start, me).unwrap().handle))
            .collect();
        assert_eq!(found, [(None, 2), (Some("Ann - Chat"), 102)]);
        let hers = table.iter().find(|e| e.other_window.is_some()).unwrap();
        assert!(locate(&roots[..1], hers, &start, me).is_none(), "her window is gone");
    }

    #[test]
    fn a_box_that_keeps_its_text_or_cuts_the_new_one_is_said() {
        assert_eq!(took_text("a", "b", "b"), Ok(()));
        assert_eq!(took_text("a", "a", "a"), Ok(()));
        assert_eq!(took_text("a", "b\nc", "b\r\nc"), Ok(()));
        assert_eq!(took_text("", "5", "5.00"), Ok(()), "written another way");
        assert_eq!(took_text("a", "", ""), Ok(()));
        assert!(took_text("3", "5", "3").is_err());
        let cut = took_text("report", "report two shopping", "report two").unwrap_err();
        assert_eq!(cut, "text sent, effect unknown: the box took only 4 of 13 letters");
        let cut = took_text("old", "shopping", "shop").unwrap_err();
        assert_eq!(cut, "text sent, effect unknown: the box took only 4 of 8 letters");
    }

    #[test]
    fn the_arrow_of_a_drop_down_list_says_whose_it_is() {
        let name = |class: &str, list: &str, id: &str| {
            let mut e = UiaElement {
                control_type: control::COMBO_BOX,
                class_name: class.into(),
                name: list.into(),
                children: vec![UiaElement {
                    control_type: control::BUTTON,
                    name: "Open".into(),
                    automation_id: id.into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            name_list_arrow(&mut e);
            e.children.remove(0).name
        };
        assert_eq!(name("ComboBox", "File name:", ""), "File name: list");
        assert_eq!(name("WindowsForms10.COMBOBOX.app.0.1", "Size", ""), "Size: list");
        assert_eq!(name("ComboBox", "", ""), "list");
        assert_eq!(name("AppControlHost", "File name:", "DropDown"), "File name: list");
        assert_eq!(name("ComboBox", "Size", "help"), "Open");
        assert_eq!(name("search combobox", "Search", ""), "Open", "a web page's own button");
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
    fn password_field_keeps_its_identity_but_drops_its_value_and_children() {
        let (mut window, target) = fixture();
        let child = window.children[1].clone();
        let password = &mut window.children[0];
        // A provider may expose both a value and a plain edit under the password field.
        password.value = Some("synthetic".into());
        password.children.push(child);

        let tree = to_ax(&window, &|pid| (pid == target.pid).then_some(target.start_time));
        let raw = &tree.children[0];
        assert_eq!(raw.owner, Some(target));
        assert_eq!(raw.role, "field");
        assert!(raw.secure);
        assert!(raw.value.is_none());
        assert!(raw.children.is_empty());

        let (table, _) = element_table(&[tree], target, [400, 300]);
        let mut fields = table.iter().filter(|e| e.role == "field");
        assert_eq!(fields.next().and_then(|e| e.title.as_deref()), Some("Name"));
        assert!(fields.next().is_none());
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
    fn a_helper_process_window_is_listed_as_the_apps() {
        let (mut dialog, me) = fixture();
        // Opened by process 20 of the same program; 30 is somebody else.
        dialog.children[1].process_id = 30;
        let own = dialog.clone();
        for i in [0, 2] {
            dialog.children[i].process_id = 20;
        }
        dialog.process_id = 20;
        let start = |pid: u32| Some(if pid == me.pid { me.start_time } else { 5 });
        let listed = |e: &UiaElement| element_table(&[to_ax(e, &start)], me, [400, 300]).0;
        assert!(listed(&dialog).is_empty());
        adopt(&mut dialog, 20, me.pid);
        let titles: Vec<_> = listed(&dialog).into_iter().map(|e| e.title).collect();
        assert_eq!(titles, [Some("Press me".to_string())], "no password, nothing of 30");
        // The brain gets what it gets for the app's own dialog, so it asks
        // about the same things.
        assert_eq!(format!("{:?}", listed(&dialog)), format!("{:?}", listed(&own)));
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
    fn locate_checks_each_candidate_once_and_matches_table_names() {
        let (mut window, me) = fixture();
        let mut field = window.children.remove(1);
        field.name = " Search ".into();
        field.help_text = " \t\u{2003}".into();
        field.automation_id = "query".into();
        // Identical candidates under a password field and another process must be skipped.
        let mut secure = window.children.remove(0);
        secure.children.push(field.clone());
        let other = UiaElement {
            process_id: me.pid + 1,
            children: vec![field.clone()],
            ..Default::default()
        };
        window.children = vec![secure, other, field];
        let start = |_: u32| Some(me.start_time);
        let (mut table, _) = element_table(&[to_ax(&window, &start)], me, [400, 300]);
        assert_eq!(table.len(), 1);
        let mut key = table.pop().unwrap();
        assert_eq!(key.title.as_deref(), Some(" Search "));
        assert_eq!(key.label, None);
        let roots = &[window];
        let calls = std::cell::Cell::new(0);
        let probe = |pid| {
            assert_eq!(pid, me.pid);
            calls.set(calls.get() + 1);
            start(pid)
        };
        let found = locate(roots, &key, &probe, me).unwrap();
        assert!(std::ptr::eq(found, &roots[0].children[2]));
        assert_eq!(calls.get(), 2, "the window and the matching field");
        key.id = None;
        assert!(locate(roots, &key, &start, me).is_none());
    }

    #[test]
    fn locate_keeps_the_one_pixel_tolerance_without_signed_overflow() {
        let (mut window, me) = fixture();
        let start = |_: u32| Some(me.start_time);
        let (table, _) = element_table(&[to_ax(&window, &start)], me, [400, 300]);
        let mut button = table.into_iter().find(|e| e.role == "button").unwrap();
        window.children[2].rect[0] = i64::MIN;
        let roots = &[window];
        button.x = i64::MIN + 1;
        assert!(locate(roots, &button, &start, me).is_some());
        for x in [i64::MIN + 2, 0, i64::MAX] {
            button.x = x;
            assert!(locate(roots, &button, &start, me).is_none());
        }
    }

    #[test]
    fn insert_rechecks_the_visible_value_before_appending() {
        let (mut window, _) = fixture();
        let field = &mut window.children[1];
        let insert = AxAction::Insert("0".into());
        field.value = Some("1".into());
        assert_eq!(plan_act(field, &insert, Some("10"), true).unwrap_err(), "stale_target");
        assert_eq!(
            plan_act(field, &insert, Some("1"), true),
            Ok(UiaAct::SetValue("10".into()))
        );

        // The table clips by character. Append to the full text, including the unseen suffix.
        let long = "é".repeat(MAX_VALUE_CHARS + 1);
        field.value = Some(clip_value(&long));
        assert_eq!(
            plan_act(field, &insert, Some(&long), false),
            Ok(UiaAct::SetValue(format!("{long}0")))
        );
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
    fn a_slider_or_number_box_is_set_to_the_typed_number() {
        let mut slider = UiaElement {
            control_type: control::SLIDER,
            ..Default::default()
        };
        slider.patterns.range = true;
        // A classic slider also claims to take text: "0" and "8" must not become "08".
        slider.patterns.value = true;
        let set = |e: &UiaElement, text: &str| plan_act(e, &AxAction::Insert(text.into()), Some("0"), true);
        for kind in [control::SLIDER, control::SPINNER] {
            slider.control_type = kind;
            for (text, number) in [("8", 8.0), (" 40 %", 40.0), ("-2.5", -2.5)] {
                let act = set(&slider, text).unwrap();
                assert_eq!((act.via(), act), ("ax-value", UiaAct::SetRange(number)));
            }
            for text in ["loud", "", "inf", "NaN"] {
                assert!(set(&slider, text).is_err(), "{text}");
            }
        }
        // A text field keeps its text.
        slider.control_type = control::EDIT;
        assert_eq!(set(&slider, "8").unwrap(), UiaAct::SetValue("08".into()));
    }

    #[test]
    fn a_file_in_explorer_is_one_entry_with_its_columns() {
        let el = |control_type, name: &str, class: &str, value: Option<&str>, rect| UiaElement {
            control_type,
            name: name.into(),
            class_name: class.into(),
            value: value.map(Into::into),
            is_enabled: true,
            process_id: 42,
            rect,
            ..Default::default()
        };
        let columns = [
            ("System.ItemNameDisplay", "Name", "report 01"),
            (
                "System.DateModified",
                "Date modified",
                "\u{200e}12/\u{200e}22/\u{200e}2026 \u{200f}\u{200e}3:05 AM",
            ),
            ("System.ItemTypeText", "Type", "Text Document"),
            ("System.Size", "Size", "1 KB"),
        ];
        // As measured in the Details view: 31 files on the screen, each with
        // four such fields.
        let files = (0..31).map(|i| UiaElement {
            children: columns
                .iter()
                .map(|(id, name, value)| UiaElement {
                    automation_id: id.to_string(),
                    ..el(control::EDIT, name, "UIProperty", Some(value), [196, 28 * i, 200, 19])
                })
                .collect(),
            ..el(
                control::LIST_ITEM,
                &format!("report {i:02}"),
                "UIItem",
                None,
                [174, 28 * i, 598, 24],
            )
        });
        let mut list = el(control::WINDOW, "Items View", "UIItemsView", None, [170, 0, 600, 900]);
        list.children = files.collect();
        // The Content view: its name column has another class.
        let mut found = el(control::LIST_ITEM, "found", "UIItem", None, [174, 930, 598, 24]);
        found.children = vec![
            UiaElement {
                automation_id: "System.ItemNameDisplay".into(),
                ..el(
                    control::EDIT,
                    "Name",
                    "UISmartProperty",
                    Some("found"),
                    [196, 930, 200, 19],
                )
            },
            el(control::EDIT, "Size", "UIProperty", Some("2 KB"), [400, 930, 200, 19]),
        ];
        // A real text box in a row, and such a field outside a file, stay fields.
        let mut row = el(control::LIST_ITEM, "Task", "ListBoxItem", None, [174, 900, 598, 24]);
        row.children = vec![el(control::EDIT, "Note", "TextBox", Some("call"), [196, 900, 200, 19])];
        let loose = el(control::EDIT, "Tags", "UIProperty", Some("work"), [800, 0, 100, 19]);
        let start = |_| Some(1000);
        let target = TargetBinding {
            pid: 42,
            start_time: 1000,
        };
        let roots = [&list, &row, &found, &loose].map(|e| to_ax(e, &start));
        let (table, truncated) = element_table(&roots, target, [1920, 1080]);
        let has = |role: &str| -> Vec<_> {
            let of = table.iter().filter(|e| e.role == role);
            of.map(|e| (e.title.as_deref().unwrap(), e.value.as_deref())).collect()
        };
        let rows = has("row");
        assert_eq!((rows.len(), truncated), (33, false), "{rows:?}");
        let says = Some("12/22/2026 3:05 AM, Text Document, 1 KB");
        assert_eq!((rows[0], rows[30]), (("report 00", says), ("report 30", says)));
        assert_eq!(rows[31..], [("Task", None), ("found", Some("2 KB"))]);
        assert_eq!(has("field"), [("Tags", Some("work")), ("Note", Some("call"))]);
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
    fn the_table_says_whether_a_switch_is_on() {
        let shown = |control_type, toggle, selected| {
            let e = UiaElement {
                control_type,
                toggle,
                selected,
                ..Default::default()
            };
            to_ax(&e, &|_| None).value
        };
        for (toggle, says) in [(0, OFF), (1, ON), (2, MIXED)] {
            for kind in [control::CHECK_BOX, control::BUTTON, control::MENU_ITEM] {
                assert_eq!(shown(kind, Some(toggle), None).as_deref(), Some(says));
            }
        }
        assert_eq!(shown(control::CHECK_BOX, Some(9), None), None, "not a state we know");
        assert_eq!(shown(control::RADIO_BUTTON, None, Some(true)).as_deref(), Some(ON));
        assert_eq!(shown(control::RADIO_BUTTON, None, Some(false)).as_deref(), Some(OFF));
        assert_eq!(shown(control::TAB_ITEM, None, Some(true)).as_deref(), Some(ON));
        for (kind, selected) in [
            (control::TAB_ITEM, Some(false)),
            (control::LIST_ITEM, Some(true)),
            (control::BUTTON, None),
        ] {
            assert_eq!(shown(kind, None, selected), None, "{kind}");
        }
        assert!(
            !(ON.to_string() + OFF + MIXED).contains(char::is_alphanumeric),
            "no words"
        );
        let field = UiaElement {
            control_type: control::COMBO_BOX,
            value: Some("Blue".into()),
            toggle: Some(1),
            ..Default::default()
        };
        assert_eq!(to_ax(&field, &|_| None).value.as_deref(), Some("Blue"));
        let secret = UiaElement {
            is_password: true,
            ..field
        };
        assert_eq!(to_ax(&secret, &|_| None).value, None);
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
    fn titles(e: &UiaElement, frame: [u32; 2]) -> Vec<String> {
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
            titles(&e, [1280, 800]),
            [
                "button Back",
                "field Address and search bar",
                "document Example",
                "link Docs",
                "combobox Country",
                "button Send"
            ]
        );
        assert_eq!(
            budget,
            Budget {
                kept: 8,
                seen: 12,
                cut: false
            }
        );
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
        let rows = titles(&e, [1280, 800]);
        let shown: Vec<_> = rows.iter().filter(|r| r.starts_with("row ")).collect();
        assert_eq!(
            (shown.len(), shown[0].as_str(), shown[9].as_str()),
            (10, "row Row 3990", "row Row 3999")
        );
        assert!(rows.iter().any(|r| r == "button OK"), "{rows:?}");
        // The 7980 elements out of view were looked at, and none was kept.
        assert_eq!(
            budget,
            Budget {
                kept: 23,
                seen: 8003,
                cut: false
            }
        );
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
        assert_eq!(titles(&e, [1280, 800]), ["document Example", "link Home"]);
        assert_eq!(
            budget,
            Budget {
                kept: 5,
                seen: 8,
                cut: false
            }
        );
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
            titles(&e, [1280, 800]),
            [
                "document Example",
                "menuitem Products",
                "link Tables",
                "checkbox Only new",
                "checkbox Dark mode"
            ]
        );
        assert_eq!(
            budget,
            Budget {
                kept: 8,
                seen: 12,
                cut: false
            }
        );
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
        assert_eq!(titles(&e, [400, 300]), ["button Cannot say", "button Shown"]);
        assert_eq!(
            budget,
            Budget {
                kept: 3,
                seen: 4,
                cut: false
            }
        );
        // With nothing in view under it, a root is kept alone: also a root
        // with no box (it bounds nothing, so a line under it is what is dropped).
        for (window, button) in [([0, 0, 400, 300], [10, -40, 80, 30]), ([0, 0, 0, 0], [10, 0, 80, 1])] {
            let away = fake(control::BUTTON, "Scrolled away", button, vec![]);
            let (e, budget, _) = read_fake(&out(fake(control::WINDOW, "Window", window, vec![away])));
            assert!(e.children.is_empty());
            assert_eq!(
                budget,
                Budget {
                    kept: 1,
                    seen: 2,
                    cut: false
                }
            );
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
        assert_eq!(
            budget,
            Budget {
                kept: 2,
                seen: 2,
                cut: false
            }
        );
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
        assert_eq!(titles(&e, [400, 300]), ["field Name"]);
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
                seen: MAX_NODES,
                cut: true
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
                seen: MAX_SEEN,
                cut: true
            }
        );
        // Deeper than MAX_DEPTH: cut there, as before.
        let mut deep = fake(GROUP, "Deepest", [0, 0, 10, 10], vec![]);
        for _ in 0..MAX_DEPTH + 5 {
            deep = fake(GROUP, "Group", [0, 0, 10, 10], vec![deep]);
        }
        let deep = read_fake(&deep).1;
        assert!(deep.kept == MAX_DEPTH + 1 && deep.cut);
        // A window that just fits is whole.
        let full = fake(control::WINDOW, "Fits", [0, 0, 10, 10], buttons(MAX_NODES - 1, 0));
        let full = read_fake(&full).1;
        assert!(full.kept == MAX_NODES && !full.cut);
    }

    #[test]
    fn a_control_read_below_two_windows_is_listed_once_and_none_is_lost() {
        // (id, name, rect, children); the handle is the place in `ids`.
        fn el(ids: &mut Vec<i32>, id: i32, name: &str, rect: [i64; 4], children: Vec<UiaElement>) -> UiaElement {
            ids.push(id);
            UiaElement {
                handle: ids.len() - 1,
                control_type: control::BUTTON,
                name: name.into(),
                rect,
                children,
                ..Default::default()
            }
        }
        fn names(roots: &[UiaElement]) -> Vec<String> {
            roots
                .iter()
                .flat_map(|e| [vec![e.name.clone()], names(&e.children)].concat())
                .collect()
        }
        let (all, menu) = ([0, 0, 1000, 800], [700, 100, 300, 600]);
        let ids = &mut Vec::new();
        // As Firefox answers: its menu's window has the menu and a part of the
        // page, and its main window has the page and the menu.
        let link = |ids: &mut Vec<i32>| el(ids, 4, "Read more", [20, 200, 80, 20], vec![]);
        let new_tab = |ids: &mut Vec<i32>| el(ids, 3, "New Tab", [720, 120, 200, 20], vec![]);
        let children = vec![new_tab(ids), link(ids)];
        let popup = el(ids, 2, "Menu", menu, children);
        let entries = vec![new_tab(ids), el(ids, 5, "Settings", [720, 150, 200, 20], vec![])];
        let children = vec![
            link(ids),
            // Another control may have the same id, and one may have none.
            el(ids, 4, "Walmart", [20, 500, 80, 20], vec![]),
            el(ids, 0, "Reload", [20, 40, 30, 20], vec![]),
            el(ids, 0, "Reload", [20, 40, 30, 20], vec![]),
            el(ids, 2, "Menu", menu, entries),
        ];
        let main = el(ids, 1, "Holiday", all, children);
        let id = |handle: usize| {
            if ids[handle] == 0 {
                vec![]
            } else {
                vec![42, ids[handle]]
            }
        };
        let mut roots = vec![popup.clone(), main.clone()];
        list_once(&mut roots, &id);
        // An entry only one of the two has keeps the menu around it.
        assert_eq!(names(&roots[..1]), ["Menu", "New Tab"]);
        assert_eq!(
            names(&roots[1..]),
            [
                "Holiday",
                "Read more",
                "Walmart",
                "Reload",
                "Reload",
                "Menu",
                "Settings"
            ]
        );
        // A menu that does not say where it is keeps its entries.
        let popup = UiaElement { rect: [0; 4], ..popup };
        let mut roots = vec![popup, main.clone()];
        list_once(&mut roots, &id);
        assert_eq!(names(&roots[..1]), ["Menu", "New Tab", "Read more"]);
        // One window: as it was read.
        let mut roots = vec![main.clone()];
        list_once(&mut roots, &id);
        assert_eq!(names(&roots), names(&[main]));
    }
}
