//! What a client may capture and read.
//!
//! Two capture scopes. Full screen is the default: the display the user picked.
//! Private mode binds the session to one app instance (pid plus process start
//! time) and fails closed: frames hold only that process's windows, a frame
//! from anything else or after the process is gone stops capture for good, and
//! no window means no frame (never a fallback to the full display).
//!
//! Accessibility reads are always limited to the bound target: element tables
//! never hold another process's elements, and secure (password) fields and
//! everything under them are never listed. The OS crates normalize roles
//! (UI Automation control types, AT-SPI roles) before calling in here.

use crate::protocol::{AxElement, DisplayInfo};

/// One app instance. A pid alone can be reused; the start time pins it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TargetBinding {
    pub pid: u32,
    /// OS process start time (Windows: creation FILETIME, Linux: /proc start ticks).
    pub start_time: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CaptureScope {
    FullScreen {
        display: u32,
    },
    Private {
        display: u32,
        binding: TargetBinding,
        name: String,
    },
}

impl CaptureScope {
    pub fn binding(&self) -> Option<TargetBinding> {
        match self {
            CaptureScope::Private { binding, .. } => Some(*binding),
            CaptureScope::FullScreen { .. } => None,
        }
    }
    pub fn display(&self) -> u32 {
        match self {
            CaptureScope::FullScreen { display } | CaptureScope::Private { display, .. } => *display,
        }
    }
}

/// A top-level window as the OS lists it, rect in global points.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    pub owner: TargetBinding,
    pub rect: [f64; 4],
    pub on_screen: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CapturePlan {
    /// Area captured, `[x, y, w, h]` in global points.
    pub region: [f64; 4],
    /// Private mode: everything outside these rects (global points) is blacked out.
    pub keep: Option<Vec<[f64; 4]>>,
    /// Private mode: number of the target's windows in the frame.
    pub windows: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Private mode and the target has no on-screen window: capture nothing.
    NoTargetWindow,
}

pub const CROP_PADDING_PT: f64 = 8.0;

fn intersect(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    (x2 > x1 && y2 > y1).then_some([x1, y1, x2 - x1, y2 - y1])
}

