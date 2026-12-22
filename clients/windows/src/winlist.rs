//! Top-level windows and process identity, pure: the real backend reads the
//! raw values with EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
//! IsIconic, DwmGetWindowAttribute (DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS),
//! GetClassNameW, EnumChildWindows (Store app frames only) and the process
//! image path, and hands them here. Process identity is pid plus creation
//! time (GetProcessTimes); a process counts as alive only while a zero-timeout
//! wait on its handle times out (win/probe.rs), never from its exit time.

use freefall_client_core::privacy::{TargetBinding, WindowInfo};

/// A display's number, handle and rect, as plain values.
pub type DisplayAt = (u32, isize, [i32; 4]);

/// Which monitor streams a re-enumerated layout invalidates (#748), pure:
/// a stream (keyed by -(display number)) survives only when its display is
/// still there with the same handle and rect. Plain values, so this runs on
/// any OS; the Windows backend maps its HMONITOR/RECT pairs in and drops the
/// returned keys.
pub fn stale_monitor_keys(old: &[DisplayAt], new: &[DisplayAt]) -> Vec<isize> {
    old.iter()
        .filter(|d| !new.contains(d))
        .map(|(id, ..)| -(*id as isize))
        .collect()
}

/// The numbers of the displays that are there now. A display keeps its number
/// while Freefall runs, also when it is unplugged and comes back. Counting
/// them anew would give the number of the shared screen to another one.
///
/// `known`: every display seen so far, number 1 first; new ones are added.
/// Each is the names of its monitors: several when they show the same picture,
/// and one of them that is still there keeps the display. A monitor that gets
/// a picture of its own leaves the display it shared.
pub fn display_ids(known: &mut Vec<Vec<String>>, now: &[Vec<String>]) -> Vec<u32> {
    let mut ids = Vec::new();
    for names in now {
        let seen = known
            .iter()
            .enumerate()
            .find(|(i, k)| !ids.contains(&(*i as u32 + 1)) && k.iter().any(|name| names.contains(name)));
        let i = match seen {
            Some((i, _)) => i,
            None => {
                for k in known.iter_mut().filter(|k| k.iter().any(|n| !names.contains(n))) {
                    k.retain(|n| !names.contains(n));
                }
                known.push(names.clone());
                known.len() - 1
            }
        };
        ids.push(i as u32 + 1);
    }
    ids
}

/// The exit code of a process that crashed: an error Windows ended it with
/// (0xC0000005 for a bad memory access, 0xCFFFFFFF when it did not respond), an
/// exception nobody caught (.NET 0xE0434352, C++ 0xE06D7363) or a failed check
/// (0x80000003, as Chromium uses it). A console window that is closed gives
/// 0xC000013A, and -1 is what programs and tools use themselves.
pub fn is_crash(exit_code: u32) -> bool {
    matches!(exit_code, 0x8000_0003 | 0xC000_0000..=0xEFFF_FFFF) && exit_code != 0xC000_013A
}

/// A FILETIME (100 ns ticks since 1601) as one number: the process creation
/// time that pins a pid to one process instance.
pub fn filetime(low: u32, high: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

/// One top-level window as EnumWindows reports it, in z-order (topmost first).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawWindow {
    /// HWND as an integer, so this stays OS-neutral.
    pub hwnd: isize,
    pub pid: u32,
    pub visible: bool,
    /// DWMWA_CLOAKED: on another virtual desktop, or a suspended UWP frame.
    pub cloaked: bool,
    pub iconic: bool,
    /// WS_EX_TOOLWINDOW without WS_EX_APPWINDOW (tooltips, floating palettes
    /// still count: they are the app's pixels; only invisible ones are dropped).
    pub tool: bool,
    /// DWMWA_EXTENDED_FRAME_BOUNDS: `[left, top, right, bottom]` in physical
    /// pixels, without the invisible resize borders.
    pub bounds: [i32; 4],
    /// GetClassNameW.
    pub class: String,
    /// A Store app frame's child windows as (class, pid, hwnd); empty otherwise.
    pub hosted: Vec<(String, u32, isize)>,
    /// The window's own process image is ApplicationFrameHost.exe (read only
    /// for windows of FRAME_HOST_CLASS).
    pub frame_host: bool,
    /// Another process of the same program that this window was opened for:
    /// it has the window this one belongs to. 0 for none.
    pub opener: u32,
}

/// The frame every Store (UWP) app is drawn in. It belongs to
/// ApplicationFrameHost.exe, which all Store apps share.
pub const FRAME_HOST_CLASS: &str = "ApplicationFrameWindow";
/// The Store app's own window inside that frame, owned by the app's process.
pub const CORE_WINDOW_CLASS: &str = "Windows.UI.Core.CoreWindow";
/// The process that draws every Store app frame.
pub const FRAME_HOST_IMAGE: &str = "ApplicationFrameHost.exe";

/// Top-level windows of the Windows shell that explorer.exe owns besides its
/// folder windows: the desktop (Progman, WorkerW), the taskbars, and the
/// desktop window's own class.
pub const SHELL_CLASSES: [&str; 5] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "#32769",
];

/// The window class is one of the shell's desktop or taskbar windows.
pub fn is_shell_window(class: &str) -> bool {
    SHELL_CLASSES.contains(&class)
}

/// Window classes of a File Explorer folder window.
pub const FOLDER_CLASSES: [&str; 2] = ["CabinetWClass", "ExploreWClass"];

/// The windows UI Automation reads for a target, from its windows as
/// (hwnd, class) in the order given. File Explorer owns the desktop and the
/// taskbars too; reading those returns the desktop icons instead of the open
/// folder, so while the target has a folder window the shell's windows (and
/// any window whose class could not be read) are left out. Without a folder
/// window nothing changes, for File Explorer and every other app.
pub fn ax_windows(windows: &[(isize, &str)]) -> Vec<isize> {
    let folder = windows.iter().any(|(_, class)| FOLDER_CLASSES.contains(class));
    windows
        .iter()
        .filter(|(_, class)| !folder || !(class.is_empty() || is_shell_window(class)))
        .map(|(h, _)| *h)
        .collect()
}

/// A window of the target as `other_windows` needs it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppWindow {
    pub hwnd: isize,
    /// GetWindow(GW_OWNER), 0 for none: a dialog, menu or palette has one.
    pub owner: isize,
    /// GetWindowTextW.
    pub title: String,
    /// WS_EX_TOPMOST: over the others whether it is used or not.
    pub always_on_top: bool,
    /// `[left, top, width, height]` in screen pixels.
    pub rect: [f64; 4],
}

/// The windows of an app that are not its window in front, nor a dialog, menu
/// or palette of that one, from its windows topmost first. Two chats of one
/// app look alike in the element table, so the ones from here carry their
/// window's title. The front one is the window with the keyboard
/// (`foreground`), or the topmost when the app is in the background. A window
/// without a title (a menu, a tooltip) is never named, and one on another
/// screen, outside the picture of `region`, does not count.
pub fn other_windows(windows: &[AppWindow], foreground: isize, region: [f64; 4]) -> Vec<isize> {
    let meets = |a: f64, len: f64, b: f64, blen: f64| a < b + blen && b < a + len;
    let shown = |w: &&AppWindow| {
        meets(w.rect[0], w.rect[2], region[0], region[2]) && meets(w.rect[1], w.rect[3], region[1], region[3])
    };
    let windows: Vec<&AppWindow> = windows.iter().filter(shown).collect();
    // The window a dialog or menu belongs to. An owner that is not on screen
    // (some apps have a hidden one for all their windows) does not count.
    let main = |hwnd: isize| {
        let mut at = windows.iter().find(|w| w.hwnd == hwnd)?;
        for _ in 0..windows.len() {
            match windows.iter().find(|w| w.hwnd == at.owner) {
                Some(owner) => at = owner,
                None => break,
            }
        }
        Some(at).filter(|w| !w.title.trim().is_empty())
    };
    let mains = || windows.iter().filter_map(|w| main(w.hwnd));
    let Some(front) = main(foreground)
        .or_else(|| mains().find(|w| !w.always_on_top))
        .or_else(|| mains().next())
    else {
        return Vec::new();
    };
    let other = |w: &&&AppWindow| main(w.hwnd).is_some_and(|m| m.hwnd != front.hwnd);
    windows.iter().filter(other).map(|w| w.hwnd).collect()
}

/// The image path names the Store frame host (any folder, any case).
pub fn is_frame_host_image(image_path: &str) -> bool {
    image_path
        .rsplit(['\\', '/'])
        .next()
        .is_some_and(|f| f.eq_ignore_ascii_case(FRAME_HOST_IMAGE))
}

/// The app process a top-level window belongs to, and the window UI
/// Automation starts from. A Store app frame is attributed to the app's own
/// process through its CoreWindow child, so binding Calculator never binds
/// the frame host that draws every Store app. Only a window whose class is
/// the frame's *and* whose process is ApplicationFrameHost.exe is
/// re-attributed: any other program can register that class name. A frame
/// without that child (the app is suspended) stays with the frame host and
/// never matches a Store app target. (From public #75 by Kaviraj19.)
///
/// Edge, Chrome and Firefox open the file dialog of a page from a second
/// process of their own. It belongs to the window it was opened for.
pub fn owner(w: &RawWindow) -> (u32, isize) {
    if w.opener != 0 {
        return (w.opener, w.hwnd);
    }
    if w.class == FRAME_HOST_CLASS && w.frame_host {
        // During a transition, picking the first CoreWindow can bind a different
        // app as the enumeration order changes. Wait for one unambiguous owner.
        let mut candidates = w
            .hosted
            .iter()
            .filter(|(class, pid, _)| class == CORE_WINDOW_CLASS && *pid != w.pid);
        if let (Some((_, pid, hwnd)), None) = (candidates.next(), candidates.next())
            && *pid != 0
            && *hwnd != 0
        {
            return (*pid, *hwnd);
        }
    }
    (w.pid, w.hwnd)
}

