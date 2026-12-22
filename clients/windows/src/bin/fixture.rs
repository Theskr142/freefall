//! FixtureApp for Windows: the end-to-end test's target. A borderless window
//! (no title bar, so its accessibility tree holds only these controls) with
//! a Name field, a Password field holding a known secret, and a button.
//! It prints `ready pid=N` once shown, `pressed name=TEXT` on every press of
//! the button, `wheel delta=N` on vertical mouse-wheel events, `return in N of
//! TITLE` when a Return reaches its control N, and exits by
//! itself after two minutes. With `--second` it opens a second
//! window like it at the right, which gets the keyboard. With `--dialog` it also
//! opens a dialog that belongs to that window and reaches past its right edge;
//! `--affinity=N` then gives that dialog this `SetWindowDisplayAffinity`.
//! With `--open-for=HWND` it shows no window of its own, only the file dialog
//! of Windows for that window, and prints `chose PATH`: browsers open the file
//! dialog of a page from a second process like this. With `--draw-in=HWND` it
//! only puts a window into that one, which lets clicks through and is switched
//! off, as browsers do to draw; with `--page-in=HWND` that window is on, as a web
//! page is. With `--clicks` it prints `click` for one on the window itself.

#[cfg(not(windows))]
fn main() {
    eprintln!("freefall-fixture is a Win32 app; it runs on Windows only");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    if let Err(e) = app::run() {
        eprintln!("fixture: {e}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod app {
    use std::io::Write;

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, CreateSolidBrush, HBRUSH};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_RETURN};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    use windows::Win32::UI::WindowsAndMessaging::{
        BN_CLICKED, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DispatchMessageW, ES_AUTOHSCROLL, ES_PASSWORD,
        GA_ROOT, GetAncestor, GetDlgCtrlID, GetDlgItem, GetMessageW, GetWindowTextW, HMENU, HWND_BOTTOM, IDC_ARROW,
        KillTimer, LoadCursorW, MSG, PostQuitMessage, RegisterClassW, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SetForegroundWindow, SetTimer, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage,
        WINDOW_DISPLAY_AFFINITY, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN,
        WM_MOUSEWHEEL, WM_TIMER, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_DISABLED, WS_EX_NOPARENTNOTIFY,
        WS_EX_TRANSPARENT, WS_POPUP, WS_TABSTOP, WS_VISIBLE,
    };
    use windows::core::{PCWSTR, w};

    pub const NAME_ID: i32 = 1;
    pub const PASSWORD_ID: i32 = 2;
    pub const BUTTON_ID: i32 = 3;
    /// The fixture's secret: the test checks it never leaves the client.
    pub const SECRET: &str = "fixture-secret-7f3a";
    const LIFETIME_MS: u32 = 120_000;

    fn text(hwnd: HWND, id: i32) -> String {
        // SAFETY: a child of our own window; the buffer outlives the call.
        unsafe {
            let Ok(child) = GetDlgItem(Some(hwnd), id) else {
                return String::new();
            };
            let mut buf = [0u16; 512];
            let n = GetWindowTextW(child, &mut buf);
            String::from_utf16_lossy(&buf[..n.max(0) as usize])
        }
    }

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_COMMAND
                if (wparam.0 & 0xFFFF) as i32 == BUTTON_ID && ((wparam.0 >> 16) & 0xFFFF) as u32 == BN_CLICKED =>
            {
                println!("pressed name={}", text(hwnd, NAME_ID));
                let _ = std::io::stdout().flush();
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as u16) as i16;
                println!("wheel delta={delta}");
                let _ = std::io::stdout().flush();
                LRESULT(0)
            }
            WM_LBUTTONDOWN if std::env::args().any(|a| a == "--clicks") => {
                println!("click");
                let _ = std::io::stdout().flush();
                LRESULT(0)
            }
            WM_TIMER => {
                // SAFETY: our own window and timer.
                unsafe {
                    let _ = KillTimer(Some(hwnd), 1);
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                // SAFETY: ends this thread's message loop.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            // SAFETY: default handling for everything else.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn child(
        parent: HWND,
        class: PCWSTR,
        title: PCWSTR,
        style: u32,
        id: i32,
        rect: [i32; 4],
    ) -> windows::core::Result<HWND> {
        // SAFETY: a child window of our own top-level window.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                title,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                rect[0],
                rect[1],
                rect[2],
                rect[3],
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )
        }
    }

    fn window(title: PCWSTR, x: i32) -> windows::core::Result<HWND> {
        // SAFETY: a plain Win32 window of this thread.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = w!("FreefallFixture");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut _),
                ..Default::default()
            };
            RegisterClassW(&wc); // the second time it is there already
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                title,
                WS_POPUP | WS_BORDER | WS_VISIBLE,
                x,
                120,
                440,
                200,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            child(hwnd, w!("STATIC"), w!("Name"), 0, 100, [12, 16, 80, 20])?;
            child(
                hwnd,
                w!("EDIT"),
                w!(""),
                (WS_BORDER | WS_TABSTOP).0 | ES_AUTOHSCROLL as u32,
                NAME_ID,
                [100, 12, 300, 26],
            )?;
            child(hwnd, w!("STATIC"), w!("Password"), 0, 101, [12, 56, 80, 20])?;
            let secret: Vec<u16> = SECRET.encode_utf16().chain(Some(0)).collect();
            child(
                hwnd,
                w!("EDIT"),
                PCWSTR(secret.as_ptr()),
                (WS_BORDER | WS_TABSTOP).0 | (ES_PASSWORD | ES_AUTOHSCROLL) as u32,
                PASSWORD_ID,
                [100, 52, 300, 26],
            )?;
            child(
                hwnd,
                w!("BUTTON"),
                w!("Press me"),
                WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
                BUTTON_ID,
                [100, 110, 140, 34],
            )?;
            if std::env::args().any(|a| a == "--dialog") {
                let class = w!("FreefallFixtureDialog");
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    lpszClassName: class,
                    hbrBackground: CreateSolidBrush(COLORREF(0x0032_96C8)), // 0x00BBGGRR
                    ..wc
                });
                let dialog = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    w!("Fixture dialog"),
                    WS_POPUP | WS_CAPTION | WS_VISIBLE,
                    480,
                    160,
                    240,
                    140,
                    Some(hwnd),
                    None,
                    Some(instance.into()),
                    None,
                )?;
                let affinity = std::env::args().find_map(|a| a.strip_prefix("--affinity=")?.parse().ok());
                if let Some(n) = affinity {
                    SetWindowDisplayAffinity(dialog, WINDOW_DISPLAY_AFFINITY(n))?;
                }
            }
            let _ = ShowWindow(hwnd, SW_SHOW);
            Ok(hwnd)
        }
    }

    /// A window that lets clicks through, inside `parent` of another process and
    /// under everything else there.
    fn window_in(parent: HWND, on: bool) -> windows::core::Result<HWND> {
        let class = w!("FreefallFixtureInside");
        let off = if on { WINDOW_STYLE(0) } else { WS_DISABLED };
        // SAFETY: a window of this thread; Windows checks the parent.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                WS_EX_NOPARENTNOTIFY | WS_EX_TRANSPARENT,
                class,
                w!(""),
                WS_CHILD | WS_VISIBLE | off,
                0,
                0,
                2000,
                2000,
                Some(parent),
                None,
                Some(instance.into()),
                None,
            )?;
            let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, keep)?;
            Ok(hwnd)
        }
    }

    fn choose_file(owner: HWND) -> windows::core::Result<()> {
        // SAFETY: COM on this thread, a dialog this function owns, and a
        // string that Windows allocated for it.
        let path = unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: w!("All files"),
                pszSpec: w!("*.*"),
            }])?;
            dialog.Show(Some(owner))?;
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string().unwrap_or_default();
            CoTaskMemFree(Some(name.0 as *const _));
            path
        };
        println!("chose {path}");
        Ok(())
    }

    pub fn run() -> windows::core::Result<()> {
        let given = |name: &str| std::env::args().find_map(|a| a.strip_prefix(name)?.parse::<isize>().ok());
        if let Some(owner) = given("--open-for=") {
            return choose_file(HWND(owner as *mut _));
        }
        let hwnd = match (given("--draw-in="), given("--page-in=")) {
            (Some(parent), _) => window_in(HWND(parent as *mut _), false)?,
            (_, Some(parent)) => window_in(HWND(parent as *mut _), true)?,
            _ => window(w!("Freefall Fixture"), 120)?,
        };
        if std::env::args().any(|a| a == "--second") {
            let second = window(w!("Freefall Fixture 2"), 600)?;
            // SAFETY: our own windows.
            unsafe {
                let _ = SetForegroundWindow(second);
                let _ = SetFocus(Some(GetDlgItem(Some(second), NAME_ID)?));
            }
        }
        // SAFETY: a timer of our own window and this thread's message loop.
        unsafe {
            SetTimer(Some(hwnd), 1, LIFETIME_MS, None);
            println!("ready pid={}", std::process::id());
            let _ = std::io::stdout().flush();
            let mut msg = MSG::default();
            // 0 is WM_QUIT and -1 an error: both end the loop (never spin on -1).
            while freefall_windows::hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0)
                == freefall_windows::hooks::Pumped::Message
            {
                if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_RETURN.0 as usize {
                    let mut title = [0u16; 64];
                    let n = GetWindowTextW(GetAncestor(msg.hwnd, GA_ROOT), &mut title);
                    let title = String::from_utf16_lossy(&title[..n.max(0) as usize]);
                    println!("return in {} of {title}", GetDlgCtrlID(msg.hwnd));
                    let _ = std::io::stdout().flush();
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}
