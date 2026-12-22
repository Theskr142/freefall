//! The Start menu, and starting one app from it. [`crate::apps`] decides
//! which entry a name means; Windows is handed that entry and nothing the
//! brain wrote.

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, ERROR_NOT_FOUND, HANDLE, PROPERTYKEY};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_AppUserModel_ID, PKEY_Link_Arguments, PKEY_Link_TargetParsingPath,
};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLongPathNameW};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoAllowSetForegroundWindow, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessId, OpenProcessToken};
use windows::Win32::UI::Shell::{
    AO_NOERRORUI, ApplicationActivationManager, BHID_EnumItems, FOLDERID_AppsFolder, IApplicationActivationManager,
    IEnumShellItems, IShellItem, IShellItem2, KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI, SEE_MASK_IDLIST, SEE_MASK_NOASYNC,
    SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGetIDListFromObject, SHGetKnownFolderItem, SIGDN_NORMALDISPLAY,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, Result as WinResult};

use freefall_client_core::guide_apps::GuideApps;

use crate::apps::{self, StartApp};
use crate::open_app::{self, GuideOpener, Start, StartMenu};

/// Windows can wait for a shell extension or a disk; the session must not.
const SHELL_WAIT: Duration = Duration::from_secs(10);

/// Open the Start menu app that `asked` names (see [`apps::find`]) and return
/// its process id when Windows gives one. An app inherits administrator
/// rights, so with `elevated` nothing opens. Nor does it once `go` is called
/// off, by the caller or because Windows took too long.
pub fn open(asked: &str, added: &[String], elevated: bool, go: &Arc<Start>) -> Result<Option<u32>, String> {
    let begin = go.clone();
    with_app(asked, added, elevated, go, move |app, item| {
        if !begin.begin() {
            return Err("open_failed: called off".into());
        }
        start(app, item).map_err(failed)
    })
}

/// The name on the Start menu of the app that [`open`] would open.
pub fn look_up(asked: &str, added: &[String], elevated: bool) -> Result<String, String> {
    with_app(asked, added, elevated, &Arc::default(), |app, _| Ok(app.name.clone()))
}

fn with_app<T: Send + 'static>(
    asked: &str,
    added: &[String],
    elevated: bool,
    go: &Start,
    job: impl FnOnce(&StartApp, &IShellItem2) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    // Before anything is read: most refusals need no Start menu.
    apps::app_name(asked).map_err(|r| r.to_string())?;
    if elevated {
        return Err(
            "open_failed: Freefall runs as administrator and would hand that on to the app. \
                    Start Freefall normally to open apps"
                .into(),
        );
    }
    let (asked, added) = (asked.to_string(), added.to_vec());
    in_the_shell(go, move || {
        let (menu, items) = entries().map_err(failed)?;
        let app = apps::find(&asked, &menu, &added).map_err(|r| r.to_string())?;
        let at = menu.iter().position(|a| std::ptr::eq(a, app)).ok_or("open_failed")?;
        job(app, &items[at])
    })
}

/// The entries of the Start menu.
pub fn start_menu() -> Result<Vec<StartApp>, String> {
    in_the_shell(&Start::default(), || entries().map(|(menu, _)| menu).map_err(failed))
}

/// The apps a menu can offer: those [`open`] would open now. None with
/// administrator rights, or when Windows does not give the Start menu.
pub fn choices(added: &[String]) -> Vec<String> {
    if elevated() {
        return Vec::new();
    }
    start_menu().map_or_else(|_| Vec::new(), |menu| apps::choices(&menu, added))
}

/// Whether this process runs with administrator rights. Yes when Windows
/// does not say.
pub fn elevated() -> bool {
    let mut token = HANDLE::default();
    let mut info = TOKEN_ELEVATION::default();
    let mut size = size_of::<TOKEN_ELEVATION>() as u32;
    // SAFETY: the token is closed here, and `info` is as large as `size` says.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return true;
        }
        let out = Some((&raw mut info).cast());
        let read = GetTokenInformation(token, TokenElevation, out, size, &mut size);
        let _ = CloseHandle(token);
        read.is_err() || info.TokenIsElevated != 0
    }
}

fn failed(e: windows::core::Error) -> String {
    format!("open_failed: {e}")
}

/// Run `job` on a thread of its own: the shell wants a single-threaded
/// apartment, and a hung shell must not hold up the session. A job that is
/// still on its way when the wait ends starts nothing any more.
fn in_the_shell<T: Send + 'static>(
    go: &Start,
    job: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        // SAFETY: paired with CoUninitialize on this thread, after `job` let go of its objects.
        let ready = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok();
        let done = match ready {
            Ok(()) => {
                let done = job();
                unsafe { CoUninitialize() };
                done
            }
            Err(e) => Err(failed(e)),
        };
        let _ = tx.send(done);
    });
    rx.recv_timeout(SHELL_WAIT).unwrap_or_else(|_| {
        Err(if go.call_off() {
            "open_failed: Windows did not answer in time, so nothing opens".into()
        } else {
            "open_failed: Windows is still starting the app. It may open later".into()
        })
    })
}