/// Which process opened a window that belongs to another one (GW_OWNER), 0
/// for its own. `chain`: the process of each window it belongs to, the nearest
/// first. The first other process counts, and only when it runs the same
/// program file: a window of another program stays that program's.
pub fn opener(pid: u32, chain: &[u32], image: &dyn Fn(u32) -> Option<String>) -> u32 {
    match chain.iter().find(|p| **p != pid) {
        Some(&other) if pid != 0 && other != 0 => match (image(pid), image(other)) {
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(&b) => other,
            _ => 0,
        },
        _ => 0,
    }
}

impl RawWindow {
    pub fn on_screen(&self) -> bool {
        self.visible
            && !self.cloaked
            && !self.iconic
            && self.bounds[2] > self.bounds[0]
            && self.bounds[3] > self.bounds[1]
    }
    pub fn rect(&self) -> [f64; 4] {
        let [l, t, r, b] = self.bounds;
        [l as f64, t as f64, (r - l) as f64, (b - t) as f64]
    }
}

/// Visible windows (not cloaked, not minimized) with their owning app
/// instance; windows whose process start time cannot be read are left out
/// (they can never match a binding), and so are the shell's surfaces
/// ([`SHELL_CLASSES`]). Order kept: topmost first.
pub fn window_infos(raws: &[RawWindow], start_time: &dyn Fn(u32) -> Option<u64>) -> Vec<(isize, WindowInfo)> {
    raws.iter()
        .filter(|w| w.visible && !is_shell_window(&w.class))
        .filter_map(|w| {
            let (pid, _) = owner(w);
            let start_time = start_time(pid)?;
            Some((
                w.hwnd,
                WindowInfo {
                    owner: TargetBinding { pid, start_time },
                    rect: w.rect(),
                    on_screen: w.on_screen(),
                },
            ))
        })
        .collect()
}

/// The target's windows to capture in Private mode, bottom first (paint
/// order), so where two of its windows overlap the upper one wins.
pub fn paint_order(windows: &[(isize, WindowInfo)], binding: TargetBinding) -> Vec<(isize, [f64; 4])> {
    windows
        .iter()
        .rev()
        .filter(|(_, w)| w.owner == binding && w.on_screen)
        .map(|(h, w)| (*h, w.rect))
        .collect()
}

/// The target's topmost on-screen window containing `(x, y)` (global
/// physical pixels), ignoring other apps' windows in front of it.
/// Background mouse and wheel messages go to this window even when another
/// app covers it.
pub fn window_at(windows: &[(isize, WindowInfo)], binding: TargetBinding, x: f64, y: f64) -> Option<isize> {
    windows
        .iter()
        .find(|(_, w)| {
            w.owner == binding
                && w.on_screen
                && x >= w.rect[0]
                && x < w.rect[0] + w.rect[2]
                && y >= w.rect[1]
                && y < w.rect[1] + w.rect[3]
        })
        .map(|(h, _)| *h)
}

/// The app's window that Background keys belong to. `windows`: its windows on
/// screen, bottom first, each with the main window it belongs to (a dialog
/// belongs to the window that opened it). `used`: the main windows Freefall
/// acted in, the latest last; that one or, once it is closed, the one before.
/// The person may be using another window of the same app, so one Freefall
/// never acted in is taken only when it is the app's only one and none of
/// `used` is `open` any more (a minimized one is).
pub fn window_for_keys(windows: &[(isize, isize)], used: &[isize], open: &dyn Fn(isize) -> bool) -> Option<isize> {
    let of = |main: &isize| windows.iter().rev().find(|(_, m)| m == main).map(|(h, _)| *h);
    let (top, main) = windows.last()?;
    let only = || (windows.iter().all(|(_, m)| m == main) && !used.iter().any(|m| open(*m))).then_some(*top);
    used.iter().rev().find_map(of).or_else(only)
}

/// The main windows of `windows` that opened after Freefall last looked. They
/// answer what it did, such as a message box or a new mail. `titled`: the
/// app's active windows with a title bar, as in `window_for_keys`; menus and
/// tooltips have none. `seen`: all its windows then. A new dialog of a
/// window that was there says nothing: the person may have opened it.
pub fn opened(titled: &[(isize, isize)], seen: &[isize]) -> Vec<isize> {
    let new = titled
        .iter()
        .filter(|(h, main)| !seen.contains(h) && !seen.contains(main));
    new.map(|(_, main)| *main).collect()
}

/// An open menu that is a window of its own and takes the keyboard, although it
/// has no title bar: a right-click menu of Qt.
pub fn is_open_menu(class: &str) -> bool {
    let class = class.to_ascii_lowercase();
    class.starts_with("qt") && class.contains("popup")
}

/// The control of `window` that Background keys go to: the one with the
/// focus; when Windows reports none (the app is in the background), the
/// caret's, then `clicked` (where Freefall last clicked or typed), then the
/// window itself. None when the keyboard is in another window of the app.
pub fn control_for_keys(
    [focus, caret, active]: [isize; 3],
    clicked: isize,
    window: isize,
    belongs: &dyn Fn(isize) -> bool,
) -> Option<isize> {
    if [focus, active].into_iter().any(|h| h != 0 && !belongs(h)) {
        return None;
    }
    let known = [focus, caret, clicked, active].into_iter();
    Some(known.filter(|h| *h != 0).find(|h| belongs(*h)).unwrap_or(window))
}

/// A Tab in this control moves the keyboard to another one: it is a stop of the
/// Tab key, or a text box, and does not ask for the Tab itself, as an editor
/// does. `code` is its answer to WM_GETDLGCODE. Word and Excel are no stops.
pub fn tab_leaves(class: &str, tab_stop: bool, code: isize) -> bool {
    const WANTS_TAB: isize = 0x2 | 0x4; // DLGC_WANTTAB, DLGC_WANTALLKEYS
    (tab_stop || class.to_ascii_lowercase().contains("edit")) && code & WANTS_TAB == 0
}

/// Windows of apps that draw their own text fields and drop text that comes
/// while they do not have the keyboard: WPF, Java, Tk, Chromium and Electron,
/// File Explorer, Store apps.
const DROPS_TEXT: [&str; 8] = [
    "hwndwrapper[",
    "sunawt",
    "tktoplevel",
    "tkchild",
    "chrome_",
    "cabinetwclass",
    "windows.ui.",
    "microsoft.ui.",
];

/// A window of this class takes typed text although its app has the keyboard
/// nowhere, as with another app in front: a standard text box, Qt, Firefox,
/// Emacs, gVim.
/// The frame around other controls does not. Any other window that draws
/// everything itself, such as a terminal, is taken to do so.
pub fn takes_text_unfocused(class: &str, has_children: bool) -> bool {
    let class = class.to_ascii_lowercase();
    let is = |start: &str| class.starts_with(start);
    // Windows Forms puts its own name around it: WindowsForms10.EDIT.app.0.x
    let text_box =
        is("edit") || is("richedit") || is("scintilla") || class.contains(".edit.") || class.contains(".richedit");
    let draws_itself = (is("qt") && class.contains("qwindow")) || is("mozilla") || is("emacs") || is("vim");
    text_box || draws_itself || (!has_children && !DROPS_TEXT.iter().any(|c| is(c)))
}

/// The keyboard is nowhere in an app that shows a web page: Windows reports no
/// focus, and Freefall did not last click in a control outside the page. A key
/// sent to the window then reaches neither the page nor anything else.
/// `in_page`: the window is the page's, not the app's own control.
pub fn page_misses_keys([focus, caret, _]: [isize; 3], clicked: isize, in_page: &dyn Fn(isize) -> bool) -> bool {
    focus == 0 && [caret, clicked].into_iter().all(|h| h == 0 || in_page(h))
}

/// Local suggestions for `--private`. Keep the spelling of the topmost
/// instance and use the same ASCII case folding as `exe_matches`. The shell's
/// surfaces are left out as in `window_infos`: explorer is a target only while
/// a folder is open.
pub fn private_app_names(
    windows: &[RawWindow],
    start_time: &dyn Fn(u32) -> Option<u64>,
    image: &dyn Fn(u32) -> Option<String>,
) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut names = std::collections::BTreeMap::new();
    for window in windows.iter().filter(|w| w.on_screen() && !is_shell_window(&w.class)) {
        let (pid, _) = owner(window);
        // As in window_infos, omit processes that cannot supply a binding.
        if !seen.insert(pid) || start_time(pid).is_none() {
            continue;
        }
        let Some(path) = image(pid) else {
            continue;
        };
        let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
        let key = name.to_ascii_lowercase();
        // The brain checks target_app with str.isprintable(). Do not list a
        // name it will reject or let direction controls reorder the output.
        // LibreOffice's windows belong to soffice.bin; no other app is known
        // to show windows from a program that is not an .exe.
        if !(key.ends_with(".exe") || key == "soffice.bin")
            || key == ".exe"
            || !freefall_pycompat::text::is_printable(name)
            || is_frame_host_image(name)
            || exe_matches(&key, TERMINAL)
        {
            continue;
        }
        names.entry(key).or_insert_with(|| name.to_string());
    }
    names.into_values().collect()
}

/// `--private NAME`: the executable's file stem, case-insensitive
/// (`notepad`, `Notepad.exe` and a full path all match notepad.exe).
pub fn exe_matches(image_path: &str, name: &str) -> bool {
    let file = image_path.rsplit(['\\', '/']).next().unwrap_or(image_path);
    let stem = file
        .strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".EXE"))
        .unwrap_or(file);
    let name = name.trim();
    let want = name.rsplit(['\\', '/']).next().unwrap_or(name);
    let want = want
        .strip_suffix(".exe")
        .or_else(|| want.strip_suffix(".EXE"))
        .unwrap_or(want);
    !want.is_empty() && stem.eq_ignore_ascii_case(want)
}