/// Windows lists windows topmost first. For the first visible window of
/// this app instance, pick the display showing the largest part of it.
/// On equal areas keep the earlier display (primary first).
pub(crate) fn private_display(binding: TargetBinding, displays: &[DisplayInfo], windows: &[WindowInfo]) -> Option<u32> {
    for window in windows.iter().filter(|w| w.owner == binding && w.on_screen) {
        let mut best = None;
        let mut area = 0.0;
        for d in displays {
            let [x, y] = d.origin;
            if let Some([_, _, w, h]) = intersect(window.rect, [x, y, d.width_pt, d.height_pt])
                && w * h > area
            {
                area = w * h;
                best = Some(d.id);
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

/// The app shows a window on the display with these bounds.
pub(crate) fn on_display(binding: TargetBinding, display_bounds: [f64; 4], windows: &[WindowInfo]) -> bool {
    windows
        .iter()
        .any(|w| w.owner == binding && w.on_screen && intersect(w.rect, display_bounds).is_some())
}

/// Why no frames come: the screen that is shared is not there.
pub const SCREEN_GONE: &str = "the shared screen is not connected";

/// Decide what one frame may show.
pub fn plan_capture(
    scope: &CaptureScope,
    display_bounds: [f64; 4],
    windows: &[WindowInfo],
) -> Result<CapturePlan, Refusal> {
    let binding = match scope {
        CaptureScope::FullScreen { .. } => {
            return Ok(CapturePlan {
                region: display_bounds,
                keep: None,
                windows: None,
            });
        }
        CaptureScope::Private { binding, .. } => *binding,
    };
    let mine: Vec<[f64; 4]> = windows
        .iter()
        .filter(|w| w.owner == binding && w.on_screen && w.rect[2] > 0.0 && w.rect[3] > 0.0)
        .filter_map(|w| intersect(w.rect, display_bounds))
        .collect();
    if mine.is_empty() {
        return Err(Refusal::NoTargetWindow);
    }
    let (mut x1, mut y1, mut x2, mut y2) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for r in &mine {
        x1 = x1.min(r[0]);
        y1 = y1.min(r[1]);
        x2 = x2.max(r[0] + r[2]);
        y2 = y2.max(r[1] + r[3]);
    }
    let p = CROP_PADDING_PT;
    let region = intersect([x1 - p, y1 - p, x2 - x1 + 2.0 * p, y2 - y1 + 2.0 * p], display_bounds)
        .ok_or(Refusal::NoTargetWindow)?;
    Ok(CapturePlan {
        region,
        windows: Some(mine.len() as u32),
        keep: Some(mine),
    })
}

/// The topmost of `windows` (topmost first, as the OS lists them) at a point.
pub(crate) fn window_at(windows: &[[f64; 4]], [x, y]: [f64; 2]) -> Option<&[f64; 4]> {
    windows
        .iter()
        .find(|[wx, wy, w, h]| x >= *wx && x < wx + w && y >= *wy && y < wy + h)
}

/// Why an app that is still open cannot be seen on this display. None: it can
/// be seen, or it has no window left (a task that closed the app ends as done).
pub fn out_of_sight(scope: &CaptureScope, display_bounds: [f64; 4], windows: &[WindowInfo]) -> Option<&'static str> {
    let binding = scope.binding()?;
    let mine = windows
        .iter()
        .filter(|w| w.owner == binding && w.rect[2] > 0.0 && w.rect[3] > 0.0);
    let (shown, hidden): (Vec<_>, Vec<_>) = mine.partition(|w| w.on_screen);
    if shown.iter().any(|w| intersect(w.rect, display_bounds).is_some()) {
        None
    } else if !shown.is_empty() {
        Some("its window is on another display")
    } else if !hidden.is_empty() {
        Some("its window is minimized or on another desktop")
    } else {
        None
    }
}

/// Answers whether a pid is still the same process.
pub trait ProcessProbe {
    fn start_time(&self, pid: u32) -> Option<u64>;

    /// This process ended in a crash. False while it runs, when it closed by
    /// itself or was closed, and when that is not known.
    fn crashed(&self, _process: TargetBinding) -> bool {
        false
    }
}

/// Checks every frame before it is sent. In Private mode the first frame from
/// another process, or any frame after the target exited or its pid was
/// reused, latches the guard: capture stops for the rest of the session.
#[derive(Debug, Clone)]
pub struct FrameGuard {
    binding: Option<TargetBinding>,
    tripped: Option<String>,
}

impl FrameGuard {
    pub fn new(scope: &CaptureScope) -> Self {
        FrameGuard {
            binding: scope.binding(),
            tripped: None,
        }
    }
    pub fn tripped(&self) -> Option<&str> {
        self.tripped.as_deref()
    }
    /// `owner` is the process the capture backend says the frame came from.
    pub fn allow(&mut self, owner: Option<TargetBinding>, probe: &dyn ProcessProbe) -> bool {
        if self.tripped.is_some() {
            return false;
        }
        let Some(binding) = self.binding else { return true };
        let why = if owner != Some(binding) {
            Some("frame not from the bound target")
        } else if probe.start_time(binding.pid) != Some(binding.start_time) {
            Some("target exited or its pid was reused")
        } else {
            None
        };
        if let Some(why) = why {
            self.tripped = Some(why.to_string());
            return false;
        }
        true
    }
}

/// One accessibility node as an OS backend reads it, rect in frame pixels.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AxNode {
    /// Normalized role: button, field, link, tab, menuitem, cell, row, checkbox,
    /// radio, combobox, slider, text, image, group, window, ...
    pub role: String,
    pub title: Option<String>,
    pub label: Option<String>,
    pub placeholder: Option<String>,
    pub id: Option<String>,
    pub value: Option<String>,
    pub enabled: bool,
    /// Password or other protected text: never listed, nor anything under it.
    pub secure: bool,
    pub owner: Option<TargetBinding>,
    pub rect: [i64; 4],
    /// A dialog, sheet or alert (AT-SPI dialog, alert or file chooser; a UI
    /// Automation dialog or modal window). Its title and text become the
    /// `dialog` of every element under it, as on macOS: the gate reads an OK
    /// button under "Delete Report 12? This cannot be undone." as a delete.
    pub dialog: bool,
    /// The nearest open menu or dialog supplies the layer for its subtree.
    pub layer: Option<String>,
    /// The top-level window this node was read from; None when unknown.
    pub window: Option<i64>,
    /// On the root of a window that is not the app's window in front: its
    /// title, for every element under it.
    pub other_window: Option<String>,
    pub children: Vec<AxNode>,
}

/// Longest `dialog` text, in characters (as on macOS).
pub const DIALOG_LIMIT: usize = 200;
/// Nodes read under a dialog for its text.
const DIALOG_NODES: usize = 80;

/// A dialog's title (its name, else its description), then the text nodes
/// under it, whitespace collapsed, repeats dropped, on one line and capped
/// at DIALOG_LIMIT characters. A bounded walk that never reads under a
/// secure field nor into another process's nodes.
pub fn dialog_text(d: &AxNode, binding: TargetBinding) -> String {
    text_in(d, binding, false)
}

/// What a person writes in: a web page has that text as nodes of its own.
const WRITTEN: [&str; 3] = ["field", "combobox", "terminal"];

/// The same for a list item, without the rows nested in it and without what is
/// written in its fields: our own text does not make it another item.
fn text_in(d: &AxNode, binding: TargetBinding, item: bool) -> String {
    let own = d
        .title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .or(d.label.as_deref());
    let mut parts: Vec<&str> = own.into_iter().collect();
    let mut stack: Vec<&AxNode> = d.children.iter().rev().collect();
    let mut seen = 0;
    while let Some(n) = stack.pop() {
        if seen >= DIALOG_NODES {
            break;
        }
        seen += 1;
        if n.secure || n.owner != Some(binding) || item && (n.role == "row" || WRITTEN.contains(&n.role.as_str())) {
            continue; // and nothing under it
        }
        if n.role == "text"
            && let Some(t) = n.title.as_deref().or(n.value.as_deref())
        {
            parts.push(t);
        }
        stack.extend(n.children.iter().rev());
    }
    let mut out: Vec<String> = Vec::new();
    for p in parts {
        let p = p.split_whitespace().collect::<Vec<_>>().join(" ");
        if !p.is_empty() && !out.contains(&p) {
            out.push(p);
        }
    }
    out.join(" ").chars().take(DIALOG_LIMIT).collect()
}

pub const MAX_ELEMENTS: usize = 150;
/// The clients read and list this much of a field's text.
pub const MAX_VALUE_CHARS: usize = if cfg!(target_os = "linux") { 500 } else { 200 };
const CONTROLS: [&str; 13] = [
    "button", "field", "link", "tab", "menuitem", "cell", "row", "checkbox", "radio", "combobox", "slider", "document",
    "terminal",
];
const CONTENT: [&str; 2] = ["text", "image"];

/// List controls in open dialogs and menus first. Within each group list
/// enabled controls, disabled controls, then text and images in reading order,
/// and the window in front before the app's other windows.
/// Keep at most 150 (`truncated` when more), links and list items last. Nodes of other processes, secure fields and
/// their subtrees, and nodes whose centre is outside the frame are dropped.
pub fn element_table(roots: &[AxNode], binding: TargetBinding, frame: [u32; 2]) -> (Vec<AxElement>, bool) {
    let (entries, truncated) = table_entries(roots, binding, frame);
    (entries.into_iter().map(|e| e.element).collect(), truncated)
}

/// A list, tree or table item: which one of many equal controls is meant.
/// Windows gives the items of a table or data grid as "cell", its cells too.
const ITEMS: [&str; 2] = ["row", "cell"];

#[derive(Clone, PartialEq)]
pub(crate) struct Item {
    id: Option<String>,
    /// Its name and the text in it, without the rows nested in it.
    text: String,
}

/// A numbered element and the items it is in, outermost first. The items stay
/// in the client, also when they are outside the numbered table themselves.
#[derive(PartialEq)]
pub(crate) struct TableEntry {
    pub element: AxElement,
    items: Vec<Item>,
    /// The words before and after a control in the app's own order, the
    /// nearest first, up to a control just like it.
    beside: [Vec<String>; 2],
}

/// Cut into words. `numbers`: the words that are none count too.
fn words(s: &str, numbers: bool) -> impl Iterator<Item = &str> {
    s.split(move |c: char| !(c.is_alphabetic() || numbers && c.is_numeric()))
        .filter(|w| !w.is_empty())
}

/// Many pages have lists without items: a name, "Remove", a name, "Remove".
/// Are the same words beside both? More of them further away do not count: a
/// button next door that now says "Added" is no longer a control just like it.
fn same_beside(a: &[Vec<String>; 2], b: &[Vec<String>; 2], numbers: bool) -> bool {
    let side =
        |s: &'_ [String]| -> Vec<String> { s.iter().flat_map(|t| words(t, numbers)).map(str::to_string).collect() };
    let mut met = a.iter().all(|s| side(s).is_empty());
    let same = a.iter().zip(b).all(|(a, b)| {
        let (a, b) = (side(a), side(b));
        met |= !a.is_empty() && !b.is_empty();
        a.iter().zip(&b).all(|(a, b)| a == b)
    });
    same && met
}

/// Can `a` be mistaken for `b`, by what they are and by the item they are in?
fn alike(a: &TableEntry, b: &TableEntry) -> bool {
    let kind = |e: &TableEntry| {
        let e = &e.element;
        (e.role.clone(), e.title.clone(), e.label.clone(), e.id.clone())
    };
    a.element.window == b.element.window && kind(a) == kind(b) && a.items == b.items
}

/// Is the element `live` now in another item than `planned` was? A list can
/// put the same button in the same place for a different item. `before` and
/// `now` are the whole tables. What was unknown when planned does not count.
pub(crate) fn other_item(planned: &TableEntry, live: &TableEntry, before: &[TableEntry], now: &[TableEntry]) -> bool {
    let unknown = |i: &Item| i.id.is_none() && i.text.is_empty();
    let others = |all: &[TableEntry], one: &TableEntry| -> Vec<usize> {
        let other = |e: &TableEntry| e.element.n != one.element.n && alike(e, one);
        (0..all.len()).filter(|&i| other(&all[i])).collect()
    };
    let (were, are) = (others(before, planned), others(now, live));
    if planned.items == live.items && !(were.is_empty() && are.is_empty()) {
        // The items do not tell these controls apart, the words beside them may.
        return !same_beside(&planned.beside, &live.beside, false)
            || !same_beside(&planned.beside, &live.beside, true)
                && (are.iter().any(|&i| same_beside(&planned.beside, &now[i].beside, true))
                    || were.iter().any(|&i| same_beside(&before[i].beside, &live.beside, true)));
    }
    if planned.items == live.items || planned.items.iter().all(unknown) {
        return false;
    }
    planned.items.len() != live.items.len()
        || planned.items.iter().zip(&live.items).any(|(p, l)| {
            (p.id.is_some() && p.id != l.id) || (!p.text.is_empty() && !words(&p.text, false).eq(words(&l.text, false)))
        })
        // Only numbers differ: a clock or a progress count in the same item,
        // unless either item is seen in another place of the list.
        || now.iter().any(|e| e.items == planned.items)
        || before.iter().any(|e| e.items == live.items)
}

/// The names met from `n` on, up to a control just like it or 100 letters.
fn beside<'a>(n: &AxNode, nodes: impl Iterator<Item = &'a AxNode>) -> Vec<String> {
    fn name(n: &AxNode) -> Option<&str> {
        let text = (n.role == "text").then_some(n.value.as_deref()).flatten();
        n.title.as_deref().or(n.label.as_deref()).or(text)
    }
    fn kind(n: &AxNode) -> [Option<&str>; 4] {
        [Some(&n.role), n.title.as_deref(), n.label.as_deref(), n.id.as_deref()]
    }
    let mut room = 100_usize;
    let mut out = Vec::new();
    // A web button has its own name again as a text in it.
    for t in nodes
        .take_while(|m| kind(m) != kind(n))
        .filter_map(name)
        .filter(|t| Some(*t) != name(n))
    {
        out.push(t.chars().take(DIALOG_LIMIT).collect());
        room = room.saturating_sub(t.chars().count());
        if room == 0 {
            break;
        }
    }
    out
}

pub(crate) fn table_entries(roots: &[AxNode], binding: TargetBinding, frame: [u32; 2]) -> (Vec<TableEntry>, bool) {
    // Group, node, dialog text, layer, other window, items, place in `order`.
    type Found<'a> = Vec<(
        u8,
        &'a AxNode,
        Option<String>,
        Option<&'a str>,
        Option<&'a str>,
        Vec<Item>,
        usize,
    )>;
    let mut found: Found = Vec::new();
    let mut order: Vec<Option<&AxNode>> = Vec::new();
    /// `dialog`: the text of the innermost dialog `n` sits in. A dialog with
    /// no text keeps the one around it: the field is never dropped.
    #[allow(clippy::too_many_arguments)] // what a node takes from the ones around it
    fn walk<'a>(
        n: &'a AxNode,
        binding: TargetBinding,
        frame: [u32; 2],
        dialog: Option<&str>,
        layer: Option<&'a str>,
        items: &[Item],
        window: Option<&'a str>,
        out: &mut Found<'a>,
        order: &mut Vec<Option<&'a AxNode>>,
    ) {
        if n.secure || n.owner != Some(binding) {
            return; // the whole subtree
        }
        order.push(Some(n));
        let at = order.len() - 1;
        let (cx, cy) = (n.rect[0] + n.rect[2] / 2, n.rect[1] + n.rect[3] / 2);
        let inside = cx >= 0 && cy >= 0 && cx < frame[0] as i64 && cy < frame[1] as i64;
        let group = if CONTROLS.contains(&n.role.as_str()) {
            Some(if n.enabled { 0 } else { 1 })
        } else if CONTENT.contains(&n.role.as_str()) {
            Some(2)
        } else {
            None
        };
        let with_own;
        let items = if ITEMS.contains(&n.role.as_str()) {
            let mut text = text_in(n, binding, true);
            if text.chars().count() == DIALOG_LIMIT {
                // Cut there, maybe inside a word: a longer number moves the cut.
                text.truncate(text.rfind(' ').unwrap_or(text.len()));
            }
            let own = Item {
                id: n.id.clone().filter(|id| !id.is_empty()),
                text,
            };
            with_own = [items, &[own]].concat();
            &with_own
        } else {
            items
        };
        let layer = n.layer.as_deref().or(layer);
        if let (Some(g), true) = (group, inside) {
            let dialog = dialog.map(str::to_string);
            out.push((g, n, dialog, layer, window, items.to_vec(), at));
        }
        let own = n.dialog.then(|| dialog_text(n, binding)).filter(|t| !t.is_empty());
        let inner = own.as_deref().or(dialog);
        for c in &n.children {
            walk(c, binding, frame, inner, layer, items, window, out, order);
        }
        if WRITTEN.contains(&n.role.as_str()) {
            order[at + 1..].fill(None);
        }
    }
    for r in roots {
        let window = r.other_window.as_deref();
        walk(r, binding, frame, None, None, &[], window, &mut found, &mut order);
    }
    found.sort_by_key(|(g, n, _, layer, window, ..)| {
        let place = (*g, n.rect[1], n.rect[0]);
        (layer.is_none(), *g == 2, window.is_some(), place)
    });
    let truncated = found.len() > MAX_ELEMENTS;
    if truncated {
        // A "Send" below 200 links stays: links and list items, with what is in
        // them, make way for it. The order is the same as in a short list.
        let mut kept: Vec<_> = found.into_iter().enumerate().collect();
        kept.sort_by_key(|(i, (g, n, _, layer, window, items, _))| {
            let makes_way = *g > 0 || n.role == "link" || !items.is_empty();
            (layer.is_none(), *g == 2, window.is_some(), makes_way, *i)
        });
        kept.truncate(MAX_ELEMENTS);
        kept.sort_by_key(|(i, _)| *i);
        found = kept.into_iter().map(|(_, f)| f).collect();
    }
    let table = found
        .into_iter()
        .take(MAX_ELEMENTS)
        .enumerate()
        .map(|(i, (group, n, dialog, layer, window, items, at))| TableEntry {
            items,
            beside: if group == 2 {
                Default::default()
            } else {
                [
                    beside(n, order[..at].iter().rev().flatten().copied()),
                    beside(n, order[at + 1..].iter().flatten().copied()),
                ]
            },
            element: AxElement {
                n: Some(i as u32 + 1),
                role: n.role.clone(),
                title: n.title.clone(),
                label: n.label.clone(),
                placeholder: n.placeholder.clone(),
                id: n.id.clone(),
                value: n.value.clone(),
                enabled: (!n.enabled).then_some(false),
                dialog,
                layer: layer.map(str::to_string),
                window: n.window,
                other_window: window.map(str::to_string),
                x: n.rect[0],
                y: n.rect[1],
                w: n.rect[2],
                h: n.rect[3],
            },
        })
        .collect();
    (table, truncated)
}