/// The Start menu with the shell's own item for each entry.
fn entries() -> WinResult<(Vec<StartApp>, Vec<IShellItem2>)> {
    let (mut menu, mut items) = (Vec::new(), Vec::new());
    // SAFETY: COM calls on objects that live in this thread's apartment.
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let list: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut next = [None];
            let mut got = 0;
            list.Next(&mut next, Some(&mut got))?;
            let [Some(item)] = next else { break };
            let item: IShellItem2 = item.cast()?;
            let Ok(name) = item.GetDisplayName(SIGDN_NORMALDISPLAY) else {
                continue;
            };
            menu.push(StartApp {
                name: taken(name),
                id: property(&item, &PKEY_AppUserModel_ID),
                target: on_this_pc(property(&item, &PKEY_Link_TargetParsingPath)),
                arguments: property(&item, &PKEY_Link_Arguments),
            });
            items.push(item);
        }
    }
    Ok((menu, items))
}

/// A shortcut's target with its long file names, so that `NAME~1.EXE` is
/// checked as what it is. One on a network drive is "?".
fn on_this_pc(target: String) -> String {
    const DRIVE_REMOTE: u32 = 4;
    // Shell folders have no drive; `apps` refuses them as they are.
    if target.get(1..3) != Some(":\\") {
        return target;
    }
    let mut long = [0u16; 1024];
    // SAFETY: NUL-terminated strings that outlive the calls, and a buffer with its length.
    let len = unsafe {
        if GetDriveTypeW(&HSTRING::from(&target[..3])) == DRIVE_REMOTE {
            return "?".into();
        }
        GetLongPathNameW(&HSTRING::from(target.as_str()), Some(&mut long)) as usize
    };
    match long.get(..len) {
        Some(path) if len > 0 => String::from_utf16_lossy(path),
        _ => "?".into(),
    }
}

/// A text property; empty when the entry has none. One that cannot be read
/// is "?", which `apps` accepts nowhere.
fn property(item: &IShellItem2, key: &PROPERTYKEY) -> String {
    // SAFETY: a COM call on a live object.
    match unsafe { item.GetString(key) } {
        Ok(text) => taken(text),
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => String::new(),
        Err(_) => "?".into(),
    }
}

/// The text Windows allocated for us, freed.
fn taken(text: PWSTR) -> String {
    // SAFETY: a NUL-terminated string from the COM allocator, not used again.
    unsafe {
        let copy = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.as_ptr().cast()));
        copy
    }
}

/// Start `item`, the way a click on it does.
fn start(app: &StartApp, item: &IShellItem2) -> WinResult<Option<u32>> {
    // SAFETY: every pointer handed over lives until its call returns.
    unsafe {
        if app.target.is_empty() {
            // A packaged app. This call gives the process of the app itself;
            // the shell would give that of a helper that ends at once.
            let manager: IApplicationActivationManager =
                CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
            // Else the app could open behind the window in front. It opens either way.
            let _ = CoAllowSetForegroundWindow(&manager, None);
            let id = HSTRING::from(app.id.as_str());
            return manager.ActivateApplication(&id, PCWSTR::null(), AO_NOERRORUI).map(Some);
        }
        let item_id = SHGetIDListFromObject(item)?;
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_IDLIST | SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
            lpIDList: item_id.cast(),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let started = ShellExecuteExW(&mut info);
        CoTaskMemFree(Some(item_id.cast()));
        started?;
        if info.hProcess.is_invalid() {
            return Ok(None);
        }
        let pid = GetProcessId(info.hProcess);
        let _ = CloseHandle(info.hProcess);
        Ok((pid != 0).then_some(pid))
    }
}

/// The real Start menu.
pub struct Real;

impl StartMenu for Real {
    fn look_up(&self, name: &str, added: &[String]) -> Result<String, String> {
        look_up(name, added, elevated())
    }
    fn open(&self, name: &str, added: &[String], go: &Arc<Start>) -> Result<(), String> {
        open(name, added, elevated(), go).map(|_| ())
    }
}

/// What Guide mode opens an app with; None when Freefall runs as
/// administrator, because the app would get the same rights.
pub fn for_guide() -> Option<Box<dyn GuideApps>> {
    (!elevated()).then(|| -> Box<dyn GuideApps> {
        let ask = |question: &str, go: &Start| super::question::ask(question, go);
        Box::new(GuideOpener::new(open_app::added(), Arc::new(Real), Arc::new(ask)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both are refused before the Start menu is read.
    #[test]
    fn no_app_opens_with_administrator_rights_or_by_a_refused_name() {
        let refused = open("Calculator", &[], true, &Arc::default()).unwrap_err();
        assert!(refused.contains("administrator"), "{refused}");
        for name in ["cmd", "Not An Everyday App", r"C:\Windows\System32\calc.exe"] {
            let refused = open(name, &[], false, &Arc::default()).unwrap_err();
            assert!(refused.starts_with("bad_command: "), "{refused}");
        }
    }

    /// The job here stands for a start; it never reaches Windows.
    #[test]
    fn a_start_that_was_called_off_never_begins() {
        let go = Arc::new(Start::default());
        assert!(go.call_off());
        let begin = go.clone();
        assert_eq!(in_the_shell(&go, move || Ok(begin.begin())), Ok(false));
    }

    #[test]
    fn a_target_is_checked_under_its_long_name() {
        let windows = std::env::var("SystemRoot").unwrap();
        let shell = format!(r"{windows}\System32\cmd.exe");
        assert!(on_this_pc(shell.clone()).eq_ignore_ascii_case(&shell));
        assert_eq!(on_this_pc(format!(r"{windows}\not there.exe")), "?");
        for other in ["", "::{2559A1F3-21D7-11D4-BDAF-00C04F60B9F0}", r"\\server\share\a.exe"] {
            assert_eq!(on_this_pc(other.into()), other);
        }
    }
}