/// The programs behind a name people use for an app when the two differ
/// (Word is WINWORD.EXE). Only names the app itself shows; no guesses.
fn programs_called(name: &str) -> &'static [&'static str] {
    let name = name.to_ascii_lowercase();
    match name.strip_prefix("microsoft ").unwrap_or(&name) {
        "word" => &["winword"],
        "excel" => &["excel"],
        "powerpoint" => &["powerpnt"],
        "onenote" => &["onenote"],
        // The new one and the classic one: both show just "Outlook".
        "outlook" => &["olk", "outlook"],
        "teams" => &["ms-teams"],
        "edge" => &["msedge"],
        "paint" => &["mspaint"],
        "calculator" => &["CalculatorApp"],
        "snipping tool" => &["SnippingTool"],
        "settings" => &["SystemSettings"],
        "file explorer" => &["explorer"],
        "task manager" => &["Taskmgr"],
        "vs code" | "visual studio code" => &["Code"],
        "whatsapp" => &["WhatsApp.Root", "WhatsApp"],
        "google chrome" => &["chrome"],
        "mozilla firefox" => &["firefox"],
        "vlc media player" => &["vlc"],
        // Its own windows say Writer, Calc and so on; all belong to one program.
        "libreoffice"
        | "libreoffice writer"
        | "libreoffice calc"
        | "libreoffice impress"
        | "libreoffice draw"
        | "soffice"
        | "soffice.exe" => &["soffice.bin"],
        _ => &[],
    }
}

/// Pick the app instance for `--private NAME`: the process of the topmost
/// visible window whose executable matches, else of one of the programs
/// people call by that name ([`programs_called`]; when the name is one of
/// theirs too, as for Outlook, the topmost of them). A window's title never
/// counts: any program can write any name there. `image` answers the image path
/// of a pid (QueryFullProcessImageNameW).
pub fn find_target(
    windows: &[(isize, WindowInfo)],
    name: &str,
    image: &dyn Fn(u32) -> Option<String>,
) -> Result<TargetBinding, String> {
    let name = name.trim();
    if let Some(refused) = refusal(name) {
        return Err(refused);
    }
    let topmost = |is_it: &dyn Fn(&str) -> bool| {
        windows
            .iter()
            .filter(|(_, w)| w.on_screen)
            .find(|(_, w)| image(w.owner.pid).is_some_and(|p| is_it(&p)))
            .map(|(_, w)| w.owner)
    };
    let called = programs_called(name);
    let one_of_them = |p: &str| called.iter().any(|program| exe_matches(p, program));
    let exact = if one_of_them(name) {
        None // several programs have this name: the topmost, below
    } else {
        topmost(&|p| exe_matches(p, name))
    };
    exact.or_else(|| topmost(&one_of_them)).ok_or_else(|| {
        let missing = format!("no visible window of an app named {name:?}; start it first");
        // Windows Terminal draws cmd, PowerShell and every other console
        // program it hosts, so those have no window of their own and
        // `--private cmd` finds nothing (public #919). Binding Windows
        // Terminal instead would share every Terminal window and every
        // tab, other programs' included, so Private mode never does that
        // and the hint does not suggest it.
        let terminal = windows
            .iter()
            .any(|(_, w)| w.on_screen && image(w.owner.pid).is_some_and(|p| exe_matches(&p, TERMINAL)));
        if terminal && !exe_matches(name, TERMINAL) {
            let stem = name.rsplit(['\\', '/']).next().unwrap_or(name);
            format!(
                "{missing}. If it runs in Windows Terminal, Private mode cannot share it: Windows \
                     Terminal shows it inside a window whose tabs can hold other programs. Start it in \
                     a console window of its own (conhost.exe {stem}) and try again"
            )
        } else {
            missing
        }
    })
}

/// The executable that hosts console programs on Windows 11 (public #919).
const TERMINAL: &str = "WindowsTerminal";

/// Names Private mode never binds, whatever is on screen: each one draws
/// windows that belong to other programs.
fn refusal(name: &str) -> Option<String> {
    // Windows Terminal holds many tabs, each running its own program, so
    // binding it could show or type into the wrong tab (public #919).
    if exe_matches(name, TERMINAL) {
        return Some(
            "Private mode cannot share Windows Terminal: its tabs can hold other programs, so \
             the agent could see or type into the wrong one. Start the shell in a console window \
             of its own (for example conhost.exe powershell) and name the shell instead (--private \
             powershell)"
                .to_string(),
        );
    }
    // ApplicationFrameHost draws the frame of every Store app. A frame whose
    // app cannot be read (suspended, starting) stays with it, so binding it
    // could share another Store app's window (public #1240).
    if exe_matches(name, FRAME_HOST_IMAGE) {
        return Some(
            "Private mode cannot share ApplicationFrameHost: it draws the frame of every Store \
             app, so the agent could see another app. Name the Store app itself instead (for \
             example Notepad or CalculatorApp)"
                .to_string(),
        );
    }
    None
}

/// The most windows a no-match report lists.
const MAX_CONSIDERED: usize = 40;
/// The most characters of a window title a no-match report shows.
const MAX_TITLE: usize = 60;

/// [`find_target`] over the raw window list. When no window matches, the
/// error lists the visible top-level windows that were considered (title,
/// process file name, and why each does not count), so a user can report
/// what Freefall saw (public #1240, #863). `title` reads a window's title
/// (GetWindowTextW); it is only called on that failure path.
pub fn find_target_in(
    raws: &[RawWindow],
    name: &str,
    start_time: &dyn Fn(u32) -> Option<u64>,
    image: &dyn Fn(u32) -> Option<String>,
    title: &dyn Fn(isize) -> String,
) -> Result<TargetBinding, String> {
    let name = name.trim();
    if let Some(refused) = refusal(name) {
        return Err(refused);
    }
    find_target(&window_infos(raws, start_time), name, image).map_err(|missing| {
        let lines = considered(raws, start_time, image, title);
        if lines.is_empty() {
            return format!("{missing}. No visible window was found at all");
        }
        // An app inside Windows Terminal has no window here to restore or to name.
        let or_else = if missing.ends_with("start it first") {
            " If it is minimized, restore it. If its program has another name in this list, type that one."
        } else {
            ""
        };
        format!(
            "{missing}.{or_else} Windows considered (titles can name your files; edit them before \
             sharing this):\n{}",
            lines.join("\n")
        )
    })
}