/// `client.state.frontmost_app`: the target's name when it is frontmost, else
/// None. Another app's name never leaves the client.
pub fn frontmost_for_wire(frontmost: Option<TargetBinding>, scope: &CaptureScope) -> Option<String> {
    match scope {
        CaptureScope::Private { binding, name, .. } if frontmost == Some(*binding) => Some(name.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: TargetBinding = TargetBinding {
        pid: 42,
        start_time: 1000,
    };
    const OTHER: TargetBinding = TargetBinding { pid: 7, start_time: 5 };
    const REUSED: TargetBinding = TargetBinding {
        pid: 42,
        start_time: 2000,
    };

    fn private() -> CaptureScope {
        CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        }
    }

    struct Probe(Option<u64>);
    impl ProcessProbe for Probe {
        fn start_time(&self, _pid: u32) -> Option<u64> {
            self.0
        }
    }

    #[test]
    fn full_screen_is_the_default_scope_and_captures_the_display() {
        let plan = plan_capture(
            &CaptureScope::FullScreen { display: 1 },
            [0.0, 0.0, 1920.0, 1080.0],
            &[],
        )
        .unwrap();
        assert_eq!(
            plan,
            CapturePlan {
                region: [0.0, 0.0, 1920.0, 1080.0],
                keep: None,
                windows: None
            }
        );
    }

    #[test]
    fn private_display_follows_the_top_window_of_the_bound_instance() {
        let display = |id, origin| DisplayInfo {
            id,
            origin,
            width_pt: 1280.0,
            height_pt: 800.0,
            scale: 1.0,
        };
        let displays = [display(1, [0.0, 0.0]), display(7, [-1280.0, -200.0])];
        let win = |owner, rect, on_screen| WindowInfo { owner, rect, on_screen };
        let primary = [50.0, 50.0, 800.0, 500.0];
        let windows = [
            win(OTHER, primary, true),
            win(REUSED, primary, true),
            win(APP, primary, false),
            win(APP, [10.0, -150.0, 100.0, 50.0], true), // gap between displays
            win(APP, [-320.0, 50.0, 400.0, 200.0], true),
            win(APP, primary, true),
        ];
        assert_eq!(private_display(APP, &displays, &windows), Some(7));
        assert_eq!(private_display(APP, &displays, &windows[..4]), None);
        let tie = win(APP, [-100.0, 10.0, 200.0, 50.0], true);
        assert_eq!(private_display(APP, &displays, &[tie]), Some(1));
    }

    #[test]
    fn private_mode_crops_to_the_target_and_fails_closed() {
        let win = |owner, rect, on_screen| WindowInfo { owner, rect, on_screen };
        let windows = [
            win(APP, [100.0, 100.0, 400.0, 300.0], true),
            win(APP, [600.0, 120.0, 100.0, 100.0], true),
            win(OTHER, [0.0, 0.0, 1920.0, 1080.0], true),
            win(REUSED, [50.0, 50.0, 10.0, 10.0], true),
            win(APP, [900.0, 900.0, 50.0, 50.0], false),
        ];
        let plan = plan_capture(&private(), [0.0, 0.0, 1920.0, 1080.0], &windows).unwrap();
        assert_eq!(plan.region, [92.0, 92.0, 616.0, 316.0]);
        assert_eq!(plan.windows, Some(2));
        assert_eq!(plan.keep.unwrap().len(), 2);
        // Only other apps' windows, or the target minimized: nothing at all.
        assert_eq!(
            plan_capture(&private(), [0.0, 0.0, 1920.0, 1080.0], &windows[2..]),
            Err(Refusal::NoTargetWindow)
        );
    }

    #[test]
    fn frame_guard_latches_on_a_foreign_frame_or_pid_reuse() {
        let alive = Probe(Some(1000));
        let mut g = FrameGuard::new(&private());
        assert!(g.allow(Some(APP), &alive));
        assert!(!g.allow(Some(OTHER), &alive));
        assert!(!g.allow(Some(APP), &alive), "stays stopped for good");
        let mut g = FrameGuard::new(&private());
        assert!(!g.allow(Some(APP), &Probe(Some(2000))), "pid reused");
        let mut g = FrameGuard::new(&private());
        assert!(!g.allow(None, &alive), "unknown owner");
        let mut g = FrameGuard::new(&CaptureScope::FullScreen { display: 1 });
        assert!(g.allow(None, &Probe(None)));
    }

    fn node(role: &str, title: &str, owner: TargetBinding, rect: [i64; 4]) -> AxNode {
        AxNode {
            role: role.into(),
            title: Some(title.into()),
            enabled: true,
            owner: Some(owner),
            rect,
            ..Default::default()
        }
    }

    #[test]
    fn element_table_holds_only_the_target_and_skips_secure_fields() {
        let mut login = node("group", "login", APP, [0, 0, 400, 300]);
        let mut password = node("field", "Password", APP, [10, 50, 200, 20]);
        password.secure = true;
        password.children.push(node("text", "inner", APP, [12, 52, 10, 10]));
        let mut disabled = node("button", "Later", APP, [10, 10, 50, 20]);
        disabled.enabled = false;
        login.children = vec![
            node("text", "Welcome", APP, [10, 0, 80, 10]),
            password,
            node("button", "Sign in", APP, [100, 100, 60, 20]),
            disabled,
            node("field", "User", APP, [10, 20, 200, 20]),
            node("button", "Other app", OTHER, [10, 200, 60, 20]),
            node("button", "Offscreen", APP, [5000, 5000, 10, 10]),
        ];
        let (table, truncated) = element_table(&[login], APP, [400, 300]);
        let names: Vec<_> = table
            .iter()
            .map(|e| (e.n.unwrap(), e.title.clone().unwrap(), e.enabled))
            .collect();
        assert_eq!(
            names,
            vec![
                (1, "User".to_string(), None),
                (2, "Sign in".to_string(), None),
                (3, "Later".to_string(), Some(false)),
                (4, "Welcome".to_string(), None),
            ]
        );
        assert!(!truncated);
        let many: Vec<AxNode> = (0..200).map(|i| node("button", "b", APP, [i, 0, 1, 1])).collect();
        let (table, truncated) = element_table(&many, APP, [400, 300]);
        assert_eq!((table.len(), truncated), (MAX_ELEMENTS, true));
    }

    #[test]
    fn a_button_below_hundreds_of_links_or_cells_stays_in_the_list() {
        for role in ["link", "cell"] {
            let mut page: Vec<AxNode> = (0..200).map(|i| node(role, "l", APP, [0, i * 2, 30, 2])).collect();
            page.insert(0, node("text", "Mail", APP, [0, 0, 30, 2]));
            page.push(node("field", "Message", APP, [0, 410, 300, 20]));
            let mut later = node("button", "Later", APP, [0, 430, 60, 20]);
            later.enabled = false;
            page.push(later);
            page.push(node("button", "Send", APP, [0, 440, 60, 20]));
            let (table, truncated) = element_table(&page, APP, [1000, 800]);
            assert_eq!((table.len(), truncated), (MAX_ELEMENTS, true));
            // The first ones stay, in the order of a short list.
            assert_eq!((table[0].role.as_str(), table[0].y, table[147].y), (role, 0, 294));
            let last: Vec<_> = table[148..].iter().map(|e| e.title.as_deref().unwrap()).collect();
            assert_eq!(last, ["Message", "Send"]);
            assert_eq!(table[149].n, Some(150));
        }
    }

    #[test]
    fn a_row_of_a_long_list_makes_way_with_the_fields_in_it() {
        // 60 files with four fields each, as Explorer shows them in Details.
        let mut page: Vec<AxNode> = (0..60)
            .map(|i| {
                let mut row = node("row", "file", APP, [0, i * 10, 400, 10]);
                row.children = (0..4)
                    .map(|k| node("field", "part", APP, [k * 90, i * 10 + 1, 80, 8]))
                    .collect();
                row
            })
            .collect();
        page.push(node("button", "New", APP, [0, 700, 60, 20]));
        let (table, _) = element_table(&page, APP, [1000, 800]);
        let count = |role: &str| table.iter().filter(|e| e.role == role).count();
        assert_eq!((count("row"), count("field"), count("button")), (30, 119, 1));

        let mut editor: Vec<AxNode> = (0..160)
            .map(|i| node("button", "b", APP, [i * 5, 710, 5, 20]))
            .collect();
        editor.push(node("document", "Letter", APP, [0, 0, 900, 700]));
        let (table, _) = element_table(&editor, APP, [1000, 800]);
        assert_eq!(table[0].role, "document", "there are never hundreds of pages");
    }

    #[test]
    fn elements_in_a_dialog_carry_its_title_and_text() {
        let mut win = node("window", "Reports", APP, [0, 0, 400, 300]);
        let mut dialog = node("group", "Delete report", APP, [50, 50, 300, 200]);
        dialog.dialog = true;
        let mut pw = node("field", "Password", APP, [60, 100, 100, 20]);
        pw.secure = true;
        pw.children.push(node("text", "hunter2", APP, [60, 100, 10, 10]));
        dialog.children = vec![
            node("text", "Delete  \"Report 12\"?", APP, [60, 60, 200, 20]),
            node("text", "This cannot\nbe undone.", APP, [60, 80, 200, 20]),
            node("text", "Delete report", APP, [60, 90, 200, 5]), // the title again: once
            pw,
            node("text", "Other app", OTHER, [60, 120, 50, 10]),
            node("button", "OK", APP, [60, 150, 50, 20]),
        ];
        win.children = vec![node("button", "New", APP, [10, 10, 50, 20]), dialog];
        let (table, _) = element_table(&[win], APP, [400, 300]);
        let ok = table.iter().find(|e| e.title.as_deref() == Some("OK")).unwrap();
        let text = "Delete report Delete \"Report 12\"? This cannot be undone.";
        assert_eq!(ok.dialog.as_deref(), Some(text));
        let new = table.iter().find(|e| e.title.as_deref() == Some("New")).unwrap();
        assert_eq!(new.dialog, None, "outside the dialog");
        assert!(
            serde_json::to_value(new).unwrap().get("dialog").is_none(),
            "omitted outside"
        );
        assert_eq!(serde_json::to_value(ok).unwrap()["dialog"], text);
    }

    #[test]
    fn the_window_in_front_is_listed_first_and_the_other_ones_are_named() {
        let chat = |title: &str, other: bool, y: i64| AxNode {
            other_window: other.then(|| title.to_string()),
            children: vec![
                node("text", title, APP, [10, y, 90, 20]),
                node("button", "Send", APP, [300, y + 40, 50, 20]),
            ],
            ..node("window", title, APP, [0, y, 400, 300])
        };
        let rows = |roots: &[AxNode]| {
            let (table, _) = element_table(roots, APP, [1000, 800]);
            let row = |e: AxElement| (e.title.unwrap(), e.other_window, e.y);
            table.into_iter().map(row).collect::<Vec<_>>()
        };
        let ann = || Some("Ann - Chat".to_string());
        // Ann's window is higher on the screen, but Ben's is in front.
        assert_eq!(
            rows(&[chat("Ben - Chat", false, 100), chat("Ann - Chat", true, 0)]),
            vec![
                ("Send".into(), None, 140),
                ("Send".into(), ann(), 40),
                ("Ben - Chat".into(), None, 100),
                ("Ann - Chat".into(), ann(), 0),
            ]
        );
        // The window in front has not filled in its controls yet.
        let empty = node("window", "Ben - Chat", APP, [0, 100, 400, 300]);
        let (table, _) = element_table(&[empty, chat("Ann - Chat", true, 0)], APP, [1000, 800]);
        assert_eq!((table.len(), table[0].other_window.clone()), (2, ann()));
        let one = element_table(&[chat("Ben - Chat", false, 0)], APP, [1000, 800]).0;
        let wire = serde_json::to_value(&one[0]).unwrap();
        assert!(wire.get("other_window").is_none(), "one window: as before");
    }

    #[test]
    fn dialog_text_is_capped_and_an_empty_inner_dialog_keeps_the_outer_one() {
        let mut outer = node("window", "Erase disk?", APP, [0, 0, 400, 300]);
        outer.dialog = true;
        let mut inner = node("group", "", APP, [0, 0, 400, 300]);
        inner.title = None;
        inner.dialog = true;
        inner.children = vec![node("button", "Erase", APP, [10, 10, 50, 20])];
        outer.children = vec![inner];
        let (table, _) = element_table(&[outer], APP, [400, 300]);
        assert_eq!(table[0].dialog.as_deref(), Some("Erase disk?"));
        let mut long = node("window", &"x".repeat(500), APP, [0, 0, 400, 300]);
        long.dialog = true;
        assert_eq!(dialog_text(&long, APP).chars().count(), DIALOG_LIMIT);
    }

    fn layer(role: &str, layer: &str, rect: [i64; 4], children: Vec<AxNode>) -> AxNode {
        AxNode {
            layer: Some(layer.into()),
            children,
            ..node(role, layer, APP, rect)
        }
    }

    #[test]
    fn an_open_dialog_or_menu_is_listed_first_and_marked() {
        // A toolbar "Save" behind a modal "Save changes?" dialog: the
        // dialog's own buttons come first, marked, in the usual order.
        let mut later = node("button", "Later", APP, [260, 300, 80, 20]);
        later.enabled = false;
        let dialog = layer(
            "window",
            "dialog",
            [100, 200, 300, 150],
            vec![
                node("text", "Save changes?", APP, [110, 210, 200, 20]),
                node("button", "Don't Save", APP, [180, 300, 80, 20]),
                node("button", "Save", APP, [100, 300, 80, 20]),
                later,
            ],
        );
        let window = node("window", "Report", APP, [0, 0, 1000, 800]);
        let window = AxNode {
            children: vec![
                node("button", "Save", APP, [10, 10, 60, 20]),
                node("text", "Report", APP, [10, 40, 60, 20]),
            ],
            ..window
        };
        let (table, truncated) = element_table(&[dialog, window], APP, [1000, 800]);
        let rows: Vec<_> = table
            .iter()
            .map(|e| (e.n.unwrap(), e.title.clone().unwrap(), e.layer.as_deref(), e.y))
            .collect();
        assert_eq!(
            rows,
            vec![
                (1, "Save".into(), Some("dialog"), 300),
                (2, "Don't Save".into(), Some("dialog"), 300),
                (3, "Later".into(), Some("dialog"), 300),
                (4, "Save changes?".into(), Some("dialog"), 210),
                (5, "Save".into(), None, 10),
                (6, "Report".into(), None, 40),
            ]
        );
        assert!(!truncated);

        // Without the dialog nothing is marked and the order is as before.
        let window = AxNode {
            children: vec![node("button", "Save", APP, [10, 10, 60, 20])],
            ..node("window", "Report", APP, [0, 0, 1000, 800])
        };
        let (table, _) = element_table(&[window], APP, [1000, 800]);
        assert_eq!((table.len(), table[0].layer.as_deref()), (1, None));
    }

    #[test]
    fn the_cap_never_cuts_an_open_dialog_for_controls_behind_it() {
        let mut behind: Vec<AxNode> = (0..200)
            .map(|i| node("cell", "c", APP, [i % 10 * 40, i / 10 * 20, 30, 10]))
            .collect();
        behind.push(layer(
            "window",
            "dialog",
            [400, 500, 200, 100],
            vec![
                node("button", "OK", APP, [420, 560, 60, 20]),
                node("button", "Cancel", APP, [500, 560, 60, 20]),
            ],
        ));
        let (table, truncated) = element_table(&behind, APP, [1000, 800]);
        assert_eq!((table.len(), truncated), (MAX_ELEMENTS, true));
        let first: Vec<_> = table[..2]
            .iter()
            .map(|e| (e.title.as_deref(), e.layer.as_deref()))
            .collect();
        assert_eq!(
            first,
            vec![(Some("OK"), Some("dialog")), (Some("Cancel"), Some("dialog"))]
        );
        assert!(table[2..].iter().all(|e| e.layer.is_none()));
    }

    #[test]
    fn the_nearest_open_container_names_the_layer() {
        // A menu opened from a dialog: its items are in the menu; the
        // dialog's other controls stay in the dialog. Another app's node
        // and a secure field are still left out, with everything under them.
        let mut secure = node("field", "Password", APP, [10, 90, 100, 20]);
        secure.secure = true;
        secure.children.push(node("button", "Reveal", APP, [90, 90, 20, 20]));
        let menu = layer(
            "group",
            "menu",
            [200, 50, 120, 60],
            vec![node("menuitem", "Copy", APP, [200, 55, 120, 20])],
        );
        let foreign = layer(
            "group",
            "menu",
            [0, 0, 50, 50],
            vec![node("menuitem", "Theirs", OTHER, [0, 0, 50, 20])],
        );
        let dialog = layer(
            "window",
            "dialog",
            [0, 0, 400, 300],
            vec![node("button", "Close", APP, [10, 10, 60, 20]), menu, secure, foreign],
        );
        let (table, _) = element_table(&[dialog], APP, [400, 300]);
        let rows: Vec<_> = table
            .iter()
            .map(|e| (e.title.clone().unwrap(), e.layer.clone().unwrap()))
            .collect();
        assert_eq!(
            rows,
            vec![("Close".into(), "dialog".into()), ("Copy".into(), "menu".into())]
        );
    }

    #[test]
    fn a_menu_in_a_dialog_keeps_the_dialog_text_and_hides_secure_children() {
        let mut password = node("field", "Password", APP, [0, 0, 50, 20]);
        password.secure = true;
        password.children.push(node("text", "hidden", APP, [5, 5, 20, 10]));
        let menu = layer(
            "group",
            "menu",
            [0, 0, 300, 200],
            vec![node("menuitem", "Confirm", APP, [40, 50, 80, 20]), password],
        );
        let mut dialog = node("window", "Delete report?", APP, [0, 0, 400, 300]);
        dialog.dialog = true;
        dialog.layer = Some("dialog".into());
        dialog.children.push(menu);
        let (table, _) = element_table(&[dialog], APP, [400, 300]);
        assert_eq!(table.len(), 1);
        assert_eq!(table[0].title.as_deref(), Some("Confirm"));
        assert_eq!(table[0].layer.as_deref(), Some("menu"));
        assert_eq!(table[0].dialog.as_deref(), Some("Delete report?"));
    }

    #[test]
    fn other_apps_names_never_reach_the_wire() {
        assert_eq!(frontmost_for_wire(Some(APP), &private()), Some("FixtureApp".into()));
        assert_eq!(frontmost_for_wire(Some(OTHER), &private()), None);
        assert_eq!(
            frontmost_for_wire(Some(OTHER), &CaptureScope::FullScreen { display: 1 }),
            None
        );
    }
}