/// One line per visible top-level window, topmost first: title, process
/// file name (never the folder), pid, and why it counts or not.
fn considered(
    raws: &[RawWindow],
    start_time: &dyn Fn(u32) -> Option<u64>,
    image: &dyn Fn(u32) -> Option<String>,
    title: &dyn Fn(isize) -> String,
) -> Vec<String> {
    let visible: Vec<&RawWindow> = raws.iter().filter(|w| w.visible).collect();
    let mut lines: Vec<String> = visible
        .iter()
        .take(MAX_CONSIDERED)
        .map(|w| {
            let (pid, _) = owner(w);
            let path = image(pid);
            let file = path
                .as_deref()
                .map(|p| p.rsplit(['\\', '/']).next().unwrap_or(p).to_string())
                .unwrap_or_else(|| "(process not readable)".to_string());
            let state = if start_time(pid).is_none() {
                "process not readable, so never matched"
            } else if w.class == FRAME_HOST_CLASS && w.frame_host && pid == w.pid {
                "Store app frame whose app was not found (suspended or starting)"
            } else if w.cloaked {
                "cloaked (another desktop, or a suspended Store app)"
            } else if w.iconic {
                "minimized"
            } else if !w.on_screen() {
                "zero size"
            } else {
                "on screen"
            };
            let t = title(w.hwnd);
            let mut shown: String = t.chars().take(MAX_TITLE).collect();
            if t.chars().count() > MAX_TITLE {
                shown.push('…');
            }
            format!("  {shown:?} {file} (pid {pid}): {state}")
        })
        .collect();
    if visible.len() > MAX_CONSIDERED {
        lines.push(format!("  … and {} more", visible.len() - MAX_CONSIDERED));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(hwnd: isize, pid: u32, bounds: [i32; 4]) -> RawWindow {
        RawWindow {
            hwnd,
            pid,
            visible: true,
            bounds,
            ..Default::default()
        }
    }

    #[test]
    fn the_windows_that_are_not_in_front_are_told_apart() {
        let w = |hwnd, owner, title: &str| AppWindow {
            hwnd,
            owner,
            title: title.into(),
            always_on_top: false,
            rect: [0.0, 0.0, 400.0, 300.0],
        };
        let other_windows = |all: &[AppWindow], front| other_windows(all, front, [0.0, 0.0, 1920.0, 1080.0]);
        let (ben, ann) = (w(1, 0, "Ben - Chat"), w(2, 0, "Ann - Chat"));
        let two = [ben.clone(), ann.clone()];
        assert_eq!(other_windows(&two, 0), [2], "in the background the topmost is in front");
        assert_eq!(other_windows(&two, 99), [2], "another app has the keyboard");
        assert_eq!(other_windows(&two, 2), [1], "the one with the keyboard is in front");
        assert!(other_windows(&two[..1], 0).is_empty());
        assert!(other_windows(&[], 0).is_empty());

        // A dialog and its menu belong to the window that opened them.
        let (ask, menu) = (w(3, 1, "Delete chat?"), w(4, 3, ""));
        let open = [menu.clone(), ask.clone(), ben.clone(), ann.clone()];
        assert_eq!(other_windows(&open, 3), [2]);
        assert_eq!(other_windows(&open, 2), [4, 3, 1]);
        // A menu nobody owns is neither in front nor another window.
        assert_eq!(other_windows(&[w(4, 0, ""), ben.clone(), ann.clone()], 0), [2]);
        // An owner that is not on screen does not join its windows.
        assert_eq!(other_windows(&[w(1, 7, "Ben"), w(2, 7, "Ann")], 0), [2]);
        // A small window that always floats on top is not the one in use.
        let mut call = w(5, 0, "Call");
        call.always_on_top = true;
        assert_eq!(other_windows(&[call.clone(), ben.clone()], 0), [5]);
        assert_eq!(other_windows(&[call.clone(), ben], 5), [1]);
        assert!(other_windows(&[call], 0).is_empty());
        // The one with the keyboard is on the second screen, out of the picture.
        let mut away = w(6, 0, "Notes");
        away.rect[0] = 1920.0;
        assert!(other_windows(&[away.clone(), ann.clone()], 6).is_empty());
        assert_eq!(other_windows(&[away, ann.clone(), w(1, 0, "Ben - Chat")], 6), [1]);
        // Owners in a circle end.
        assert!(other_windows(&[w(1, 2, "a"), w(2, 1, "b")], 1).len() < 2);
    }

    #[test]
    fn filetime_joins_the_halves() {
        assert_eq!(filetime(0x0000_0001, 0x01DB_0000), 0x01DB_0000_0000_0001);
    }

    #[test]
    fn lists_visible_uncloaked_windows_with_their_instance() {
        let mut cloaked = raw(3, 20, [0, 0, 100, 100]);
        cloaked.cloaked = true;
        let mut minimized = raw(4, 10, [0, 0, 100, 100]);
        minimized.iconic = true;
        let mut hidden = raw(5, 10, [0, 0, 100, 100]);
        hidden.visible = false;
        let raws = [
            raw(1, 10, [100, 50, 500, 350]),
            raw(2, 99, [0, 0, 10, 10]),
            cloaked,
            minimized,
            hidden,
        ];
        let start = |pid: u32| (pid != 99).then_some(pid as u64 * 1000);
        let list = window_infos(&raws, &start);
        assert_eq!(list.len(), 3, "hidden and unreadable processes dropped: {list:?}");
        assert_eq!(
            list[0].1,
            WindowInfo {
                owner: TargetBinding {
                    pid: 10,
                    start_time: 10000
                },
                rect: [100.0, 50.0, 400.0, 300.0],
                on_screen: true
            }
        );
        assert!(!list[1].1.on_screen, "cloaked is not on screen");
        assert!(!list[2].1.on_screen, "minimized is not on screen");
    }

    #[test]
    fn a_store_app_frame_belongs_to_the_app_not_the_frame_host() {
        let mut frame = raw(1, 500, [0, 0, 300, 400]);
        frame.class = FRAME_HOST_CLASS.into();
        frame.frame_host = true;
        frame.hosted = vec![
            ("ApplicationFrameTitleBarWindow".into(), 500, 11),
            (CORE_WINDOW_CLASS.into(), 42, 12),
        ];
        assert_eq!(owner(&frame), (42, 12), "the app's process, read from its CoreWindow");
        // The class name alone is not enough: any program can register it.
        let mut imposter = frame.clone();
        imposter.frame_host = false;
        assert_eq!(
            owner(&imposter),
            (500, 1),
            "not ApplicationFrameHost.exe: never re-attributed"
        );
        let list = window_infos(&[frame.clone()], &|pid| Some(pid as u64));
        let names = private_app_names(
            std::slice::from_ref(&frame),
            &|pid| Some(pid as u64),
            &|pid| match pid {
                42 => Some(r"C:\Apps\CalculatorApp.exe".into()),
                _ => Some(FRAME_HOST_IMAGE.into()),
            },
        );
        assert_eq!(names, ["CalculatorApp.exe"]);
        assert_eq!(
            (list[0].0, list[0].1.owner.pid),
            (1, 42),
            "the frame is listed (captured) as the app's window"
        );
        // Suspended: the CoreWindow is gone, the frame stays with the host.
        frame.hosted.truncate(1);
        assert_eq!(owner(&frame), (500, 1));
        // Only the frame class is re-attributed, never an ordinary window.
        let mut other = raw(2, 7, [0, 0, 1, 1]);
        other.hosted = vec![(CORE_WINDOW_CLASS.into(), 42, 12)];
        assert_eq!(owner(&other), (7, 2));
    }

    /// Edge's "Open" as measured: process 8904 opened it for a window of 6220.
    #[test]
    fn a_window_opened_by_a_helper_process_belongs_to_its_program() {
        let edge = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
        let image = |pid: u32| match pid {
            6220 => Some(edge.to_string()),
            8904 => Some(edge.to_uppercase()),
            70 => Some(r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\msedgewebview2.exe".into()),
            71 => Some(r"C:\Copy\msedge.exe".into()),
            7000 => Some(edge.to_string()), // another profile, a browser of its own
            _ => None,                      // it exited, or it may not be read
        };
        assert_eq!(opener(8904, &[6220], &image), 6220);
        assert_eq!(
            opener(8904, &[8904, 6220], &image),
            6220,
            "\"Replace it?\" over that dialog"
        );
        assert_eq!(opener(6220, &[6220], &image), 0, "the program's own dialog");
        assert_eq!(opener(6220, &[], &image), 0, "a main window");
        for other in [70, 71, 72] {
            assert_eq!(opener(other, &[6220], &image), 0, "another program: {other}");
            assert_eq!(
                opener(8904, &[other, 6220], &image),
                0,
                "opened for another program: {other}"
            );
        }
        assert_eq!(opener(8904, &[7000], &image), 7000);
        assert_eq!(opener(8904, &[7000, 6220], &image), 7000, "the nearest one counts");
        assert_eq!(opener(8904, &[0], &image), 0);
        assert_eq!(opener(0, &[6220], &image), 0);

        let mut dialog = raw(5, 8904, [0, 0, 625, 480]);
        dialog.opener = 6220;
        assert_eq!(owner(&dialog), (6220, 5), "read from the dialog itself");
        let page = raw(1, 6220, [0, 0, 1024, 728]);
        // The same for a window of the other profile: not ours.
        let mut other = raw(6, 8904, [0, 0, 625, 480]);
        other.opener = 7000;
        let list = window_infos(&[other, dialog, page], &|pid| Some(pid as u64));
        let app = TargetBinding {
            pid: 6220,
            start_time: 6220,
        };
        let order: Vec<isize> = paint_order(&list, app).iter().map(|(h, _)| *h).collect();
        assert_eq!(order, [1, 5], "in the picture, over the page");
        assert_eq!(window_at(&list, app, 300.0, 200.0), Some(5), "a click goes to it");
    }

    #[test]
    fn ambiguous_or_stale_core_windows_do_not_bind_by_enumeration_order() {
        let mut frame = raw(1, 500, [0, 0, 300, 400]);
        frame.class = FRAME_HOST_CLASS.into();
        frame.frame_host = true;
        let core = |pid, hwnd| (CORE_WINDOW_CLASS.to_owned(), pid, hwnd);
        for children in [
            vec![core(42, 12), core(43, 13)],
            vec![core(43, 13), core(42, 12)],
            vec![core(42, 12), core(42, 13)],
            vec![core(0, 12)],
            vec![core(42, 0)],
        ] {
            frame.hosted = children;
            assert_eq!(owner(&frame), (500, 1));
        }
        frame.hosted = vec![core(42, 12)];
        assert_eq!(owner(&frame), (42, 12));
    }

    #[test]
    fn names_the_frame_host_image_in_any_folder_and_case() {
        assert!(is_frame_host_image(r"C:\Windows\System32\ApplicationFrameHost.exe"));
        assert!(is_frame_host_image(r"C:\WINDOWS\system32\applicationframehost.EXE"));
        // A look-alike name in a writable folder (not a user profile path, which the leak scan refuses).
        assert!(!is_frame_host_image(r"C:\Windows\Temp\ApplicationFrameHost.exe.evil"));
        assert!(!is_frame_host_image(r"C:\x\NotApplicationFrameHost.exe"));
        assert!(!is_frame_host_image(""));
    }

    #[test]
    fn binding_one_store_app_never_captures_another() {
        let frame = |hwnd, app_pid, core| RawWindow {
            class: FRAME_HOST_CLASS.into(),
            frame_host: true,
            hosted: vec![(CORE_WINDOW_CLASS.into(), app_pid, core)],
            ..raw(hwnd, 500, [0, 0, 100, 100])
        };
        let list = window_infos(&[frame(1, 42, 11), frame(2, 43, 12)], &|pid| Some(pid as u64));
        let calculator = TargetBinding {
            pid: 42,
            start_time: 42,
        };
        let order = paint_order(&list, calculator);
        assert_eq!(
            order.iter().map(|(h, _)| *h).collect::<Vec<_>>(),
            vec![1],
            "only Calculator's frame, not every Store app"
        );
        let host = TargetBinding {
            pid: 500,
            start_time: 500,
        };
        assert!(
            paint_order(&list, host).is_empty(),
            "the frame host owns no attributed frame"
        );
    }

    /// The desktop from public #1240: Store Notepad and Store Calculator,
    /// both drawn in frames that belong to ApplicationFrameHost (pid 500),
    /// a frame whose app is suspended, and a program that registers the
    /// frame's class name to pass for a Store app.
    fn store_desktop() -> Vec<RawWindow> {
        let frame = |hwnd, hosted: Vec<(String, u32, isize)>| RawWindow {
            class: FRAME_HOST_CLASS.into(),
            frame_host: true,
            hosted,
            ..raw(hwnd, 500, [0, 0, 400, 300])
        };
        let title_bar = ("ApplicationFrameTitleBarWindow".to_string(), 500, 90);
        vec![
            frame(1, vec![title_bar.clone(), (CORE_WINDOW_CLASS.into(), 42, 11)]),
            frame(2, vec![title_bar.clone(), (CORE_WINDOW_CLASS.into(), 43, 12)]),
            frame(3, vec![title_bar]),
            RawWindow {
                class: FRAME_HOST_CLASS.into(),
                hosted: vec![(CORE_WINDOW_CLASS.into(), 42, 11)],
                ..raw(4, 600, [0, 0, 400, 300])
            },
        ]
    }

    fn store_image(pid: u32) -> Option<String> {
        Some(
            match pid {
                500 => r"C:\Windows\System32\ApplicationFrameHost.exe",
                42 => r"C:\Program Files\WindowsApps\Microsoft.WindowsNotepad_8wekyb3d8bbwe\Notepad\Notepad.exe",
                43 => r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_8wekyb3d8bbwe\CalculatorApp.exe",
                600 => r"C:\Tools\lookalike.exe",
                _ => return None,
            }
            .to_string(),
        )
    }

    #[test]
    fn store_notepad_is_found_through_the_frame_host_and_shares_only_its_frame() {
        let raws = store_desktop();
        let start = |pid: u32| Some(pid as u64 * 10);
        let notitle = |_| String::new();
        let notepad = find_target_in(&raws, "Notepad", &start, &store_image, &notitle).unwrap();
        assert_eq!(
            notepad,
            TargetBinding {
                pid: 42,
                start_time: 420
            },
            "the app, not the frame host"
        );
        // What Private mode captures: Notepad's frame only. Calculator's
        // frame, the suspended frame and the look-alike all belong to other
        // processes, although the look-alike hosts a CoreWindow of pid 42.
        let list = window_infos(&raws, &start);
        let shared: Vec<isize> = paint_order(&list, notepad).iter().map(|(h, _)| *h).collect();
        assert_eq!(shared, vec![1]);
        let calculator = find_target_in(&raws, "calculatorapp.exe", &start, &store_image, &notitle).unwrap();
        assert_eq!(calculator.pid, 43);
        let shared: Vec<isize> = paint_order(&list, calculator).iter().map(|(h, _)| *h).collect();
        assert_eq!(shared, vec![2]);
    }

    #[test]
    fn the_frame_host_itself_is_never_bound() {
        // Binding ApplicationFrameHost would share every frame it still
        // owns, such as another Store app's suspended or starting frame
        // (here window 3). Refused in any spelling, on screen or not.
        let raws = store_desktop();
        let start = |pid: u32| Some(pid as u64);
        for name in [
            "ApplicationFrameHost",
            "applicationframehost.EXE",
            r"C:\Windows\System32\ApplicationFrameHost.exe",
        ] {
            let e = find_target_in(&raws, name, &start, &store_image, &|_| String::new()).unwrap_err();
            assert!(e.contains("cannot share ApplicationFrameHost"), "{name}: {e}");
            assert!(!e.contains("Windows considered"), "a refusal lists nothing: {e}");
            let e = find_target(&window_infos(&raws, &start), name, &store_image).unwrap_err();
            assert!(e.contains("cannot share ApplicationFrameHost"), "{name}: {e}");
        }
    }

    #[test]
    fn no_match_lists_the_windows_considered() {
        let mut minimized = raw(5, 42, [0, 0, 400, 300]);
        minimized.iconic = true;
        let mut elsewhere = raw(6, 43, [0, 0, 400, 300]);
        elsewhere.cloaked = true;
        let mut hidden = raw(7, 44, [0, 0, 400, 300]);
        hidden.visible = false;
        let mut raws = store_desktop();
        raws.extend([minimized, elsewhere, hidden, raw(8, 77, [0, 0, 400, 300])]);
        // pid 77 (an elevated app, say) cannot be opened.
        let start = |pid: u32| (pid != 77).then_some(pid as u64);
        let title = |h: isize| match h {
            1 => "Untitled - Notepad".to_string(),
            5 => "notes.txt - Notepad".to_string(),
            8 => "x".repeat(100),
            _ => format!("window {h}"),
        };
        let e = find_target_in(&raws, "Word", &start, &store_image, &title).unwrap_err();
        assert!(
            e.starts_with("no visible window of an app named \"Word\"; start it first."),
            "{e}"
        );
        for line in [
            "  \"Untitled - Notepad\" Notepad.exe (pid 42): on screen",
            "  \"window 2\" CalculatorApp.exe (pid 43): on screen",
            "  \"window 3\" ApplicationFrameHost.exe (pid 500): Store app frame whose app was not found",
            "  \"window 4\" lookalike.exe (pid 600): on screen",
            "  \"notes.txt - Notepad\" Notepad.exe (pid 42): minimized",
            "  \"window 6\" CalculatorApp.exe (pid 43): cloaked",
        ] {
            assert!(e.contains(line), "missing {line:?} in:\n{e}");
        }
        assert!(!e.contains("window 7"), "hidden windows are not listed: {e}");
        assert!(
            e.contains(&format!(
                "  \"{}…\" (process not readable) (pid 77): process not readable",
                "x".repeat(60)
            )),
            "{e}"
        );
        assert!(!e.contains("WindowsApps"), "file names only, never folders: {e}");
        // Long lists are cut.
        let many: Vec<RawWindow> = (1..=50).map(|h| raw(h, 9, [0, 0, 1, 1])).collect();
        let e = find_target_in(&many, "Word", &start, &|_| None, &|_| String::new()).unwrap_err();
        assert_eq!(e.lines().count(), 1 + MAX_CONSIDERED + 1, "{e}");
        assert!(e.ends_with("  … and 10 more"), "{e}");
        let e = find_target_in(&[], "Word", &start, &store_image, &title).unwrap_err();
        assert!(e.ends_with("No visible window was found at all"), "{e}");
    }

    #[test]
    fn private_mode_paints_only_the_target_bottom_first() {
        let me = TargetBinding { pid: 10, start_time: 1 };
        let other = TargetBinding { pid: 11, start_time: 1 };
        let reused = TargetBinding { pid: 10, start_time: 2 };
        let w = |owner, x| WindowInfo {
            owner,
            rect: [x, 0.0, 10.0, 10.0],
            on_screen: true,
        };
        let list = vec![
            (1, w(me, 1.0)),
            (2, w(other, 2.0)),
            (3, w(reused, 3.0)),
            (4, w(me, 4.0)),
        ];
        assert_eq!(
            paint_order(&list, me),
            vec![(4, [4.0, 0.0, 10.0, 10.0]), (1, [1.0, 0.0, 10.0, 10.0])]
        );
    }

    #[test]
    fn keys_go_to_the_window_freefall_works_in() {
        const TASK: isize = 1;
        const DIALOG: isize = 2; // opened by TASK
        const MINE: isize = 3; // the person's
        let (task, dialog, mine) = ((TASK, TASK), (DIALOG, TASK), (MINE, MINE));
        for (windows, used, want) in [
            (&[task][..], &[TASK][..], Some(TASK)),
            (&[task, mine], &[TASK], Some(TASK)),
            (&[mine, task], &[TASK], Some(TASK)),
            (&[task, dialog, mine], &[TASK], Some(DIALOG)),
            // The later one, then the one before it once that is closed.
            (&[mine, task], &[TASK, MINE], Some(MINE)),
            (&[mine], &[MINE, TASK], Some(MINE)),
            // Not one of ours: only when the app has no other window.
            (&[mine], &[TASK], Some(MINE)),
            (&[mine], &[], Some(MINE)),
            (&[mine, (4, 4)], &[TASK], None),
            (&[], &[TASK], None),
        ] {
            assert_eq!(window_for_keys(windows, used, &|_| false), want, "{windows:?} {used:?}");
        }
        let minimized = |main| main == TASK;
        assert_eq!(window_for_keys(&[mine], &[TASK], &minimized), None);
        assert_eq!(window_for_keys(&[mine], &[MINE, TASK], &minimized), Some(MINE));
    }

    #[test]
    fn a_window_that_opened_since_belongs_to_the_task() {
        const HELPER: isize = 9; // never on screen
        let seen = [1, 3];
        let new = |titled: &[(isize, isize)]| opened(titled, &seen);
        let none: [isize; 0] = [];
        assert_eq!(new(&[(1, 1), (3, 3)]), none);
        assert_eq!(new(&[(3, 3), (5, 5), (1, 1)]), [5], "a message box or a new mail");
        assert_eq!(new(&[(1, 1), (6, HELPER)]), [HELPER], "Save As of Windows Forms");
        assert_eq!(
            new(&[(1, 1), (3, 3), (7, 3)]),
            none,
            "a dialog of a window that was there"
        );
    }

    #[test]
    fn an_open_menu_of_qt_is_told_by_its_window() {
        assert!(is_open_menu("Qt6121QWindowPopupDropShadowSaveBits"));
        assert!(is_open_menu("Qt5152QWindowPopupSaveBits"));
        for other in ["Qt6121QWindowIcon", "Qt6121QWindowToolSaveBits", "Popup", ""] {
            assert!(!is_open_menu(other), "{other}");
        }
    }

    #[test]
    fn keys_for_a_page_without_the_keyboard_are_not_sent() {
        const HOST: isize = 30;
        const PAGE: isize = 31;
        const BOX: isize = 7;
        let lost = |gui, clicked| page_misses_keys(gui, clicked, &|h| [HOST, PAGE].contains(&h));
        assert!(lost([0, 0, 1], 0), "behind another app, before any click");
        assert!(lost([0, 0, 0], HOST), "the click has not reached the page yet");
        assert!(lost([0, PAGE, 1], PAGE), "a caret without the keyboard");
        assert!(!lost([PAGE, 0, 1], 0), "a field of the page has it");
        assert!(!lost([HOST, 0, 1], HOST));
        assert!(!lost([BOX, 0, 1], 0), "the app's own box has it");
        assert!(!lost([0, BOX, 1], HOST), "its caret stands in one");
        assert!(!lost([0, 0, 1], BOX), "Freefall clicked in one");
    }

    #[test]
    fn keys_go_to_the_focus_then_the_caret_then_where_freefall_clicked() {
        const WINDOW: isize = 1;
        const THEIRS: isize = 20;
        let to = |gui, clicked| control_for_keys(gui, clicked, WINDOW, &|h| h != THEIRS);
        assert_eq!(to([7, 8, 9], 6), Some(7));
        assert_eq!(to([0, 8, 9], 6), Some(8), "no focus (app in the background)");
        assert_eq!(to([0, 0, 9], 6), Some(6));
        assert_eq!(to([0, 0, 9], 0), Some(9));
        assert_eq!(to([0, 0, 0], 0), Some(WINDOW), "the window itself last");
        assert_eq!(to([THEIRS, 8, 9], 6), None, "the person types in another window");
        assert_eq!(to([0, 8, THEIRS], 6), None);
        assert_eq!(to([0, THEIRS, 0], 6), Some(6), "a caret left there says nothing");
    }

    #[test]
    fn text_is_only_sent_where_it_arrives() {
        let text_boxes = [
            "Edit",
            "RichEdit20W",
            "RICHEDIT50W",
            "RichEditD2DPT",
            "Scintilla",
            "WindowsForms10.EDIT.app.0.34f5582_r6_ad1",
            "WindowsForms10.RichEdit20W.app.0.34f5582_r6_ad1",
        ];
        for class in text_boxes {
            assert!(takes_text_unfocused(class, false), "{class}");
        }
        for class in [
            "Qt5152QWindowIcon",
            "Qt6121QWindowIcon",
            "MozillaWindowClass",
            "Emacs",
            "Vim",
        ] {
            assert!(takes_text_unfocused(class, false), "{class}");
            assert!(takes_text_unfocused(class, true), "{class}");
        }
        let drops = [
            "HwndWrapper[DefaultDomain;;ffeefdf9-4d2c-454b-8184-9b341d013081]",
            "SunAwtFrame",
            "TkTopLevel",
            "TkChild",
            "Chrome_WidgetWin_1",
            "CabinetWClass",
            "Windows.UI.Core.CoreWindow",
            "Microsoft.UI.Content.DesktopChildSiteBridge",
        ];
        for class in drops {
            assert!(!takes_text_unfocused(class, false), "{class}");
        }
        // The frame around the text box drops it, a terminal's only window does not.
        for class in ["Notepad", "#32770", "WindowsForms10.Window.8.app.0.34f5582_r6_ad1"] {
            assert!(!takes_text_unfocused(class, true), "{class}");
        }
        for class in ["ConsoleWindowClass", "mintty", "PuTTY"] {
            assert!(takes_text_unfocused(class, false), "{class}");
        }
    }

    #[test]
    fn a_tab_leaves_a_box_but_not_an_editor() {
        for (class, stop, code, leaves) in [
            ("Edit", true, 0x89, true),  // a box with one line
            ("Edit", false, 0x89, true), // the one inside a drop-down
            ("Edit", true, 0x8D, false), // several lines, Notepad
            ("Button", true, 0x2000, true),
            ("WindowsForms10.EDIT.app.0.1", true, 0x89, true),
            ("RICHEDIT50W", true, 0x8E, false),
            ("Scintilla", true, 0x5, false),
            ("EXCEL7", false, 0, false),
            ("_WwG", false, 0, false),
        ] {
            assert_eq!(tab_leaves(class, stop, code), leaves, "{class} {stop} {code:#x}");
        }
    }

    #[test]
    fn private_trims_whitespace_around_the_app_name() {
        assert!(exe_matches(r"C:\Windows\System32\notepad.exe", "  Notepad  "));
        assert!(exe_matches(
            r"C:\Program Files\My App\My App.exe",
            r"  C:\Program Files\My App\My App.exe  ",
        ));
        assert!(!exe_matches(r"C:\x\notepad.exe", "   "));
        let binding = TargetBinding { pid: 1, start_time: 5 };
        let list = vec![(
            1,
            WindowInfo {
                owner: binding,
                rect: [0.0, 0.0, 1.0, 1.0],
                on_screen: true,
            },
        )];
        let image = |_| Some(r"C:\Windows\System32\notepad.exe".to_string());
        assert_eq!(find_target(&list, "  notepad  ", &image).unwrap(), binding);
        let refused = find_target(&list, "  WindowsTerminal  ", &image).unwrap_err();
        assert!(refused.contains("cannot share Windows Terminal"), "{refused}");
    }

    #[test]
    fn listing_checks_each_on_screen_process_once() {
        let mut minimized = raw(1, 1, [0, 0, 10, 10]);
        minimized.iconic = true;
        let mut windows = vec![minimized];
        windows.extend((2..102).map(|i| raw(i, 2, [0, 0, 10, 10])));
        windows.push(raw(102, 3, [0, 0, 10, 10]));
        let checks = std::cell::RefCell::new(Vec::new());
        let start = |pid| {
            checks.borrow_mut().push(pid);
            (pid != 3).then_some(1)
        };
        let image = |pid| {
            assert_eq!(pid, 2);
            Some("Editor.exe".to_string())
        };
        let names = private_app_names(&windows, &start, &image);
        assert_eq!(names, ["Editor.exe"]);
        assert_eq!(checks.into_inner(), [2, 3]);
    }

    #[test]
    fn private_app_names_are_unique_visible_targets_without_paths() {
        let mut hidden = raw(1, 1, [0, 0, 10, 10]);
        hidden.iconic = true;
        let windows = [
            hidden,
            raw(2, 2, [0, 0, 10, 10]),
            raw(3, 2, [0, 0, 10, 10]),
            raw(4, 3, [0, 0, 10, 10]),
            raw(5, 4, [0, 0, 10, 10]),
            raw(6, 5, [0, 0, 10, 10]),
            raw(7, 6, [0, 0, 10, 10]),
        ];
        let image = |pid| match pid {
            2 => Some(r"C:\Apps\笔记.exe".into()),
            3 => Some(r"D:\Apps\My Editor.EXE".into()),
            4 => Some("C:/Tools/my editor.exe".into()),
            5 => Some("C:/Program Files/LibreOffice/program/soffice.bin".into()),
            6 => Some("C:/Tools/viewer.bin".into()),
            _ => panic!("queried a minimized window"),
        };
        let names = private_app_names(&windows, &|_| Some(1), &image);
        let list = window_infos(&windows, &|_| Some(1));
        assert_eq!(names, ["My Editor.EXE", "soffice.bin", "笔记.exe"]);
        for name in names {
            assert!(find_target(&list, &name, &image).is_ok());
        }
    }

    #[test]
    fn explorer_is_offered_only_with_a_folder_open() {
        let window = |hwnd, class: &str| RawWindow {
            class: class.into(),
            ..raw(hwnd, 10, [0, 0, 1920, 1080])
        };
        let mut windows = vec![window(1, "Shell_TrayWnd"), window(2, "Progman")];
        let image = |_| Some(r"C:\Windows\explorer.exe".to_string());
        let start = |_| Some(1);
        assert!(private_app_names(&windows, &start, &image).is_empty());
        assert!(find_target(&window_infos(&windows, &start), "explorer", &image).is_err());
        windows.push(window(3, "CabinetWClass"));
        assert_eq!(private_app_names(&windows, &start, &image), ["explorer.exe"]);
        assert!(find_target(&window_infos(&windows, &start), "explorer", &image).is_ok());
    }

    #[test]
    fn private_app_names_skip_shared_hosts_and_unreadable_images() {
        let images = [
            Some("WindowsTerminal.exe"),
            Some(FRAME_HOST_IMAGE),
            None,
            Some("bad\nname.exe"),
            Some("My\u{00a0}Editor.exe"),
            Some("app\u{200b}.exe"),
            Some("report\u{202e}cod.exe"),
        ];
        let raw_windows: Vec<_> = (0..images.len())
            .map(|i| raw(i as isize, i as u32, [0, 0, 10, 10]))
            .collect();
        let image = |pid: u32| images[pid as usize].map(String::from);
        assert!(private_app_names(&raw_windows, &|_| Some(1), &image).is_empty());
    }

    #[test]
    fn background_hit_test_finds_occluded_target_and_respects_target_z_order() {
        let me = TargetBinding { pid: 10, start_time: 1 };
        let other = TargetBinding { pid: 11, start_time: 1 };
        let reused = TargetBinding { pid: 10, start_time: 2 };
        let win = |owner, rect, on_screen| WindowInfo { owner, rect, on_screen };
        // Topmost first: another app's window covers everything, then an
        // off-screen window of the target, then two overlapping target windows.
        let list = vec![
            (99, win(other, [0.0, 0.0, 500.0, 500.0], true)),
            (98, win(reused, [0.0, 0.0, 500.0, 500.0], true)),
            (1, win(me, [10.0, 10.0, 200.0, 200.0], false)),
            (2, win(me, [50.0, 50.0, 100.0, 100.0], true)),
            (3, win(me, [10.0, 10.0, 200.0, 200.0], true)),
        ];
        // Covered by `other` and `reused`, still resolves the target's topmost window at the point.
        assert_eq!(window_at(&list, me, 75.0, 75.0), Some(2));
        // Outside window 2, inside window 3.
        assert_eq!(window_at(&list, me, 20.0, 20.0), Some(3));
        // Half-open bounds: top-left inclusive, bottom-right exclusive.
        assert_eq!(window_at(&list, me, 10.0, 10.0), Some(3));
        assert_eq!(window_at(&list, me, 210.0, 210.0), None);
        // Outside all target windows and non-finite points return None.
        assert_eq!(window_at(&list, me, 400.0, 400.0), None);
        assert_eq!(window_at(&list, me, f64::NAN, 75.0), None);
    }

    #[test]
    fn finds_the_target_by_executable_name() {
        assert!(exe_matches(r"C:\Windows\System32\notepad.exe", "Notepad"));
        assert!(exe_matches(r"C:\x\freefall-fixture.exe", "freefall-fixture.exe"));
        assert!(!exe_matches(r"C:\x\notepad++.exe", "notepad"));
        assert!(!exe_matches(r"C:\x\a.exe", ""));
        let a = TargetBinding { pid: 1, start_time: 5 };
        let b = TargetBinding { pid: 2, start_time: 6 };
        let w = |owner, on_screen| WindowInfo {
            owner,
            rect: [0.0, 0.0, 1.0, 1.0],
            on_screen,
        };
        let list = vec![(1, w(a, false)), (2, w(b, true)), (3, w(a, true))];
        let image = |pid: u32| {
            Some(if pid == 1 {
                r"C:\a\notepad.exe".to_string()
            } else {
                r"C:\b\calc.exe".to_string()
            })
        };
        assert_eq!(find_target(&list, "notepad", &image).unwrap(), a);
        assert!(
            find_target(&list, "word", &image)
                .unwrap_err()
                .ends_with("start it first")
        );
    }

    #[test]
    fn a_console_program_in_windows_terminal_is_never_bound_to_the_terminal() {
        // public #919, Windows 11: `--private cmd` and `--private powershell`
        // found nothing while both ran, because Windows Terminal owns their
        // windows. Private mode must never fall back to the Terminal (it
        // would share every Terminal window and every tab), and the hint
        // must not tell the user to bind it either.
        let terminal = TargetBinding { pid: 1, start_time: 5 };
        let w = |on_screen| WindowInfo {
            owner: terminal,
            rect: [0.0, 0.0, 1.0, 1.0],
            on_screen,
        };
        let list = vec![(1, w(true)), (2, w(true))];
        let image = |_| Some(r"C:\Program Files\WindowsApps\Terminal\WindowsTerminal.exe".to_string());
        for (name, stem) in [
            ("cmd", "cmd"),
            ("powershell.exe", "powershell.exe"),
            (r"C:\x\pwsh", "pwsh"),
        ] {
            let e = find_target(&list, name, &image).unwrap_err();
            assert!(e.contains("Private mode cannot share it"), "{e}");
            assert!(e.contains(&format!("(conhost.exe {stem})")), "{e}");
            assert!(!e.contains("--private"), "never points at the Terminal: {e}");
        }
        // Naming the Terminal itself is refused (see the test below).
        assert!(find_target(&list, "windowsterminal", &image).is_err());
        // No Terminal on screen: the plain message.
        let hidden = vec![(1, w(false))];
        assert!(
            find_target(&hidden, "cmd", &image)
                .unwrap_err()
                .ends_with("start it first")
        );
    }

    #[test]
    fn windows_terminal_itself_is_refused_in_any_case() {
        // Windows Terminal holds many tabs, so binding it could show or type
        // into the wrong one: `--private WindowsTerminal` is refused even
        // when a Terminal window is on screen, and no window is bound.
        let terminal = TargetBinding { pid: 1, start_time: 5 };
        let w = WindowInfo {
            owner: terminal,
            rect: [0.0, 0.0, 1.0, 1.0],
            on_screen: true,
        };
        let list = vec![(1, w.clone())];
        let image = |_| Some(r"C:\Program Files\WindowsApps\Terminal\WindowsTerminal.exe".to_string());
        for name in [
            "WindowsTerminal",
            "windowsterminal",
            "WINDOWSTERMINAL",
            "WindowsTerminal.exe",
            "windowsterminal.EXE",
            r"C:\Program Files\WindowsApps\Terminal\WindowsTerminal.exe",
        ] {
            let e = find_target(&list, name, &image).unwrap_err();
            assert!(e.contains("cannot share Windows Terminal"), "{name}: {e}");
            assert!(e.contains("console window of its own"), "{name}: {e}");
            assert!(!e.contains("--private WindowsTerminal"), "{name}: {e}");
        }
        // Refused with no Terminal on screen too.
        assert!(
            find_target(&[], "WindowsTerminal", &image)
                .unwrap_err()
                .contains("cannot share Windows Terminal")
        );
        // The shell's own console window (conhost) is still accepted.
        let shell = TargetBinding { pid: 2, start_time: 7 };
        let list = vec![(1, w.clone()), (2, WindowInfo { owner: shell, ..w })];
        let image = |pid: u32| {
            Some(if pid == 1 {
                r"C:\Program Files\WindowsApps\Terminal\WindowsTerminal.exe".to_string()
            } else {
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string()
            })
        };
        assert_eq!(find_target(&list, "powershell", &image).unwrap(), shell);
        assert_eq!(find_target(&list, "PowerShell.exe", &image).unwrap(), shell);
    }

    #[test]
    fn the_taskbar_and_desktop_never_belong_to_an_app() {
        // Seen on Windows 11: the shell (pid 10) draws the always-on-top
        // taskbar and the desktop; File Explorer (pid 20) is below the taskbar.
        let shell = |class: &str, bounds| RawWindow {
            class: class.into(),
            ..raw(1, 10, bounds)
        };
        let explorer = RawWindow {
            class: "CabinetWClass".into(),
            ..raw(2, 20, [673, 0, 1798, 634])
        };
        let mut raws = vec![
            shell("Shell_TrayWnd", [0, 0, 48, 1080]),
            explorer,
            shell("Shell_SecondaryTrayWnd", [1920, 1040, 3840, 1080]),
            shell("WorkerW", [0, 0, 1920, 1080]),
            shell("Progman", [0, 0, 1920, 1080]),
        ];
        for (i, w) in raws.iter_mut().enumerate() {
            w.hwnd = i as isize + 1;
        }
        let list = window_infos(&raws, &|pid| Some(pid as u64));
        assert_eq!(list.iter().map(|(h, _)| *h).collect::<Vec<_>>(), [2], "{list:?}");
        let image = |_| Some(r"C:\Windows\explorer.exe".to_string());
        let target = find_target(&list, "explorer", &image).unwrap();
        assert_eq!(target.pid, 20, "the File Explorer window, not the taskbar");
        // Even when File Explorer runs in the shell's own process, only its
        // own window is captured and read.
        let same = window_infos(
            &raws
                .iter()
                .map(|w| RawWindow { pid: 10, ..w.clone() })
                .collect::<Vec<_>>(),
            &|pid| Some(pid as u64),
        );
        let shell_binding = TargetBinding {
            pid: 10,
            start_time: 10,
        };
        assert_eq!(paint_order(&same, shell_binding), [(2, [673.0, 0.0, 1125.0, 634.0])]);
    }
}

#[cfg(test)]
mod shell_tests {
    use super::{ax_windows, is_shell_window};

    #[test]
    fn desktop_taskbar_and_desktop_window_classes_are_the_shell() {
        for class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "#32769",
        ] {
            assert!(is_shell_window(class), "{class}");
        }
        for class in [
            "CabinetWClass",
            "ExploreWClass",
            "Notepad",
            "Chrome_WidgetWin_1",
            "progman",
            "",
        ] {
            assert!(!is_shell_window(class), "{class}");
        }
    }

    #[test]
    fn file_explorer_reads_its_folder_window_not_the_desktop_icons() {
        // explorer.exe owns the desktop and the taskbars as well as the open
        // folder; the element table must come from the folder window.
        let explorer = [
            (1, "Progman"),
            (2, "Shell_TrayWnd"),
            (3, "CabinetWClass"),
            (4, "WorkerW"),
            (5, "Shell_SecondaryTrayWnd"),
            (6, "CabinetWClass"),
        ];
        assert_eq!(ax_windows(&explorer), vec![3, 6]);
    }

    #[test]
    fn without_a_folder_window_explorer_keeps_every_window() {
        // Windows 11 explorer.exe also owns XAML helper windows; with no folder
        // open, the desktop is still the thing to read, not a helper window.
        let no_folder = [
            (1, "Progman"),
            (2, "Shell_TrayWnd"),
            (3, "XamlExplorerHostIslandWindow"),
        ];
        assert_eq!(ax_windows(&no_folder), vec![1, 2, 3]);
    }

    #[test]
    fn with_a_folder_window_an_unnamed_window_is_left_out_too() {
        // A class that could not be read may be one of the shell's windows.
        let explorer = [(1, "Progman"), (2, ""), (3, "CabinetWClass"), (4, "ExploreWClass")];
        assert_eq!(ax_windows(&explorer), vec![3, 4]);
    }

    #[test]
    fn other_apps_and_a_shell_only_target_are_unchanged() {
        let notepad = [(7, "Notepad"), (8, "#32770")];
        assert_eq!(ax_windows(&notepad), vec![7, 8]);
        // Nothing but the desktop: still read it rather than nothing.
        let desktop = [(1, "Progman"), (2, "Shell_TrayWnd")];
        assert_eq!(ax_windows(&desktop), vec![1, 2]);
        assert!(ax_windows(&[]).is_empty());
    }
}

#[cfg(test)]
mod exit_tests {
    #[test]
    fn a_crash_is_told_from_an_ordinary_end() {
        for code in [
            0xC000_0005,
            0xC000_0409,
            0xCFFF_FFFF,
            0xE043_4352,
            0xE06D_7363,
            0x8000_0003,
        ] {
            assert!(super::is_crash(code), "{code:#x}");
        }
        // Closed, ended in Task Manager, its console window closed, -1, signed out.
        for code in [0, 1, 0xC000_013A, u32::MAX, 0x4001_0004] {
            assert!(!super::is_crash(code), "{code:#x}");
        }
    }
}

#[cfg(test)]
mod layout_tests {
    use super::{DisplayAt, display_ids, stale_monitor_keys};

    fn m(id: u32, handle: isize, rect: [i32; 4]) -> DisplayAt {
        (id, handle, rect)
    }

    #[test]
    fn unchanged_layout_keeps_every_stream() {
        let a = vec![m(1, 1, [0, 0, 100, 100]), m(2, 2, [100, 0, 100, 100])];
        assert!(stale_monitor_keys(&a, &a).is_empty());
    }

    #[test]
    fn moved_monitor_drops_only_its_stream() {
        let old = vec![m(1, 1, [0, 0, 100, 100]), m(2, 2, [100, 156, 200, 200])];
        let new = vec![m(1, 1, [0, 0, 100, 100]), m(2, 2, [100, 0, 200, 200])];
        assert_eq!(stale_monitor_keys(&old, &new), vec![-2]);
    }

    #[test]
    fn replugged_or_reordered_monitors_drop_their_streams() {
        let old = vec![m(1, 1, [0, 0, 100, 100]), m(2, 2, [100, 0, 100, 100])];
        let new = vec![m(1, 7, [0, 0, 100, 100]), m(2, 8, [100, 0, 100, 100])];
        assert_eq!(stale_monitor_keys(&old, &new), vec![-1, -2]);
        let shorter = vec![m(1, 1, [0, 0, 100, 100])];
        assert_eq!(stale_monitor_keys(&old, &shorter), vec![-2]);
        // The first one is gone and the second is the main screen now.
        let left = vec![m(2, 2, [100, 0, 100, 100])];
        assert_eq!(stale_monitor_keys(&old, &left), vec![-1]);
    }

    #[test]
    fn a_display_keeps_its_number() {
        let d = |names: &str| names.split('+').map(str::to_string).collect::<Vec<_>>();
        let mut known = Vec::new();
        let mut ids = |now: &[&str]| display_ids(&mut known, &now.iter().map(|n| d(n)).collect::<Vec<_>>());
        assert_eq!(ids(&["laptop", "desk"]), [1, 2]);
        // The lid closes: the screen that is left does not become number 1.
        assert_eq!(ids(&["desk"]), [2]);
        assert_eq!(ids(&[]), Vec::<u32>::new());
        // The other one is the main screen now, and a third comes in.
        assert_eq!(ids(&["desk", "projector", "laptop"]), [2, 3, 1]);
        // Two equal monitors without a name of their own stay two displays.
        assert_eq!(ids(&["tv", "tv"]), [4, 5]);
        assert_eq!(ids(&["tv", "tv"]), [4, 5]);
    }

    #[test]
    fn a_picture_shown_on_two_monitors_stays_with_the_one_that_is_left() {
        let (laptop, projector) = ("laptop".to_string(), "projector".to_string());
        let mut known = Vec::new();
        let both = [vec![laptop.clone(), projector.clone()]];
        assert_eq!(display_ids(&mut known, &both), [1]);
        assert_eq!(display_ids(&mut known, &[vec![projector]]), [1]);
        assert_eq!(display_ids(&mut known, &[vec![laptop]]), [1]);
    }

    #[test]
    fn a_monitor_with_a_picture_of_its_own_leaves_the_shared_one() {
        let (laptop, projector) = ("laptop".to_string(), "projector".to_string());
        let duplicate = [vec![laptop.clone(), projector.clone()]];
        let extend = [vec![laptop], vec![projector.clone()]];
        let mut known = Vec::new();
        assert_eq!(display_ids(&mut known, &duplicate), [1]);
        assert_eq!(display_ids(&mut known, &extend), [1, 2]);
        // The laptop's own screen goes: the projector is still number 2.
        assert_eq!(display_ids(&mut known, &[vec![projector]]), [2]);
        assert_eq!(display_ids(&mut known, &extend), [1, 2]);
        assert_eq!(display_ids(&mut known, &duplicate), [1]);
    }
}

#[cfg(test)]
mod everyday_names {
    //! "Only this app" takes the name a person sees, not only the program's file name.
    use super::*;

    const OPEN: [(&str, &str, u32); 17] = [
        (
            "Report.docx - Word",
            r"C:\Program Files\Microsoft Office\root\Office16\WINWORD.EXE",
            1,
        ),
        (
            "Budget - Excel",
            r"C:\Program Files\Microsoft Office\root\Office16\EXCEL.EXE",
            2,
        ),
        (
            "Plan - PowerPoint",
            r"C:\Program Files\Microsoft Office\root\Office16\POWERPNT.EXE",
            3,
        ),
        (
            "Mail - Outlook",
            r"C:\Program Files\WindowsApps\Microsoft.OutlookForWindows\olk.exe",
            4,
        ),
        (
            "Chat | Microsoft Teams",
            r"C:\Program Files\WindowsApps\MSTeams\ms-teams.exe",
            5,
        ),
        (
            "News - Microsoft Edge",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            6,
        ),
        (
            "Untitled - Paint",
            r"C:\Program Files\WindowsApps\Microsoft.Paint\PaintApp\mspaint.exe",
            7,
        ),
        (
            "Calculator",
            r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator\CalculatorApp.exe",
            8,
        ),
        ("Settings", r"C:\Windows\ImmersiveControlPanel\SystemSettings.exe", 9),
        ("Documents - File Explorer", r"C:\Windows\explorer.exe", 10),
        (
            "app.py - Visual Studio Code",
            r"C:\Program Files\Microsoft VS Code\Code.exe",
            11,
        ),
        ("Task Manager", r"C:\Windows\System32\Taskmgr.exe", 12),
        (
            "Untitled - Notepad",
            r"C:\Program Files\WindowsApps\Microsoft.WindowsNotepad\Notepad\Notepad.exe",
            13,
        ),
        (
            "Snipping Tool",
            r"C:\Program Files\WindowsApps\Microsoft.ScreenSketch\SnippingTool\SnippingTool.exe",
            14,
        ),
        (
            "WhatsApp",
            r"C:\Program Files\WindowsApps\WhatsAppDesktop\WhatsApp.Root.exe",
            15,
        ),
        (
            "Notes - OneNote",
            r"C:\Program Files\Microsoft Office\root\Office16\ONENOTE.EXE",
            16,
        ),
        ("Song - VLC media player", r"C:\Program Files\VideoLAN\VLC\vlc.exe", 17),
    ];

    fn find(name: &str, open: &[(&str, &str, u32)]) -> Result<u32, String> {
        let raws: Vec<RawWindow> = open
            .iter()
            .map(|(_, _, pid)| RawWindow {
                hwnd: *pid as isize,
                pid: *pid,
                visible: true,
                bounds: [0, 0, 800, 600],
                ..Default::default()
            })
            .collect();
        let of = |pid: u32| open.iter().find(|(_, _, p)| *p == pid).unwrap();
        let title = |hwnd: isize| of(hwnd as u32).0.to_string();
        find_target_in(&raws, name, &|_| Some(1), &|pid| Some(of(pid).1.to_string()), &title).map(|b| b.pid)
    }

    #[test]
    fn an_open_app_is_found_by_the_name_on_its_window() {
        let mut missed = Vec::new();
        for (typed, pid) in [
            ("Word", 1),
            ("Excel", 2),
            ("PowerPoint", 3),
            ("Outlook", 4),
            ("Teams", 5),
            ("Microsoft Teams", 5),
            ("Edge", 6),
            ("Microsoft Edge", 6),
            ("Paint", 7),
            ("Calculator", 8),
            ("Settings", 9),
            ("File Explorer", 10),
            ("Visual Studio Code", 11),
            ("VS Code", 11),
            ("Task Manager", 12),
            ("Notepad", 13),
            ("Snipping Tool", 14),
            ("WhatsApp", 15),
            ("Microsoft OneNote", 16),
            ("VLC media player", 17),
        ] {
            if find(typed, &OPEN) != Ok(pid) {
                missed.push(typed);
            }
        }
        assert!(missed.is_empty(), "open, but not found: {missed:?}");
    }

    #[test]
    fn libreoffice_is_found_though_its_windows_are_not_an_exes() {
        // soffice.exe only starts it; the windows belong to soffice.bin.
        let open = [
            (
                "sums.ods \u{2014} LibreOffice Calc",
                r"C:\Program Files\LibreOffice\program\soffice.bin",
                1,
            ),
            ("Calculator", r"C:\Apps\CalculatorApp.exe", 2),
        ];
        for typed in [
            "LibreOffice",
            "LibreOffice Writer",
            "libreoffice calc",
            "soffice",
            "soffice.exe",
            "soffice.bin",
        ] {
            assert_eq!(find(typed, &open), Ok(1), "{typed}");
        }
        assert_eq!(find("Calculator", &open), Ok(2));
        // Not a guess between the two.
        assert!(find("Calc", &open).is_err());
    }

    #[test]
    fn for_any_other_app_the_message_says_what_to_type() {
        let open = [
            ("June - Acme Ledger", r"C:\Apps\acmelgr64.exe", 1),
            ("Documents", r"C:\Windows\explorer.exe", 2),
        ];
        let e = find("Acme Ledger", &open).unwrap_err();
        assert!(
            e.contains("If its program has another name in this list, type that one"),
            "{e}"
        );
        assert!(e.contains("acmelgr64.exe"), "{e}");
        assert_eq!(find("acmelgr64", &open), Ok(1));
    }

    #[test]
    fn a_minimized_app_is_to_be_restored() {
        let raws = [RawWindow {
            hwnd: 1,
            pid: 1,
            visible: true,
            iconic: true,
            bounds: [0, 0, 800, 600],
            ..Default::default()
        }];
        let image = |_| Some(r"C:\Program Files\Microsoft Office\root\Office16\WINWORD.EXE".to_string());
        let e = find_target_in(&raws, "Word", &|_| Some(1), &image, &|_| {
            "Report.docx - Word".to_string()
        })
        .unwrap_err();
        assert!(e.contains("If it is minimized, restore it"), "{e}");
    }

    // ---- controls: these hold today and must keep holding ----

    #[test]
    fn program_names_work_as_before() {
        for (typed, pid) in [
            ("winword", 1),
            ("EXCEL.EXE", 2),
            ("olk", 4),
            ("msedge", 6),
            ("explorer.exe", 10),
            ("notepad", 13),
        ] {
            assert_eq!(find(typed, &OPEN), Ok(pid), "{typed}");
        }
        // The program that really has the typed name comes first, also behind another one.
        let both = [
            (
                "Report.docx - Word",
                r"C:\Program Files\Microsoft Office\root\Office16\WINWORD.EXE",
                1,
            ),
            ("Word", r"C:\Games\word.exe", 2),
        ];
        assert_eq!(find("word", &both), Ok(2));
        // A space typed too much never turns it into the other one.
        assert_ne!(find(" Word ", &both), Ok(1));
    }

    #[test]
    fn outlook_is_the_one_on_top() {
        const NEW: (&str, &str, u32) = (
            "Mail - Outlook",
            r"C:\Program Files\WindowsApps\Microsoft.OutlookForWindows\olk.exe",
            1,
        );
        const CLASSIC: (&str, &str, u32) = (
            "Inbox - Outlook",
            r"C:\Program Files\Microsoft Office\root\Office16\OUTLOOK.EXE",
            2,
        );
        for name in ["Outlook", "microsoft outlook"] {
            assert_eq!(find(name, &[NEW, CLASSIC]), Ok(1), "{name}");
            assert_eq!(find(name, &[CLASSIC, NEW]), Ok(2), "{name}");
        }
        // The file name still picks one of them.
        assert_eq!(find("OUTLOOK.EXE", &[NEW, CLASSIC]), Ok(2));
        assert_eq!(find("olk", &[CLASSIC, NEW]), Ok(1));
    }

    #[test]
    fn a_name_never_finds_another_app() {
        let open = [
            (
                "Letter - WordPad",
                r"C:\Program Files\Windows NT\Accessories\wordpad.exe",
                1,
            ),
            ("a.txt - Notepad++", r"C:\Program Files\Notepad++\notepad++.exe", 2),
            (
                "How to use Word - Google Chrome",
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                3,
            ),
        ];
        for typed in ["Word", "Notepad", "Paint", "Excel"] {
            assert!(find(typed, &open).is_err(), "{typed}");
        }
        // Nothing open: said as today.
        assert!(find("Word", &[]).unwrap_err().contains("start it first"));
    }

    #[test]
    fn windows_terminal_stays_out() {
        let open = [(
            "PowerShell",
            r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal\WindowsTerminal.exe",
            1,
        )];
        for typed in ["WindowsTerminal", "Windows Terminal", "Terminal", "PowerShell"] {
            let e = find(typed, &open).unwrap_err();
            assert!(e.contains("Private mode cannot share"), "{e}");
            assert!(!e.contains("type that one"), "{e}");
        }
    }
}
