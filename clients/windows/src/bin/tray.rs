//! `freefall-tray`: Freefall in the Windows notification area, the
//! counterpart of the Mac menu bar app (app/Sources/FreefallApp).
//!
//! Plain Win32 through the `windows` crate the client already pins: no new
//! crate, no WebView or .NET runtime, one small exe next to the client.
//! It starts one brain with an owner token (keys from Credential Manager,
//! the planner from Settings), and each task runs `freefall-windows` with
//! that token, so consent, the disclosure, Private mode, Esc twice and the
//! owner proof stay the client's own. Decisions live in
//! `freefall_windows::tray` and are tested on any OS.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("freefall-tray runs on Windows only");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    // The uninstaller's call: take this tray's sign-in entry away, then exit.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == freefall_windows::tray::FORGET_SIGN_IN)
    {
        app::forget_sign_in();
        return;
    }
    let at_sign_in = std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == freefall_windows::tray::AT_SIGN_IN);
    if let Err(e) = app::run(at_sign_in) {
        app::error_box(&e);
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod app {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Instant;

    use freefall_client_core::earlier;
    use freefall_client_core::owner::{self, Place};
    use freefall_windows::brain::{self, StartedBrain};
    use freefall_windows::follow_up::{Conversation, FollowUps};
    use freefall_windows::open_app as opener;
    use freefall_windows::question::{self, Act, Line, Question};
    use freefall_windows::runs::{Client, Runs, Start};
    use freefall_windows::starts::Brains;
    use freefall_windows::tray as t;
    use freefall_windows::win::{self, apps, ask_window};
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Gdi::{COLOR_BTNFACE, DEFAULT_GUI_FONT, GetStockObject, HBRUSH, HFONT, UpdateWindow};
    use windows::Win32::Security::Credentials::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Recovery::{
        RESTART_NO_CRASH, RESTART_NO_HANG, RESTART_NO_REBOOT, RegisterApplicationRestart,
    };
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_ROUTINE_FLAGS, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW,
        RegGetValueW, RegSetKeyValueW,
    };
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, VK_SPACE,
    };
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{PCWSTR, PWSTR, w};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // Edit control messages (winuser.h), without the Win32_UI_Controls feature.
    const EM_SETSEL: u32 = 0x00B1;
    const EM_REPLACESEL: u32 = 0x00C2;
    const EM_SETLIMITTEXT: u32 = 0x00C5;
    const WM_TRAY: u32 = WM_APP + 1;
    const WM_EVENT: u32 = WM_APP + 2;
    /// "Start the task?": Enter alone answers No.
    const START_QUESTION: MESSAGEBOX_STYLE = MESSAGEBOX_STYLE(MB_YESNO.0 | MB_ICONQUESTION.0 | MB_DEFBUTTON2.0);
    /// The timer that retries adding the notification area icon.
    const TIMER_ICON: usize = 1;
    /// The timer that looks whether the tray's brain still runs.
    const TIMER_BRAIN: usize = 2;

    // Menu and control ids.
    const ID_TASK: usize = 1;
    const ID_STOP: usize = 2;
    const ID_SETTINGS: usize = 3;
    const ID_QUIT: usize = 4;
    const ID_STATUS: usize = 5;
    const ID_BRAIN_LOG: usize = 6;
    const ID_SIGN_IN: usize = 7;
    /// The first app in "Open an app"; the others follow. The menu gives these
    /// back to `WM_TRAY`; as a WM_COMMAND from elsewhere they open nothing.
    const ID_APPS: usize = 300;
    const ID_ANSWER: usize = 8;
    const ID_TEXT: usize = 101;
    const ID_MODE: usize = 102;
    const ID_PRIVATE: usize = 103;
    const ID_RUN: usize = 104;
    const ID_STOPBTN: usize = 105;
    const ID_LOG: usize = 106;
    const ID_TALK: usize = 107;
    const ID_LIVE: usize = 108;
    const ID_SPEAK: usize = 109;
    const ID_LIVE_PROVIDER: usize = 204;
    const ID_LIVE_KEY: usize = 205;
    const ID_STT: usize = 206;
    const ID_ASKS: usize = 207;
    /// t::TALK_KEY: Talk (press once to talk, again to send).
    const HOTKEY_TALK: i32 = 1;
    const TALK_KEYS: HOT_KEY_MODIFIERS = HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0);
    const BM_GETCHECK: u32 = 0x00F0;
    const BM_SETCHECK: u32 = 0x00F1;
    const ID_PROVIDER: usize = 201;
    const ID_KEY: usize = 202;
    const ID_SAVE: usize = 203;

    const PORT: u16 = 8765;

    /// Worker threads talk to the window through these.
    enum Event {
        /// What the brain start with this number came to.
        Brain(u64, Result<Ready, String>),
        Line(String),
        /// A line about a question from the client of the request with this number.
        Question(u64, String),
        Consent(Consent),
        /// The request with this number is over: its check got no answer.
        NoAnswer(u64),
        /// The request with this number is over: how, and the line for the log.
        Done(u64, t::End, String),
        /// The apps the menu can offer.
        Apps(Vec<String>),
        /// What opening one of them came to.
        Opened(Result<String, String>),
    }

    /// A brain to run on. The tray keeps one it started in `App::brains`.
    struct Ready {
        url: String,
        token: Option<String>,
        note: String,
        // A brain the tray did not start, which its saved Settings miss.
        unapplied: bool,
    }

    /// A request whose connection check passed: what to ask, and what a yes
    /// starts, on the brain the question names.
    struct Consent {
        number: u64,
        question: String,
        url: String,
        token: Option<String>,
        args: Vec<String>,
        kind: t::Kind,
        /// What was typed; None when it is still to be spoken.
        request: Option<String>,
        conversation: Option<Conversation>,
    }

    /// A client process the tray started.
    struct Process {
        child: Child,
        /// Enter ends a talk or Live, yes/no answers a confirmation.
        input: Option<ChildStdin>,
        /// Ended here, so the exit code Windows was given says nothing.
        killed: bool,
    }

    impl Client for Process {
        fn kill(&mut self) {
            if !matches!(self.child.try_wait(), Ok(Some(_))) {
                self.killed = true;
                let _ = self.child.kill();
            }
        }
        fn ended(&mut self) -> Option<Option<i32>> {
            match self.child.try_wait() {
                Ok(None) => None,
                Ok(Some(status)) => Some(status.code().filter(|code| !self.killed || *code == 0)),
                Err(_) => Some(None),
            }
        }
    }

    struct App {
        tray: HWND,
        task: HWND,
        settings: HWND,
        ask_window: HWND,
        /// What the ask window shows.
        question: Option<Question>,
        events: Receiver<Event>,
        send: Sender<Event>,
        brains: Brains<StartedBrain>,
        /// When the tray last started a brain again that had stopped by itself.
        again: Option<Instant>,
        /// Where to run: only while a brain is ready.
        url: Option<String>,
        token: Option<String>,
        status: String,
        /// The one request at a time, from its press to the end of its client.
        runs: Runs<Process>,
        /// The latest request's number.
        request: u64,
        /// Connection checks in a row that this brain did not answer.
        no_answers: u32,
        /// The latest request the user stopped in the tray.
        stopped: u64,
        /// What the running client does (Talk and Live toggle their buttons).
        active: Option<t::Kind>,
        /// Its client said the microphone is on.
        listening: bool,
        /// Windows gave this tray the Talk key.
        talk_key: bool,
        /// On a brain this tray did not start, which its saved Settings miss.
        reused: bool,
        /// The last requests and answers, in memory only.
        follow_ups: FollowUps,
        /// The apps the menu offers, as last read.
        apps: Vec<String>,
        /// The question about one of them is open, or it is starting.
        opening: bool,
    }

    /// The hidden tray window, for WM_CLOSE and WM_DESTROY (which may come
    /// while the app state is in use).
    static TRAY_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

    fn is_tray(hwnd: HWND) -> bool {
        TRAY_HWND.load(std::sync::atomic::Ordering::Relaxed) == hwnd.0 as isize
    }

    /// Explorer's "TaskbarCreated" message: the notification area was
    /// created again (Explorer restarted), so every icon must be added again.
    /// Windows sends it to top-level windows, so the task and settings
    /// windows receive it for the hidden tray window.
    static TASKBAR_CREATED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    /// The icon the notification area shows, for adding it again.
    static TRAY_ICON: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    /// Failed retries since the last time the icon was missing.
    static ICON_TRIES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    fn tray_hwnd() -> HWND {
        HWND(TRAY_HWND.load(std::sync::atomic::Ordering::Relaxed) as *mut c_void)
    }

    /// Add the notification area icon, or update it when Windows still has
    /// it. False while the notification area does not take it yet.
    fn add_icon(tray: HWND) -> bool {
        let status = with_app(|a| a.status.clone()).unwrap_or_else(|| "Starting the brain...".into());
        let mut nid = icon_data(tray);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = HICON(TRAY_ICON.load(std::sync::atomic::Ordering::Relaxed) as *mut c_void);
        fill_tip(&mut nid, &format!("Freefall: {status}"));
        unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() || Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() }
    }

    /// Try again every ICON_RETRY_MS until the icon is there or the retries run out.
    fn retry_icon(tray: HWND) {
        ICON_TRIES.store(0, std::sync::atomic::Ordering::Relaxed);
        unsafe {
            SetTimer(Some(tray), TIMER_ICON, t::ICON_RETRY_MS, None);
        }
    }

    /// Sign-out, restart, shutdown or Windows Installer's close for files in
    /// use: stop the task and the brain, close the tray, and never hold the
    /// session up.
    fn end_session(e: t::SessionEnd) -> LRESULT {
        let step = t::session_end(e);
        with_app(|a| {
            if step.stop_task {
                stop_task(a);
            }
            if step.stop_brain {
                a.brains.stop();
            }
        });
        if step.close_tray {
            // As Quit, by the window handle rather than the app state, so this
            // also holds while a box is open. A task or brain left because the
            // state was busy is stopped when the message loop ends (run).
            unsafe {
                let _ = DestroyWindow(tray_hwnd());
            }
        }
        LRESULT(step.answer)
    }

    thread_local! {
        static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    }

    /// The app state, or None while it is already in use: Windows calls the
    /// window procedure again from inside our own calls (an edit control's
    /// WM_COMMAND notification during EM_REPLACESEL, a modal MessageBox's
    /// loop). Those nested messages are not ones the tray acts on. The consent
    /// question is asked outside it, so Stop, Quit and Settings work meanwhile.
    fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
        APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f))
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn error_box(text: &str) {
        error_box_over(None, text);
    }

    /// With an owner, that window takes no clicks until the box is closed.
    fn error_box_over(owner: Option<HWND>, text: &str) {
        let text = wide(text);
        unsafe { MessageBoxW(owner, PCWSTR(text.as_ptr()), w!("Freefall"), MB_ICONERROR | MB_OK) };
    }

    fn post(hwnd: isize, ev: Event, send: &Sender<Event>) {
        if send.send(ev).is_ok() {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut c_void)), WM_EVENT, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn app_data() -> PathBuf {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    }

    fn load(path: PathBuf) -> t::Saved {
        match std::fs::read(path) {
            Ok(bytes) => t::Saved::read(&bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => t::Saved::Nothing,
            Err(_) => t::Saved::Unreadable,
        }
    }

    fn save(path: PathBuf, value: &str) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, value).map_err(|e| e.to_string())
    }

    fn load_provider() -> t::Saved {
        load(t::settings_path(&app_data()))
    }

    // ---- Credential Manager: the keys, never in a file ----

    fn read_key(env: &str) -> t::Saved {
        let target = wide(&t::credential_target(env));
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        unsafe {
            if CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut cred).is_err() {
                return t::Saved::Nothing;
            }
            let c = &*cred;
            // An empty one has no address.
            let value = if c.CredentialBlob.is_null() {
                t::Saved::Nothing
            } else {
                let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
                t::Saved::read_key(bytes)
            };
            CredFree(cred as *const c_void);
            value
        }
    }

    fn write_key(env: &str, value: &str) -> Result<(), String> {
        let mut target = wide(&t::credential_target(env));
        let mut user = wide("Freefall");
        let mut blob = value.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        unsafe { CredWriteW(&cred, 0) }.map_err(|e| format!("Credential Manager: {e}"))
    }

    // ---- Start when I sign in: the signed-in user's Run key ----

    /// The tray's entry under HKEY_CURRENT_USER (decisions in `t::SignInEntry`).
    struct UserRunKey;

    fn reg_read(key: &str, flags: REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
        let (key, value) = (wide(key), wide(t::RUN_VALUE));
        let mut size = 0u32;
        unsafe {
            let (k, v) = (PCWSTR(key.as_ptr()), PCWSTR(value.as_ptr()));
            if RegGetValueW(HKEY_CURRENT_USER, k, v, flags, None, None, Some(&raw mut size)).is_err() {
                return None;
            }
            let mut data = vec![0u8; size as usize];
            let out = Some(data.as_mut_ptr().cast::<c_void>());
            if RegGetValueW(HKEY_CURRENT_USER, k, v, flags, None, out, Some(&raw mut size)).is_err() {
                return None;
            }
            data.truncate(size as usize);
            Some(data)
        }
    }

    fn reg_delete(key: &str) -> Result<(), String> {
        let (key, value) = (wide(key), wide(t::RUN_VALUE));
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(value.as_ptr())) };
        if r == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        r.ok().map_err(|e| e.to_string())
    }

    impl t::SignInEntry for UserRunKey {
        fn run(&self) -> Option<String> {
            let data = reg_read(t::RUN_KEY, RRF_RT_REG_SZ)?;
            let units: Vec<u16> = data
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&u| u != 0)
                .collect();
            String::from_utf16(&units).ok()
        }

        fn set_run(&mut self, command: &str) -> Result<(), String> {
            let (key, value, data) = (wide(t::RUN_KEY), wide(t::RUN_VALUE), wide(command));
            let bytes = (data.len() * 2) as u32;
            let r = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    PCWSTR(key.as_ptr()),
                    PCWSTR(value.as_ptr()),
                    REG_SZ.0,
                    Some(data.as_ptr().cast::<c_void>()),
                    bytes,
                )
            };
            r.ok().map_err(|e| e.to_string())
        }

        fn delete_run(&mut self) -> Result<(), String> {
            reg_delete(t::RUN_KEY)
        }

        fn approved(&self) -> Option<Vec<u8>> {
            reg_read(t::RUN_APPROVED_KEY, RRF_RT_REG_BINARY)
        }

        fn delete_approved(&mut self) -> Result<(), String> {
            reg_delete(t::RUN_APPROVED_KEY)
        }
    }

    fn starts_at_sign_in() -> bool {
        std::env::current_exe().is_ok_and(|exe| t::starts_at_sign_in(&UserRunKey, &exe))
    }

    /// The menu item. Called outside `with_app`, so a box's own messages find
    /// the app free.
    fn toggle_sign_in() {
        let Ok(exe) = std::env::current_exe() else {
            error_box("Freefall could not find its own program file, so \"Start when I sign in\" did not change.");
            return;
        };
        let mut entry = UserRunKey;
        let on = !t::starts_at_sign_in(&entry, &exe);
        match t::set_start_at_sign_in(&mut entry, &exe, on) {
            Ok(()) => {
                let line = if on {
                    "Freefall starts in the notification area when you sign in."
                } else {
                    "Freefall no longer starts when you sign in."
                };
                with_app(|a| append_log(a.task, line));
            }
            Err(e) => error_box(&format!("Freefall could not change \"Start when I sign in\": {e}")),
        }
    }

    /// `freefall-tray --forget-sign-in`, which the uninstaller runs as the
    /// user: no window and no box, and the uninstall goes on either way.
    pub fn forget_sign_in() {
        if let Ok(exe) = std::env::current_exe() {
            let _ = t::forget_sign_in(&mut UserRunKey, &exe);
        }
    }

    // ---- The brain ----

    fn python() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        brain::bundled_python(&t::client_exe(&exe)).or_else(|| {
            std::env::var_os("FREEFALL_PYTHON")
                .map(PathBuf::from)
                .filter(|p| p.is_file())
        })
    }

    /// Stop the brain and start (or find) one with the saved Settings, on a
    /// worker thread; the answer comes back as an event. Until then nothing runs.
    fn start_brain(app: &mut App) {
        app.url = None;
        app.token = None;
        app.reused = false;
        app.no_answers = 0;
        let (hwnd, send) = (app.tray.0 as isize, app.send.clone());
        app.brains.restart(start_brain_now, move |number, result| {
            post(hwnd, Event::Brain(number, result), &send);
        });
    }

    /// Whether the brain the window runs on still answers. One the tray
    /// started has not exited; one it found still takes connections.
    fn brain_is_up(app: &App) -> bool {
        let Some(url) = &app.url else { return false };
        match app.brains.with(|b| b.gone()) {
            Some(gone) => !gone,
            None => freefall_client_core::transport::loopback_addr(url).is_ok_and(brain::listening),
        }
    }

    /// The brain stopped by itself, or it hangs. Nothing runs until one with
    /// the saved Settings is ready: a client must not find or start another in
    /// its place.
    fn brain_lost(app: &mut App, lost: t::Lost) {
        close_question(app);
        stop_task(app);
        match app.brains.with(|b| b.recent(20)) {
            Some(lines) => {
                append_log(app.task, &format!("{} The last lines it printed:", lost.why()));
                for l in lines {
                    append_log(app.task, &format!("brain: {l}"));
                }
            }
            // One this tray only found: its output went elsewhere.
            None => append_log(app.task, "The brain that was already running has stopped."),
        }
        if t::start_lost_brain_again(app.again.map(|i| i.elapsed())) {
            app.again = Some(Instant::now());
            set_status(app, &format!("{} Starting it again...", lost.why()));
            start_brain(app);
        } else {
            app.brains.stop();
            app.url = None;
            app.token = None;
            set_status(app, lost.again_and_again());
            show(app.task);
        }
    }

    /// The brain took a connection check and never answered. The tray's own
    /// brain is started again when it happens twice in a row; one it only
    /// found is not the tray's to stop.
    fn no_answer(app: &mut App) {
        if app.brains.with(|_| ()).is_none() {
            nothing_started(app, t::FOUND_NO_ANSWER);
            return set_status(app, "The brain does not answer: see the log.");
        }
        app.no_answers += 1;
        if app.no_answers < t::NO_ANSWERS {
            nothing_started(app, t::NO_ANSWER_YET);
            return set_status(app, "The brain did not answer. Try again in a moment.");
        }
        brain_lost(app, t::Lost::NoAnswer);
        nothing_started(app, "Not started. Try again when the brain is ready.");
    }

    fn start_brain_now(wanted: &dyn Fn() -> bool) -> Result<(Option<StartedBrain>, Ready), String> {
        let addr: std::net::SocketAddr = ([127, 0, 0, 1], PORT).into();
        let place = owner::place(addr, &|a| owner::listener(a, std::time::Duration::from_secs(1)))?;
        let (provider, stt) = (load_provider(), load(t::stt_path(&app_data())));
        let keys = t::KEY_ENVS.map(|env| (env, read_key(env)));
        // What cannot be read is left out, so the brain still starts, and is named.
        let unreadable = t::unreadable(&provider, &stt, &keys);
        let (provider, stt) = (provider.text(), stt.text());
        let (addr, moved) = match place {
            Place::Use(_) => {
                // That brain keeps its own settings: say which saved ones it misses.
                let has_key = keys.iter().any(|(_, key)| matches!(key, t::Saved::Text(_)));
                let notice = t::reuse_notice(&provider, &stt, has_key);
                let mut note = String::from("Using the Freefall brain already running on this computer.");
                if let Some(n) = &notice {
                    note.push_str("\r\n");
                    note.push_str(n);
                }
                let ready = Ready {
                    url: owner::url(addr),
                    token: None,
                    note,
                    unapplied: notice.is_some(),
                };
                return Ok((None, ready));
            }
            Place::Start { addr, moved } => (addr, moved),
        };
        let python = python().ok_or(
            "No brain to start: this is not an installed Freefall, and FREEFALL_PYTHON does not name a Python \
             with the brain installed (for a source checkout: scripts\\windows\\dev.ps1 setup, then set \
             FREEFALL_PYTHON to .venv\\Scripts\\python.exe).",
        )?;
        let token = owner::random_hex()?;
        let mut cmd = brain::command(&python, addr, &token);
        // The planner, and for push to talk the speech-to-text the user named
        // (a hosted one needs its key; whisper:small and friends run here once
        // downloaded).
        cmd.args(t::brain_settings_args(&provider, &stt));
        // Its messages then name this app's Settings, not a terminal (config.py).
        cmd.env("FREEFALL_TRAY", "1");
        for (env, key) in keys {
            if let t::Saved::Text(key) = key {
                cmd.env(env, key);
            }
        }
        cmd.creation_flags(CREATE_NO_WINDOW);
        let started = StartedBrain::start_while(cmd, addr, brain::START_WAIT, wanted)?;
        let mut note = format!("Brain ready on {addr}");
        if !provider.is_empty() {
            note.push_str(&format!(" (planner {provider})"));
        }
        for line in unreadable {
            note.push_str(&format!("\r\n{line}"));
        }
        for n in started.notes() {
            note.push_str(&format!("\r\nbrain: {n}"));
        }
        if let Some(m) = moved {
            note.push_str(&format!("\r\n{m}"));
        }
        let ready = Ready {
            url: owner::url(addr),
            token: Some(token),
            note,
            unapplied: false,
        };
        Ok((Some(started), ready))
    }

    // ---- Runs ----

    fn client(args: &[String], token: &Option<String>, url: &str) -> Command {
        let exe = std::env::current_exe().unwrap_or_default();
        let mut cmd = Command::new(t::client_exe(&exe));
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.env_remove(owner::TOKEN_ENV).env_remove(owner::BRAIN_ENV);
        // The tray's brain has the user's Settings. A client that started its
        // own would run on the default planner without a word.
        cmd.env(brain::RUNNING_ONLY_ENV, "1");
        if let Some(tok) = token {
            cmd.env(owner::TOKEN_ENV, tok).env(owner::BRAIN_ENV, url);
        }
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }

    /// Start `cmd` as a client that Stop can reach. Its output comes back
    /// apart, so reading it does not hold up a Stop.
    fn spawn(cmd: &mut Command, keep_input: bool) -> io::Result<(Process, ChildStdout, ChildStderr)> {
        let mut child = cmd.spawn()?;
        let input = child.stdin.take().filter(|_| keep_input);
        match (child.stdout.take(), child.stderr.take()) {
            (Some(out), Some(err)) => {
                let killed = false;
                Ok((Process { child, input, killed }, out, err))
            }
            _ => {
                let _ = child.kill();
                Err(io::Error::other("its output cannot be read"))
            }
        }
    }

    const STOPPED_FIRST: &str = "Stopped before the task started: nothing was shared.";

    /// First a connection check, which names where the screen goes; the
    /// window then asks, and only a yes starts the run.
    #[allow(clippy::too_many_arguments)] // everything one request carries
    fn check_then_ask(
        hwnd: isize,
        send: Sender<Event>,
        runs: Runs<Process>,
        number: u64,
        url: String,
        token: Option<String>,
        args: Vec<String>,
        private: String,
        kind: t::Kind,
        request: Option<String>,
        mode: String,
    ) {
        let planner = load_provider().text();
        std::thread::spawn(move || {
            let mut cmd = client(&["--brain".into(), url.clone()], &token, &url);
            let mut pipes = None;
            let started = runs.check(number, || {
                let (process, out, err) = spawn(&mut cmd, false)?;
                pipes = Some((out, err));
                Ok(process)
            });
            let done = match (started, pipes) {
                (Start::Started, Some((mut out, mut err))) => {
                    let errors = std::thread::spawn(move || {
                        let mut bytes = Vec::new();
                        let _ = err.read_to_end(&mut bytes);
                        bytes
                    });
                    let mut bytes = Vec::new();
                    let _ = out.read_to_end(&mut bytes);
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    let errors = errors.join().unwrap_or_default();
                    let code = runs.wait(number);
                    if runs.stopped(number) {
                        STOPPED_FIRST.into()
                    } else if code == Some(0) {
                        let who = t::recipients(&text).unwrap_or_else(|| "The brain named no hosted service.".into());
                        let live = kind == t::Kind::Live;
                        let consent = Consent {
                            number,
                            conversation: Conversation::of(&mode, &planner, &who, &private, live, token.is_some()),
                            request,
                            question: t::consent_question(&who, &private, kind, token.is_none(), asks(&args)),
                            url,
                            token,
                            args,
                            kind,
                        };
                        return post(hwnd, Event::Consent(consent), &send);
                    } else {
                        let errors = String::from_utf8_lossy(&errors);
                        if t::does_not_answer(&errors) {
                            runs.give_up(number);
                            return post(hwnd, Event::NoAnswer(number), &send);
                        }
                        format!("The connection check failed: {text}{errors}")
                    }
                }
                (Start::Failed(e), _) => format!("Cannot start freefall-windows.exe next to the tray: {e}"),
                _ => STOPPED_FIRST.into(),
            };
            runs.give_up(number);
            post(hwnd, Event::Done(number, t::End::NotStarted, done), &send);
        });
    }

    /// The client with these arguments has questions for the ask window.
    fn asks(args: &[String]) -> bool {
        args.iter().any(|a| a == t::TRAY_ASKS)
    }

    /// `before`: what the client may tell the brain about earlier requests.
    fn run_task(hwnd: isize, send: Sender<Event>, runs: Runs<Process>, mut c: Consent, before: Option<String>) {
        std::thread::spawn(move || {
            if before.is_some() {
                c.args.push("--earlier".into());
            }
            let mut cmd = client(&c.args, &c.token, &c.url);
            let mut pipes = None;
            let started = runs.run(c.number, || {
                let (mut process, out, err) = spawn(&mut cmd, true)?;
                if let (Some(text), Some(input)) = (&before, process.input.as_mut()) {
                    // The pipe holds it all, so this waits for nobody. A
                    // client that cannot read it says so itself.
                    let _ = input.write_all(earlier::line(text).as_bytes());
                }
                pipes = Some((out, err));
                Ok(process)
            });
            let (end, done) = match (started, pipes) {
                (Start::Started, Some((out, err))) => {
                    let s2 = send.clone();
                    let errs = std::thread::spawn(move || {
                        for l in BufReader::new(err).lines().map_while(Result::ok) {
                            post(hwnd, Event::Line(l), &s2);
                        }
                    });
                    // Only its own output has questions: what other programs
                    // print may end up among the errors.
                    let asks = asks(&c.args);
                    for l in BufReader::new(out).lines().map_while(Result::ok) {
                        let about = asks && question::read(&l).is_some();
                        let ev = if about {
                            Event::Question(c.number, l)
                        } else {
                            Event::Line(l)
                        };
                        post(hwnd, ev, &send);
                    }
                    let _ = errs.join();
                    // Stop reaches the client until it has ended.
                    match runs.wait(c.number) {
                        Some(0) => (t::End::Ended, "Done.".to_string()),
                        Some(1) => (
                            t::End::Failed,
                            "Stopped (the brain stopped the task, time ran out, or it failed: see above).".into(),
                        ),
                        Some(code) => (t::End::Failed, format!("The client exited with code {code}.")),
                        None => (t::End::Failed, "Stopped.".into()),
                    }
                }
                (Start::Failed(e), _) => (t::End::NotStarted, format!("cannot start the client: {e}")),
                _ => (t::End::NotStarted, STOPPED_FIRST.into()),
            };
            post(hwnd, Event::Done(c.number, end, done), &send);
        });
    }

    // ---- Windows and controls ----

    #[allow(clippy::too_many_arguments)] // CreateWindowExW's own shape
    unsafe fn control(
        parent: HWND,
        class: PCWSTR,
        text: &str,
        style: WINDOW_STYLE,
        x: i32,
        y: i32,
        w_: i32,
        h: i32,
        id: usize,
    ) -> HWND {
        let text = wide(text);
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                PCWSTR(text.as_ptr()),
                WS_CHILD | WS_VISIBLE | style,
                x,
                y,
                w_,
                h,
                Some(parent),
                Some(HMENU(id as *mut c_void)),
                None,
                None,
            )
        }
        .unwrap_or_default();
        let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
        unsafe { SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1))) };
        let _ = HFONT(font.0);
        hwnd
    }

    fn item(parent: HWND, id: usize) -> HWND {
        unsafe { GetDlgItem(Some(parent), id as i32) }.unwrap_or_default()
    }

    fn text_of(hwnd: HWND) -> String {
        let len = unsafe { GetWindowTextLengthW(hwnd) };
        let mut buf = vec![0u16; len as usize + 1];
        let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..n as usize])
    }

    fn set_text(hwnd: HWND, s: &str) {
        let s = wide(s);
        unsafe {
            let _ = SetWindowTextW(hwnd, PCWSTR(s.as_ptr()));
        }
    }

    /// Add a line to the log. Past `t::LOG_MAX` the oldest lines go.
    fn append_log(task: HWND, line: &str) {
        let log = item(task, ID_LOG);
        let s = wide(&format!("{}\r\n", t::log_line(line)));
        let mut len = unsafe { GetWindowTextLengthW(log) } as usize;
        if len + s.len() > t::LOG_MAX {
            let mut text = vec![0u16; len + 1];
            let n = unsafe { GetWindowTextW(log, &mut text) } as usize;
            let cut = t::log_cut(&text[..n]);
            let none = [0u16];
            unsafe {
                SendMessageW(log, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(cut as isize)));
                SendMessageW(
                    log,
                    EM_REPLACESEL,
                    Some(WPARAM(0)),
                    Some(LPARAM(none.as_ptr() as isize)),
                );
                len = GetWindowTextLengthW(log) as usize;
            }
        }
        unsafe {
            SendMessageW(log, EM_SETSEL, Some(WPARAM(len)), Some(LPARAM(len as isize)));
            SendMessageW(log, EM_REPLACESEL, Some(WPARAM(0)), Some(LPARAM(s.as_ptr() as isize)));
        }
    }

    fn show(hwnd: HWND) {
        unsafe {
            // SW_SHOW leaves a minimized window minimized.
            let minimized = IsIconic(hwnd).as_bool();
            let _ = ShowWindow(hwnd, if minimized { SW_RESTORE } else { SW_SHOW });
            let _ = SetForegroundWindow(hwnd);
        }
    }

    unsafe fn top_window(class: PCWSTR, title: PCWSTR, w_: i32, h: i32) -> windows::core::Result<HWND> {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                title,
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                w_,
                h,
                None,
                None,
                None,
                None,
            )
        }
    }

    /// The log. An edit control takes 30,000 characters unless told
    /// otherwise, and then ignores every further line without a word.
    unsafe fn log_box(hwnd: HWND) {
        unsafe {
            let log = control(
                hwnd,
                w!("EDIT"),
                "",
                WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32) | WS_BORDER | WS_VSCROLL,
                12,
                142,
                728,
                250,
                ID_LOG,
            );
            SendMessageW(log, EM_SETLIMITTEXT, Some(WPARAM(2 * t::LOG_MAX)), Some(LPARAM(0)));
        }
    }

    unsafe fn build_task(hwnd: HWND) {
        unsafe {
            let st = WINDOW_STYLE(0);
            let edit = WINDOW_STYLE((ES_AUTOHSCROLL as u32) | WS_BORDER.0 | WS_TABSTOP.0);
            control(
                hwnd,
                w!("STATIC"),
                "What should Freefall do? Type it and Run, or press Talk (Ctrl+Shift+Space) and say it.",
                st,
                12,
                12,
                520,
                18,
                0,
            );
            control(hwnd, w!("EDIT"), "", edit, 12, 32, 520, 24, ID_TEXT);
            control(hwnd, w!("STATIC"), "Mode", st, 12, 66, 250, 18, 0);
            let mode = control(
                hwnd,
                w!("COMBOBOX"),
                "",
                WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP | WS_VSCROLL,
                12,
                86,
                300,
                200,
                ID_MODE,
            );
            for (label, _) in t::MODES {
                let l = wide(label);
                SendMessageW(mode, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(l.as_ptr() as isize)));
            }
            SendMessageW(mode, CB_SETCURSEL, Some(WPARAM(0)), Some(LPARAM(0)));
            control(
                hwnd,
                w!("STATIC"),
                "Only this app (Private mode, optional, e.g. Word)",
                st,
                322,
                66,
                300,
                18,
                0,
            );
            control(hwnd, w!("EDIT"), "", edit, 322, 86, 210, 24, ID_PRIVATE);
            control(
                hwnd,
                w!("BUTTON"),
                "Run",
                WINDOW_STYLE(BS_DEFPUSHBUTTON as u32) | WS_TABSTOP,
                542,
                32,
                90,
                26,
                ID_RUN,
            );
            control(
                hwnd,
                w!("BUTTON"),
                "Stop",
                WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP,
                542,
                84,
                90,
                26,
                ID_STOPBTN,
            );
            control(
                hwnd,
                w!("BUTTON"),
                "Talk",
                WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP,
                640,
                32,
                100,
                26,
                ID_TALK,
            );
            control(
                hwnd,
                w!("BUTTON"),
                "Live",
                WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP,
                640,
                84,
                100,
                26,
                ID_LIVE,
            );
            control(
                hwnd,
                w!("BUTTON"),
                "Speak (Live voice)",
                WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
                640,
                116,
                110,
                20,
                ID_SPEAK,
            );
            control(
                hwnd,
                w!("STATIC"),
                "Starting the brain...",
                st,
                12,
                120,
                620,
                18,
                ID_STATUS,
            );
            log_box(hwnd);
        }
    }

    unsafe fn build_settings(hwnd: HWND) {
        unsafe {
            let st = WINDOW_STYLE(0);
            let edit = WINDOW_STYLE((ES_AUTOHSCROLL as u32) | WS_BORDER.0 | WS_TABSTOP.0);
            control(
                hwnd,
                w!("STATIC"),
                "Planner model (vendor:model), e.g. openrouter:anthropic/claude-haiku-5.5 or ollama:qwen3.5",
                st,
                12,
                12,
                520,
                18,
                0,
            );
            control(
                hwnd,
                w!("EDIT"),
                &load_provider().text(),
                edit,
                12,
                32,
                520,
                24,
                ID_PROVIDER,
            );
            control(
                hwnd,
                w!("STATIC"),
                "API key for that vendor (kept in Windows Credential Manager; empty keeps the saved one)",
                st,
                12,
                66,
                520,
                18,
                0,
            );
            control(
                hwnd,
                w!("EDIT"),
                "",
                WINDOW_STYLE(edit.0 | ES_PASSWORD as u32),
                12,
                86,
                520,
                24,
                ID_KEY,
            );
            control(
                hwnd,
                w!("STATIC"),
                "Live model (optional), e.g. gemini-live:gemini-live-1 or openai-realtime:gpt-realtime",
                st,
                12,
                120,
                520,
                18,
                0,
            );
            control(
                hwnd,
                w!("EDIT"),
                &load(t::live_path(&app_data())).text(),
                edit,
                12,
                140,
                520,
                24,
                ID_LIVE_PROVIDER,
            );
            control(
                hwnd,
                w!("STATIC"),
                "API key for the Live model's company (Credential Manager; empty keeps the saved one)",
                st,
                12,
                174,
                520,
                18,
                0,
            );
            control(
                hwnd,
                w!("EDIT"),
                "",
                WINDOW_STYLE(edit.0 | ES_PASSWORD as u32),
                12,
                194,
                520,
                24,
                ID_LIVE_KEY,
            );
            control(
                hwnd,
                w!("STATIC"),
                "Speech-to-text for Talk (optional): whisper:small on this computer, or openai:gpt-4o-mini-transcribe",
                st,
                12,
                228,
                520,
                18,
                0,
            );
            control(
                hwnd,
                w!("EDIT"),
                &load(t::stt_path(&app_data())).text(),
                edit,
                12,
                248,
                520,
                24,
                ID_STT,
            );
            control(
                hwnd,
                w!("BUTTON"),
                t::ASKS_LABEL,
                WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
                12,
                282,
                520,
                20,
                ID_ASKS,
            );
            let on = usize::from(asks_on());
            SendMessageW(item(hwnd, ID_ASKS), BM_SETCHECK, Some(WPARAM(on)), Some(LPARAM(0)));
            control(
                hwnd,
                w!("BUTTON"),
                "Save and restart the brain",
                WINDOW_STYLE(BS_DEFPUSHBUTTON as u32) | WS_TABSTOP,
                12,
                312,
                220,
                28,
                ID_SAVE,
            );
        }
    }

    fn menu(status: &str, talk: &str, running: bool, asked: bool, sign_in: bool, apps: &[String]) -> Option<HMENU> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            let s = wide(status);
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, ID_STATUS, PCWSTR(s.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            if asked {
                let _ = AppendMenuW(menu, MF_STRING, ID_ANSWER, w!("Answer the question..."));
            }
            let _ = AppendMenuW(menu, MF_STRING, ID_TASK, w!("New task..."));
            let talk = wide(talk);
            let _ = AppendMenuW(menu, MF_STRING, ID_TALK, PCWSTR(talk.as_ptr()));
            let stop = if running { MF_STRING } else { MF_STRING | MF_GRAYED };
            let _ = AppendMenuW(menu, stop, ID_STOP, w!("Stop task"));
            if apps.is_empty() {
                let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w!("Open an app"));
            } else if let Ok(list) = CreatePopupMenu() {
                for (n, name) in apps.iter().enumerate() {
                    let name = wide(name);
                    let _ = AppendMenuW(list, MF_STRING, ID_APPS + n, PCWSTR(name.as_ptr()));
                }
                // It goes with the menu it is in.
                let _ = AppendMenuW(menu, MF_POPUP, list.0 as usize, w!("Open an app"));
            }
            let _ = AppendMenuW(menu, MF_STRING, ID_SETTINGS, w!("Settings..."));
            let _ = AppendMenuW(menu, MF_STRING, ID_BRAIN_LOG, w!("Show brain log"));
            let check = if sign_in { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, check, ID_SIGN_IN, w!("Start when I sign in"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, w!("Quit Freefall"));
            Some(menu)
        }
    }

    /// Show the menu at the pointer. The id of what was picked, 0 for nothing.
    fn pick(hwnd: HWND, menu: HMENU) -> usize {
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let picked = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD, pt.x, pt.y, None, hwnd, None);
            let _ = DestroyMenu(menu);
            picked.0 as usize
        }
    }

    /// Look for the apps "Open an app" offers when the menu opens next.
    fn read_apps(app: &App) {
        let (hwnd, send) = (app.tray.0 as isize, app.send.clone());
        std::thread::spawn(move || post(hwnd, Event::Apps(apps::choices(&opener::added())), &send));
    }

    /// Ask, and open the app on a yes: the user's own pick, with no brain and
    /// no task. The tray goes on meanwhile, and offers no other app until then.
    fn open_app(app: &mut App, name: String) {
        app.opening = true;
        let (hwnd, send) = (app.tray.0 as isize, app.send.clone());
        std::thread::spawn(move || {
            let ask = |text: &str| Some(win::question::ask(text, &opener::Start::default()));
            let said = opener::run(&name, &opener::added(), &apps::Real, ask);
            post(hwnd, Event::Opened(said), &send);
        });
    }

    /// The Ready line. On a brain this tray did not start, it says so: the log
    /// names the saved Settings that brain leaves out.
    fn set_ready(app: &mut App) {
        if app.reused {
            set_status(app, t::REUSED_STATUS);
        } else {
            set_status(app, "Ready. Esc twice stops a task.");
        }
    }

    fn set_status(app: &mut App, s: &str) {
        app.status = s.to_string();
        set_text(item(app.task, ID_STATUS), s);
        let mut nid = icon_data(app.tray);
        nid.uFlags = NIF_TIP;
        fill_tip(&mut nid, &format!("Freefall: {s}"));
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// A notice from the icon, only while the task window is closed or
    /// minimized: then nobody sees its log. Without a sound, as the microphone
    /// may be on.
    fn notice(app: &App, text: &str) {
        if unsafe { IsWindowVisible(app.task).as_bool() && !IsIconic(app.task).as_bool() } {
            return;
        }
        let mut nid = icon_data(app.tray);
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
        fill(&mut nid.szInfoTitle, "Freefall");
        fill(&mut nid.szInfo, text);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
        #[cfg(test)]
        tests::NOTICES.with(|n| n.borrow_mut().push(text.to_string()));
    }

    fn take_talk_key(task: HWND, keys: HOT_KEY_MODIFIERS) -> bool {
        unsafe { RegisterHotKey(Some(task), HOTKEY_TALK, keys, VK_SPACE.0 as u32) }.is_ok()
    }

    /// Once the icon is there: another program has the Talk key.
    fn tell_taken_key(app: &App) {
        if !app.talk_key {
            notice(app, t::TALK_KEY_TAKEN);
        }
    }

    /// Talk in the icon's menu: what its button says now, and the key.
    fn talk_item(app: &App) -> String {
        let button = text_of(item(app.task, ID_TALK));
        if app.talk_key {
            format!("{button}\t{}", t::TALK_KEY)
        } else {
            button
        }
    }

    /// The user asked for something and nothing starts: say why.
    fn nothing_started(app: &App, why: &str) {
        append_log(app.task, why);
        notice(app, why);
    }

    fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        }
    }

    fn fill_tip(nid: &mut NOTIFYICONDATAW, s: &str) {
        fill(&mut nid.szTip, s);
    }

    /// `s` in a fixed field of zeros, cut to leave its last one.
    fn fill(field: &mut [u16], s: &str) {
        let last = field.len() - 1;
        for (to, unit) in field[..last].iter_mut().zip(s.encode_utf16()) {
            *to = unit;
        }
    }

    /// The user's own Stop or Save: the end of that request needs no notice.
    fn user_stop(app: &mut App) {
        close_question(app);
        app.stopped = app.request;
        app.follow_ups.stopped();
        stop_task(app);
    }

    /// Stop the request, wherever it is: its connection check, its question
    /// or its client. No client starts for it after this.
    fn stop_task(app: &App) {
        if !app.runs.stop() || app.runs.tell(|_| ()).is_some() {
            return;
        }
        // Not started yet: an open question is answered with No.
        if let Some(question) = open_question(app.task) {
            answer(question, IDNO);
        }
    }

    /// The question on screen for `task`. Not GetLastActivePopup: that names
    /// `task` itself once it was activated again (a click on the icon).
    fn open_question(task: HWND) -> Option<HWND> {
        let popup = unsafe { GetWindow(task, GW_ENABLEDPOPUP) }.ok()?;
        (popup != task && !popup.is_invalid()).then_some(popup)
    }

    fn answer(question: HWND, button: MESSAGEBOX_RESULT) {
        unsafe {
            let _ = PostMessageW(Some(question), WM_COMMAND, WPARAM(button.0 as usize), LPARAM(0));
        }
    }

    /// One line to the running client: Enter ends a talk or Live, yes/no answers a confirmation.
    fn tell_client(app: &App, line: &str) -> bool {
        app.runs
            .tell(|p| match p.input.as_mut() {
                Some(input) => writeln!(input, "{line}").and_then(|_| input.flush()).is_ok(),
                None => false,
            })
            .unwrap_or(false)
    }

    // ---- The ask window ----

    fn asks_on() -> bool {
        load(t::asks_path(&app_data())) == t::Saved::Text(t::ASKS_ON.into())
    }

    fn close_question(app: &mut App) {
        if app.question.take().is_some() {
            ask_window::hide(app.ask_window);
        }
    }

    /// A line of the running client about a question.
    fn on_question(app: &mut App, line: &str) {
        append_log(app.task, &question::log(line));
        let now = Instant::now();
        let act = match (question::read(line), &mut app.question) {
            (Some(Line::Opened { id, wait, text }), open) => {
                let new = open.insert(Question::new(id, wait, text, now));
                ask_window::show(app.ask_window, new);
                return set_status(app, t::ASKS_STATUS);
            }
            (Some(Line::Told(_)), _) => return notice(app, t::DO_IT_YOURSELF),
            // Nothing is on its way that Cancel could still stop.
            (Some(Line::Changed(_)), _) => {
                close_question(app);
                return set_status(app, t::CHANGED_STATUS);
            }
            (Some(Line::Failed(_)), _) => {
                close_question(app);
                return set_status(app, t::FAILED_STATUS);
            }
            (Some(Line::Over), Some(q)) => {
                q.over();
                Act::Nothing
            }
            (Some(Line::Closed { id, yes }), Some(q)) => q.closed(id, yes == Some(true), now),
            (Some(voice), Some(q)) => {
                q.voice(&voice);
                Act::Nothing
            }
            _ => return,
        };
        follow(app, act);
    }

    /// Every `question::TICK` while a question is open.
    fn on_tick(app: &mut App) {
        let sight = ask_window::sight(app.ask_window);
        if let Some(act) = app.question.as_mut().map(|q| q.tick(sight, Instant::now())) {
            follow(app, act);
        }
    }

    /// One of its buttons; closing the window is a no.
    fn on_answer(app: &mut App, yes: bool) {
        if let Some(act) = app.question.as_mut().map(|q| q.press(yes, Instant::now())) {
            follow(app, act);
            if !yes {
                question_over(app);
            }
        }
    }

    fn question_over(app: &mut App) {
        if app.question.is_some() {
            close_question(app);
            set_status(app, t::started_status(t::Kind::Text));
        }
    }

    fn follow(app: &mut App, act: Act) {
        match act {
            Act::Nothing => {}
            Act::Tell(line) => {
                if !tell_client(app, &line) {
                    append_log(
                        app.task,
                        "Freefall could not pass your answer on, so it stops the task.",
                    );
                    close_question(app);
                    stop_task(app);
                }
            }
            Act::Stop => {
                append_log(app.task, "Stopped. It may have been sent already: look in the app.");
                user_stop(app);
            }
            Act::Close => question_over(app),
        }
        if let Some(q) = &app.question {
            ask_window::refresh(app.ask_window, q);
        }
    }

    fn set_buttons(app: &App) {
        let (talk, live) = match app.active {
            Some(t::Kind::Talk) => ("Send", "Live"),
            Some(t::Kind::Live) => ("Talk", "Stop Live"),
            _ => ("Talk", "Live"),
        };
        set_text(item(app.task, ID_TALK), talk);
        set_text(item(app.task, ID_LIVE), live);
    }

    fn ask(owner: HWND, question: &str, style: MESSAGEBOX_STYLE) -> bool {
        let q = wide(question);
        unsafe { MessageBoxW(Some(owner), PCWSTR(q.as_ptr()), w!("Freefall"), style) == IDYES }
    }

    /// Run, Talk or Live. Pressing Talk or Live again while it runs sends
    /// Enter to the client: the talk is sent, Live stops.
    fn start_request(app: &mut App, kind: t::Kind) {
        let running = app.runs.tell(|_| ()).is_some();
        if running && kind != t::Kind::Text && app.active == Some(kind) {
            if kind == t::Kind::Talk && !app.listening {
                let why = "The microphone is not on yet: speak when it says Listening.";
                append_log(app.task, why);
                return notice(app, why);
            }
            tell_client(app, "");
            if kind == t::Kind::Talk {
                append_log(app.task, "Sent; transcribing.");
                set_status(app, "Transcribing what you said...");
                app.active = None; // a second press does nothing more
                set_buttons(app);
            }
            return;
        }
        // A double click, or a press while the connection check runs or the
        // question is open, starts nothing more.
        if app.runs.busy() {
            return nothing_started(app, "A task is starting or running: stop it first.");
        }
        let Some(url) = app.url.clone() else {
            return nothing_started(app, "The brain is not ready yet.");
        };
        if !brain_is_up(app) {
            brain_lost(app, t::Lost::Stopped);
            return nothing_started(app, "Not started. Try again when the brain is ready.");
        }
        let task = text_of(item(app.task, ID_TEXT));
        let private = text_of(item(app.task, ID_PRIVATE));
        let sel = unsafe { SendMessageW(item(app.task, ID_MODE), CB_GETCURSEL, None, None) }.0;
        let mode = t::MODES.get(sel.max(0) as usize).map(|m| m.1).unwrap_or("dry-run");
        let speak = unsafe { SendMessageW(item(app.task, ID_SPEAK), BM_GETCHECK, None, None) }.0 == 1;
        let live = load(t::live_path(&app_data()));
        if kind == t::Kind::Live && live == t::Saved::Unreadable {
            append_log(app.task, &t::unreadable_setting("Live model"));
        }
        let request = t::Request {
            kind,
            task: task.clone(),
            mode: mode.to_string(),
            private: private.clone(),
            live_provider: live.text(),
            speak,
            // Never a question from a brain that is not the tray's own.
            asks: asks_on() && app.token.is_some(),
        };
        let args = match t::client_args(&url, &request) {
            Ok(a) => a,
            Err(e) => return nothing_started(app, &e),
        };
        if mode == "background" && kind != t::Kind::Live && asks_on() && !request.asks {
            append_log(app.task, t::ASKS_NOT_HERE);
        }
        let Some(number) = app.runs.begin() else { return };
        app.request = number;
        append_log(
            app.task,
            &match kind {
                t::Kind::Text => format!("> {task}"),
                t::Kind::Talk => "> (talk)".into(),
                t::Kind::Live => "> (Live)".into(),
            },
        );
        check_then_ask(
            app.tray.0 as isize,
            app.send.clone(),
            app.runs.clone(),
            number,
            url,
            app.token.clone(),
            args,
            private,
            kind,
            (kind == t::Kind::Text).then_some(task),
            mode.to_string(),
        );
    }

    /// Save in Settings. An error is shown by the caller, outside `with_app`:
    /// Stop must work while that box is open.
    fn on_save(app: &mut App) -> Result<(), String> {
        let spec = t::check_provider(&text_of(item(app.settings, ID_PROVIDER)))?;
        let key = text_of(item(app.settings, ID_KEY));
        if !key.trim().is_empty() {
            let Some(env) = t::key_env(&spec) else {
                return Err(t::KEY_FOR_WHOM.into());
            };
            write_key(env, key.trim())?;
            set_text(item(app.settings, ID_KEY), "");
        }
        let live = text_of(item(app.settings, ID_LIVE_PROVIDER)).trim().to_string();
        let live_key = text_of(item(app.settings, ID_LIVE_KEY));
        if !live_key.trim().is_empty() {
            let Some(env) = t::live_key_env(&live) else {
                return Err("Name the Live model first: its key is saved for that company.".into());
            };
            write_key(env, live_key.trim())?;
            set_text(item(app.settings, ID_LIVE_KEY), "");
        }
        let stt = text_of(item(app.settings, ID_STT)).trim().to_string();
        let asks = unsafe { SendMessageW(item(app.settings, ID_ASKS), BM_GETCHECK, None, None) }.0 == 1;
        for (path, value) in [
            (t::settings_path(&app_data()), spec.as_str()),
            (t::live_path(&app_data()), live.as_str()),
            (t::stt_path(&app_data()), stt.as_str()),
            (t::asks_path(&app_data()), if asks { t::ASKS_ON } else { "" }),
        ] {
            save(path, value).map_err(|e| format!("Cannot save the settings: {e}"))?;
        }
        unsafe {
            let _ = ShowWindow(app.settings, SW_HIDE);
        }
        // A request made with the old settings ends here, started or not, and
        // another model gets nothing of what was said before.
        user_stop(app);
        app.follow_ups.forget();
        // Stop our brain, started or still starting, and start one with the new settings.
        app.again = None;
        set_status(app, "Restarting the brain...");
        start_brain(app);
        Ok(())
    }

    /// Every BRAIN_CHECK_MS and after each task: never say Ready without a
    /// brain. Only one the tray started; one it found is looked at per task.
    fn check_brain(app: &mut App) {
        if app.url.is_some() && app.brains.with(|b| b.gone()) == Some(true) {
            brain_lost(app, t::Lost::Stopped);
        }
    }

    fn on_event(app: &mut App, ev: Event) {
        match ev {
            // A newer start replaced this one while its answer was on the way.
            Event::Brain(number, _) if !app.brains.is_latest(number) => {}
            Event::Brain(_, Ok(ready)) => {
                app.url = Some(ready.url);
                app.token = ready.token;
                app.reused = ready.unapplied;
                for l in ready.note.split("\r\n") {
                    append_log(app.task, l);
                }
                set_ready(app);
            }
            Event::Brain(_, Err(e)) => {
                append_log(app.task, &format!("The brain did not start: {e}"));
                set_status(app, "No brain: see the log, fix Settings, then Save.");
                show(app.task);
            }
            // One that was stopped meanwhile asks nothing more.
            Event::Question(number, line) => {
                if number == app.request && app.runs.tell(|_| ()).is_some() {
                    on_question(app, &line);
                }
            }
            // Only shown: these lines ask for nothing.
            Event::Line(l) => {
                app.follow_ups.line(&l, Instant::now());
                append_log(app.task, &l);
                if let Some(status) = app.active.and_then(|kind| t::listening_status(kind, &l)) {
                    app.listening = true;
                    set_status(app, status);
                    notice(app, status);
                }
            }
            Event::Done(number, end, s) => {
                app.follow_ups.ended();
                append_log(app.task, &s);
                // The next request may already have its own buttons and status.
                if number == app.request {
                    close_question(app);
                    if number != app.stopped {
                        notice(app, t::end_notice(end));
                    }
                    app.active = None;
                    set_buttons(app);
                    // Not while the brain restarts or after it failed.
                    if app.url.is_some() {
                        set_ready(app);
                        check_brain(app);
                    }
                }
            }
            // Asked outside `with_app` (see WM_EVENT).
            Event::Consent(_) => {}
            // A brain started since then is not the one that was asked.
            Event::NoAnswer(number) if number != app.request || app.url.is_none() => {
                append_log(app.task, STOPPED_FIRST);
            }
            Event::NoAnswer(_) => no_answer(app),
            Event::Apps(apps) => app.apps = apps,
            Event::Opened(said) => {
                app.opening = false;
                match said {
                    Ok(said) => append_log(app.task, &said),
                    Err(why) if why == opener::DECLINED => append_log(app.task, "No app opened."),
                    Err(why) => nothing_started(app, &t::not_opened(&why)),
                }
            }
        }
    }

    /// Ask, and start the client on a yes. Called outside `with_app`, so that
    /// Stop, Quit and a Settings save still work while the question is open;
    /// each of them ends the request, and then a yes starts nothing.
    fn ask_consent(c: Consent) {
        let Some((task, stopped, before)) = with_app(|a| {
            a.no_answers = 0;
            let before = a.follow_ups.before(c.conversation.as_ref(), Instant::now());
            (a.task, a.runs.stopped(c.number), before.is_some())
        }) else {
            return;
        };
        let question = if before {
            t::also_earlier(&c.question)
        } else {
            c.question.clone()
        };
        let yes = !stopped && ask(task, &question, START_QUESTION);
        with_app(|app| {
            // Looked at again after the answer: a Stop, Quit or save may have
            // come meanwhile, and then no answer starts anything.
            if !yes || app.runs.stopped(c.number) {
                // Closed because the brain stopped, not by the user.
                if app.runs.stopped(c.number) && app.stopped != c.number {
                    notice(app, t::end_notice(t::End::NotStarted));
                }
                app.runs.give_up(c.number);
                return append_log(app.task, "Not started: nothing was shared.");
            }
            // It may have stopped while the question was open.
            if !brain_is_up(app) {
                app.runs.give_up(c.number);
                brain_lost(app, t::Lost::Stopped);
                notice(app, t::end_notice(t::End::NotStarted));
                return append_log(app.task, "Not started: nothing was shared.");
            }
            set_status(app, t::started_status(c.kind));
            app.active = Some(c.kind);
            app.listening = false;
            set_buttons(app);
            // Looked at again: some of it may have grown too old meanwhile.
            let now = Instant::now();
            let before = app.follow_ups.before(c.conversation.as_ref(), now);
            app.follow_ups.asked(c.request.as_deref(), now);
            run_task(app.tray.0 as isize, app.send.clone(), app.runs.clone(), c, before);
        });
    }

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let taskbar = TASKBAR_CREATED.load(std::sync::atomic::Ordering::Relaxed);
        if taskbar != 0 && msg == taskbar {
            let tray = tray_hwnd();
            if !add_icon(tray) {
                retry_icon(tray);
            }
            return LRESULT(0);
        }
        match msg {
            WM_TRAY => {
                let what = (lp.0 & 0xFFFF) as u32;
                if what == WM_LBUTTONUP || what == NIN_BALLOONUSERCLICK {
                    with_app(|a| show(a.task));
                } else if what == WM_RBUTTONUP || what == WM_CONTEXTMENU {
                    let (status, talk, running, asked, apps) = with_app(|a| {
                        let apps = if a.opening { Vec::new() } else { a.apps.clone() };
                        (
                            a.status.clone(),
                            talk_item(a),
                            a.runs.busy(),
                            a.question.is_some(),
                            apps,
                        )
                    })
                    .unwrap_or_default();
                    let menu = menu(&status, &talk, running, asked, starts_at_sign_in(), &apps);
                    let picked = menu.map_or(0, |menu| pick(hwnd, menu));
                    // By the list this menu showed: `App::apps` may be newer.
                    if let Some(name) = picked.checked_sub(ID_APPS).and_then(|n| apps.get(n)) {
                        with_app(|a| open_app(a, name.clone()));
                    } else if picked != 0 {
                        unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(picked), LPARAM(0));
                        }
                    }
                    with_app(|a| read_apps(a));
                }
                LRESULT(0)
            }
            WM_EVENT => {
                loop {
                    let ev = with_app(|a| a.events.try_recv().ok()).flatten();
                    match ev {
                        Some(Event::Consent(c)) => ask_consent(c),
                        Some(ev) => {
                            with_app(|a| on_event(a, ev));
                        }
                        None => break,
                    }
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = wp.0 & 0xFFFF;
                if with_app(|a| a.ask_window == hwnd) == Some(true) {
                    let button = match id {
                        ask_window::ID_YES => Some(true),
                        // Esc comes as IDCANCEL.
                        ask_window::ID_NO => Some(false),
                        _ if id == IDCANCEL.0 as usize => Some(false),
                        _ => None,
                    };
                    // The high word says what happened to it: 0 is a press.
                    if let Some(yes) = button.filter(|_| wp.0 >> 16 == 0) {
                        with_app(|a| on_answer(a, yes));
                    }
                    return LRESULT(0);
                }
                if id == ID_SAVE {
                    if let Some((settings, Err(e))) = with_app(|a| (a.settings, on_save(a))) {
                        error_box_over(Some(settings), &e);
                    }
                    return LRESULT(0);
                }
                if id == ID_SIGN_IN {
                    toggle_sign_in();
                    return LRESULT(0);
                }
                with_app(|a| match id {
                    ID_TASK => show(a.task),
                    ID_SETTINGS => show(a.settings),
                    ID_ANSWER if a.question.is_some() => ask_window::bring(a.ask_window),
                    ID_BRAIN_LOG => {
                        let lines = a.brains.with(|b| b.recent(40)).unwrap_or_default();
                        append_log(a.task, "--- brain log (last lines) ---");
                        for l in &lines {
                            append_log(a.task, &format!("brain: {l}"));
                        }
                        if lines.is_empty() {
                            append_log(a.task, "(this tray did not start the brain, or it printed nothing)");
                        }
                        show(a.task);
                    }
                    ID_STOP | ID_STOPBTN => user_stop(a),
                    ID_RUN => start_request(a, t::Kind::Text),
                    ID_TALK => start_request(a, t::Kind::Talk),
                    ID_LIVE => start_request(a, t::Kind::Live),
                    ID_QUIT => {
                        stop_task(a);
                        unsafe {
                            let _ = DestroyWindow(a.tray);
                        }
                    }
                    _ => {}
                });
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_BRAIN => {
                with_app(|a| {
                    check_brain(a);
                    a.follow_ups.expire(Instant::now());
                });
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                ask_window::power(wp, lp);
                LRESULT(1)
            }
            WM_TIMER if wp.0 == ask_window::TIMER => {
                with_app(on_tick);
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_ICON => {
                let tries = ICON_TRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                let added = add_icon(hwnd);
                if added || !t::icon_retry(tries) {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_ICON);
                    }
                }
                if added {
                    with_app(|a| tell_taken_key(a));
                }
                if !added && !t::icon_retry(tries) {
                    with_app(|a| {
                        append_log(
                            a.task,
                            "The notification area did not take the icon; this window stays open.",
                        );
                        append_log(a.task, "The icon comes back when Explorer restarts.");
                        show(a.task);
                    });
                }
                LRESULT(0)
            }
            // The task and settings windows get these (the tray window is
            // message-only); answering twice is harmless.
            WM_QUERYENDSESSION => end_session(t::SessionEnd::Asked),
            WM_ENDSESSION => end_session(if wp.0 != 0 {
                t::SessionEnd::Ending
            } else {
                t::SessionEnd::Cancelled
            }),
            WM_HOTKEY if wp.0 as i32 == HOTKEY_TALK => {
                with_app(|a| start_request(a, t::Kind::Talk));
                LRESULT(0)
            }
            // The task and settings windows hide instead of closing.
            WM_CLOSE => {
                with_app(|a| {
                    if a.ask_window == hwnd {
                        on_answer(a, false);
                    }
                });
                let is_tray = is_tray(hwnd);
                if is_tray {
                    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
                } else {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    LRESULT(0)
                }
            }
            WM_DESTROY => {
                let is_tray = is_tray(hwnd);
                if is_tray {
                    let nid = icon_data(hwnd);
                    unsafe {
                        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                        PostQuitMessage(0);
                    }
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
    }

    /// `at_sign_in`: started by the Run entry, so only the icon appears; the
    /// task window opens when the icon cannot be added, or the brain fails.
    pub fn run(at_sign_in: bool) -> Result<(), String> {
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None).map_err(|e| e.to_string())?.into();
            let icon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
            let class = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance,
                hIcon: icon,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as usize as *mut c_void),
                lpszClassName: w!("FreefallTray"),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err("cannot register the window class".into());
            }
            // One tray app per user session: a second launch just shows the
            // first one's window. The named mutex comes first, so two launches
            // at once cannot both pass the window check; it is held until the
            // tray closes.
            let name = wide(t::SINGLE_INSTANCE);
            let single = CreateMutexW(None, false, PCWSTR(name.as_ptr())).map_err(|e| e.to_string())?;
            let first = GetLastError() != ERROR_ALREADY_EXISTS;
            if !first {
                // The other tray may still be creating its window.
                for _ in 0..50 {
                    if let Ok(other) = FindWindowW(w!("FreefallTray"), w!("Freefall task")) {
                        show(other);
                        return Ok(());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                let _ = CloseHandle(single);
                error_box("Freefall is already starting or closing. Try again in a moment.");
                return Ok(());
            }
            if let Ok(other) = FindWindowW(w!("FreefallTray"), w!("Freefall task")) {
                let _ = CloseHandle(single);
                show(other);
                return Ok(());
            }
            TASKBAR_CREATED.store(
                RegisterWindowMessageW(w!("TaskbarCreated")),
                std::sync::atomic::Ordering::Relaxed,
            );
            let tray = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("FreefallTray"),
                w!("Freefall tray"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance),
                None,
            )
            .map_err(|e| e.to_string())?;
            TRAY_HWND.store(tray.0 as isize, std::sync::atomic::Ordering::Relaxed);
            let task = top_window(w!("FreefallTray"), w!("Freefall task"), 780, 440).map_err(|e| e.to_string())?;
            build_task(task);
            let settings =
                top_window(w!("FreefallTray"), w!("Freefall settings"), 560, 396).map_err(|e| e.to_string())?;
            build_settings(settings);
            let ask_window = ask_window::create(w!("FreefallTray")).map_err(|e| e.to_string())?;
            // An update closes the tray (`session_end`). Windows Installer
            // then starts it again with this argument, so the icon comes back
            // without a window. Only after an update: "Start when I sign in"
            // stays the user's choice. Without it the user starts it as before.
            let quietly = wide(t::AT_SIGN_IN);
            let only_updates = RESTART_NO_CRASH | RESTART_NO_HANG | RESTART_NO_REBOOT;
            let _ = RegisterApplicationRestart(PCWSTR(quietly.as_ptr()), only_updates);

            TRAY_ICON.store(icon.0 as isize, std::sync::atomic::Ordering::Relaxed);
            // Just after sign-in the notification area may not take the icon
            // yet: retry for a while instead of exiting (the task window opens
            // anyway, or, started at sign-in, when the retries run out).
            let icon_added = add_icon(tray);
            if !icon_added {
                retry_icon(tray);
            }

            let (send, events) = channel();
            APP.with(|a| {
                *a.borrow_mut() = Some(App {
                    tray,
                    task,
                    settings,
                    ask_window,
                    question: None,
                    events,
                    send,
                    brains: Brains::new(),
                    again: None,
                    url: None,
                    token: None,
                    status: "Starting the brain...".into(),
                    runs: Runs::new(),
                    request: 0,
                    no_answers: 0,
                    stopped: 0,
                    active: None,
                    listening: false,
                    talk_key: false,
                    reused: false,
                    follow_ups: FollowUps::default(),
                    apps: Vec::new(),
                    opening: false,
                })
            });
            append_log(
                task,
                "Freefall for Windows (preview). Type a task and Run, or Talk (Ctrl+Shift+Space) and say it, or start Live. \
                 Drive (real clicks and keys) is off in this community build.",
            );
            let talk_key = take_talk_key(task, TALK_KEYS);
            with_app(|a| a.talk_key = talk_key);
            if !talk_key {
                append_log(task, t::TALK_KEY_TAKEN);
            }
            if !at_sign_in {
                show(task);
                let _ = UpdateWindow(task);
            }
            if icon_added {
                with_app(|a| tell_taken_key(a));
            }
            with_app(start_brain);
            with_app(|a| read_apps(a));
            SetTimer(Some(tray), TIMER_BRAIN, t::BRAIN_CHECK_MS, None);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if t::held_enter(msg.message, msg.wParam.0, msg.lParam.0) {
                    continue;
                }
                // Tab between controls and Enter on Run in the task window.
                if [task, settings, ask_window]
                    .iter()
                    .any(|w| IsDialogMessageW(*w, &msg).as_bool())
                {
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            // A task still running (the session ended while a box was open) is
            // stopped first, then the brain, started or still starting. Then a
            // new launch may start at once.
            APP.with(|a| {
                if let Some(app) = a.borrow_mut().take() {
                    stop_task(&app);
                    app.brains.stop();
                }
            });
            let _ = CloseHandle(single);
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        thread_local! {
            /// Every notice given in this test.
            pub static NOTICES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        }

        fn log_text(parent: HWND) -> String {
            text_of(item(parent, ID_LOG))
        }

        /// The real edit control, in a window that is never shown.
        #[test]
        fn the_log_takes_lines_past_the_edit_controls_own_limit_and_stays_bounded() {
            let line = |n: usize| format!("line {n:05} {}", "x".repeat(70));
            let parent = unsafe {
                let style = WINDOW_EX_STYLE::default();
                let parent = CreateWindowExW(
                    style,
                    w!("STATIC"),
                    w!(""),
                    WS_OVERLAPPED,
                    0,
                    0,
                    780,
                    440,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                log_box(parent);
                parent
            };
            // About 99,600 characters: the control's own limit is 30,000.
            for n in 0..1_200 {
                append_log(parent, &line(n));
            }
            let text = log_text(parent);
            assert_eq!(text.lines().count(), 1_200);
            assert!(text.starts_with(&line(0)) && text.ends_with(&format!("{}\r\n", line(1_199))));
            // Days later: the oldest lines are gone, the newest are there.
            for n in 1_200..6_000 {
                append_log(parent, &line(n));
            }
            let text = log_text(parent);
            assert!(text.len() <= t::LOG_MAX, "{}", text.len());
            assert!(text.len() > t::LOG_MAX / 2, "{}", text.len());
            assert!(
                text.starts_with("line 0") && !text.starts_with(&line(0)),
                "{}",
                &text[..10]
            );
            assert!(text.ends_with(&format!("{}\r\n", line(5_999))));
            unsafe { DestroyWindow(parent) }.unwrap();
        }

        /// Real menus, never shown.
        #[test]
        fn the_menu_lists_the_apps_it_can_open() {
            let entry = 5;
            let apps = ["Calculator", "Paint"].map(String::from);
            let shown = menu("Ready", "Talk", false, false, false, &apps).unwrap();
            let none = menu("Ready", "Talk", false, false, false, &[]).unwrap();
            unsafe {
                let list = GetSubMenu(shown, entry);
                assert_eq!(GetMenuItemCount(Some(list)), 2);
                let ids = [0, 1].map(|n| GetMenuItemID(list, n) as usize);
                assert_eq!(ids, [ID_APPS, ID_APPS + 1]);
                assert!(GetSubMenu(none, entry).is_invalid());
                let state = GetMenuState(none, entry as u32, MF_BYPOSITION);
                assert_eq!(state & MF_GRAYED.0, MF_GRAYED.0);
                DestroyMenu(shown).unwrap();
                DestroyMenu(none).unwrap();
            }
        }

        /// Tests that open real boxes: only with FREEFALL_WINDOWS_E2E=1, as
        /// tests/e2e_windows.rs. CI's end to end step runs them by this name.
        mod desktop {
            use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

            use super::*;

            fn given_desktop() -> bool {
                let given = std::env::var("FREEFALL_WINDOWS_E2E").as_deref() == Ok("1");
                if !given {
                    eprintln!("skipped: set FREEFALL_WINDOWS_E2E=1 on a Windows desktop you can give to the test");
                }
                given
            }

            fn test_window() -> HWND {
                unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("STATIC"),
                        w!("Freefall test"),
                        WS_OVERLAPPED,
                        0,
                        0,
                        300,
                        200,
                        None,
                        None,
                        None,
                        None,
                    )
                }
                .unwrap()
            }

            /// A real question. Its owner is activated again while it is open, as a
            /// click on the tray icon does; Stop still finds it and answers No.
            #[test]
            fn stop_answers_the_open_question_after_its_window_was_activated_again() {
                if !given_desktop() {
                    return;
                }
                let owner = test_window();
                show(owner);
                assert_eq!(open_question(owner), None, "nothing asked yet");
                let task = owner.0 as isize;
                let stop = std::thread::spawn(move || {
                    let task = HWND(task as *mut c_void);
                    let pause = || std::thread::sleep(std::time::Duration::from_millis(100));
                    let mut question = None;
                    for _ in 0..100 {
                        question = open_question(task);
                        if question.is_some() {
                            break;
                        }
                        pause();
                    }
                    let Some(first) = question else {
                        // Never leave the test waiting for an answer.
                        let any = unsafe { FindWindowW(w!("#32770"), w!("Freefall")) };
                        any.into_iter().for_each(|q| answer(q, IDYES));
                        return false;
                    };
                    pause();
                    // DM_GETDEFID: the button Enter presses, in the low word.
                    let enter = unsafe { SendMessageW(first, WM_USER, None, None) }.0 & 0xFFFF;
                    show(task);
                    pause();
                    let found = open_question(task) == Some(first);
                    // Yes ends the test when the question was lost.
                    answer(first, if found { IDNO } else { IDYES });
                    assert_eq!(enter, IDNO.0 as isize, "Enter alone answers No");
                    found
                });
                let yes = ask(owner, "Synthetic question: start?", START_QUESTION);
                assert!(stop.join().unwrap(), "the question was found");
                assert!(!yes);
                unsafe { DestroyWindow(owner) }.unwrap();
            }

            /// The tray's own window procedure and windows, closed, as after a
            /// start at sign-in or a click on the X. `act` gets the task window.
            /// Returns the log and whether that window is open now.
            fn with_a_closed_window(act: impl FnOnce(HWND)) -> (String, bool) {
                let (tray, task, settings, ask_window) = unsafe {
                    let class = WNDCLASSW {
                        lpfnWndProc: Some(wndproc),
                        hInstance: GetModuleHandleW(None).unwrap().into(),
                        lpszClassName: w!("FreefallTrayTest"),
                        ..Default::default()
                    };
                    let _ = RegisterClassW(&class); // there already from the test before
                    let window = || top_window(w!("FreefallTrayTest"), w!("Freefall test"), 780, 440).unwrap();
                    let (tray, task, settings) = (window(), window(), window());
                    build_task(task);
                    let ask_window = ask_window::create(w!("FreefallTrayTest")).unwrap();
                    (tray, task, settings, ask_window)
                };
                let (send, events) = channel();
                APP.with(|a| {
                    *a.borrow_mut() = Some(App {
                        tray,
                        task,
                        settings,
                        ask_window,
                        question: None,
                        events,
                        send,
                        brains: Brains::new(),
                        again: None,
                        url: None,
                        token: None,
                        status: "Starting the brain...".into(),
                        runs: Runs::new(),
                        request: 0,
                        no_answers: 0,
                        stopped: 0,
                        active: None,
                        listening: false,
                        talk_key: true,
                        reused: false,
                        follow_ups: FollowUps::default(),
                        apps: Vec::new(),
                        opening: false,
                    })
                });
                let open = || unsafe { IsWindowVisible(task) }.as_bool();
                assert!(!open());
                notices(); // one thread may run every test
                act(task);
                let result = (log_text(task), open());
                APP.with(|a| drop(a.borrow_mut().take()));
                for window in [task, settings, ask_window, tray] {
                    unsafe { DestroyWindow(window) }.unwrap();
                }
                result
            }

            /// Give the tray a brain of its own that takes connections (nobody
            /// accepts them) and never answers. It lives as long as the listener.
            fn a_brain_that_hangs(app: &mut App) -> std::net::TcpListener {
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let addr = listener.local_addr().unwrap();
                let (kept, ready) = channel();
                app.brains.restart(
                    move |_| {
                        let mut cmd = Command::new("cmd.exe");
                        // Reads a line that never comes.
                        cmd.args(["/d", "/c", "set /p x="]).creation_flags(CREATE_NO_WINDOW);
                        let brain = StartedBrain::start(cmd, addr, std::time::Duration::from_secs(10))?;
                        Ok((Some(brain), ()))
                    },
                    move |_, result| kept.send(result).unwrap(),
                );
                ready.recv().unwrap().unwrap();
                app.url = Some(owner::url(addr));
                app.request = 1;
                listener
            }

            fn notices() -> Vec<String> {
                NOTICES.with(|n| n.borrow_mut().drain(..).collect())
            }

            /// The Talk key works while the window is closed.
            #[test]
            fn a_talk_key_that_starts_nothing_says_why_with_the_window_closed() {
                if !given_desktop() {
                    return;
                }
                let press = |task| {
                    let key = Some(WPARAM(HOTKEY_TALK as usize));
                    unsafe { SendMessageW(task, WM_HOTKEY, key, Some(LPARAM(0))) };
                };
                let (log, open) = with_a_closed_window(press);
                assert!(log.contains("The brain is not ready yet."), "{log}");
                assert_eq!(notices(), ["The brain is not ready yet."]);
                assert!(!open);
                // An open window has the log.
                with_a_closed_window(|task| {
                    show(task);
                    press(task);
                });
                assert!(notices().is_empty());
            }

            #[test]
            fn a_taken_talk_key_is_told_with_the_window_closed() {
                if !given_desktop() {
                    return;
                }
                for (ours, open, told) in [
                    (false, false, vec![t::TALK_KEY_TAKEN]),
                    (false, true, vec![]), // its log has it
                    (true, false, vec![]),
                ] {
                    with_a_closed_window(|task| {
                        if open {
                            show(task);
                        }
                        with_app(|a| {
                            a.talk_key = ours;
                            tell_taken_key(a);
                            let key = if ours { "\tCtrl+Shift+Space" } else { "" };
                            assert_eq!(talk_item(a), format!("Talk{key}"));
                            a.active = Some(t::Kind::Talk);
                            set_buttons(a);
                            assert_eq!(talk_item(a), format!("Send{key}"));
                        });
                    });
                    assert_eq!(notices(), told);
                }
            }

            /// Real keys on the German layout, where the right Alt key is AltGr.
            #[test]
            fn altgr_with_space_goes_to_the_app_and_the_talk_key_talks() {
                use windows::Win32::UI::Input::KeyboardAndMouse::{
                    ActivateKeyboardLayout, GetKeyboardLayout, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS,
                    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KLF_ACTIVATE,
                    LoadKeyboardLayoutW, MOD_ALT, SendInput, SetFocus, UnregisterHotKey,
                };
                if !given_desktop() {
                    return;
                }
                const EXTENDED: u16 = 0x100;
                const ALT_GR: &[u16] = &[0x38 | EXTENDED];
                const CTRL_SHIFT: &[u16] = &[0x1D, 0x2A];
                const SPACE: u16 = 0x39;
                let send = |scan: u16, up: bool| {
                    let mut flags = KEYEVENTF_SCANCODE;
                    flags |= if scan & EXTENDED != 0 {
                        KEYEVENTF_EXTENDEDKEY
                    } else {
                        KEYBD_EVENT_FLAGS(0)
                    };
                    flags |= if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
                    let ki = KEYBDINPUT {
                        wScan: scan & 0xFF,
                        dwFlags: flags,
                        ..Default::default()
                    };
                    let input = INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 { ki },
                    };
                    assert_eq!(unsafe { SendInput(&[input], size_of::<INPUT>() as i32) }, 1);
                };
                // What the thread gets in half a second: talks, and spaces for the app.
                let pump = || {
                    let (mut talks, mut spaces) = (0, 0);
                    let until = Instant::now() + std::time::Duration::from_millis(500);
                    let mut msg = MSG::default();
                    while Instant::now() < until {
                        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                            talks += usize::from(msg.message == WM_HOTKEY);
                            let down = matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN);
                            spaces += usize::from(down && msg.wParam.0 == VK_SPACE.0 as usize);
                            // Alt+Space, handed on, would open a menu and wait there.
                            if !(WM_KEYFIRST..=WM_KEYLAST).contains(&msg.message) {
                                unsafe { DispatchMessageW(&msg) };
                            }
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    (talks, spaces)
                };
                let app = test_window();
                for _ in 0..5 {
                    show(app);
                    let _ = unsafe { SetFocus(Some(app)) };
                    pump();
                    if unsafe { GetForegroundWindow() } == app {
                        break;
                    }
                    // Windows gives the front to a process after a tap on Alt.
                    [false, true].into_iter().for_each(|up| send(0x38, up));
                }
                assert_eq!(
                    unsafe { GetForegroundWindow() },
                    app,
                    "the test's window has the keyboard"
                );
                let before = unsafe { GetKeyboardLayout(0) };
                let mut seen = Vec::new();
                for layout in [w!("00000407"), w!("00000409")] {
                    unsafe { LoadKeyboardLayoutW(layout, KLF_ACTIVATE) }.unwrap();
                    pump();
                    for (keys, held) in [
                        (MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, ALT_GR),
                        (TALK_KEYS, ALT_GR),
                        (TALK_KEYS, CTRL_SHIFT),
                    ] {
                        assert!(take_talk_key(app, keys));
                        held.iter().for_each(|k| send(*k, false));
                        send(SPACE, false);
                        send(SPACE, true);
                        held.iter().rev().for_each(|k| send(*k, true));
                        seen.push(pump());
                        unsafe { UnregisterHotKey(Some(app), HOTKEY_TALK) }.unwrap();
                    }
                }
                unsafe {
                    ActivateKeyboardLayout(before, KLF_ACTIVATE).unwrap();
                    DestroyWindow(app).unwrap();
                }
                // The first is why the key has no Alt: there AltGr with Space talks.
                let german = [(1, 0), (0, 1), (1, 0)];
                let us = [(0, 1), (0, 1), (1, 0)];
                assert_eq!(seen, [german, us].concat());
            }

            /// Started with the key: the user has to know when to speak.
            #[test]
            fn a_talk_with_the_window_closed_says_when_the_microphone_is_on() {
                if !given_desktop() {
                    return;
                }
                with_a_closed_window(|task| {
                    let press = || {
                        let key = Some(WPARAM(HOTKEY_TALK as usize));
                        unsafe { SendMessageW(task, WM_HOTKEY, key, Some(LPARAM(0))) };
                    };
                    let number = with_app(|a| {
                        a.request = a.runs.begin().unwrap();
                        // A client that waits for a line on its input.
                        let mut cmd = Command::new("cmd.exe");
                        cmd.args(["/d", "/c", "set /p x= & exit 0"])
                            .stdin(Stdio::piped())
                            .stdout(Stdio::piped())
                            .stderr(Stdio::piped())
                            .creation_flags(CREATE_NO_WINDOW);
                        let started = a.runs.run(a.request, || spawn(&mut cmd, true).map(|(p, _, _)| p));
                        assert!(matches!(started, Start::Started));
                        a.active = Some(t::Kind::Talk);
                        a.request
                    })
                    .unwrap();
                    press();
                    let early = notices();
                    assert!(early.len() == 1 && early[0].contains("not on yet"), "{early:?}");
                    with_app(|a| on_event(a, Event::Line("voice: listening".into())));
                    let on = notices();
                    assert!(on.len() == 1 && on[0].starts_with("Listening"), "{on:?}");
                    with_app(|a| on_event(a, Event::Line("task: voice: listening".into())));
                    assert!(notices().is_empty(), "what was said is no status");
                    press();
                    with_app(|a| assert_eq!(a.active, None, "the second press sends it"));
                    let runs = with_app(|a| a.runs.clone()).unwrap();
                    assert_eq!(runs.wait(number), Some(0), "the client got the line");
                });
            }

            #[test]
            fn the_end_of_a_request_is_told_without_the_answer_with_the_window_closed() {
                if !given_desktop() {
                    return;
                }
                let done = |a: &mut App, end| {
                    a.request += 1;
                    let number = a.request;
                    on_event(a, Event::Line("say: The invoice is from May 3.".into()));
                    on_event(a, Event::Done(number, end, "Done.".into()));
                };
                let ends = [t::End::Ended, t::End::Failed, t::End::NotStarted];
                let (log, _) = with_a_closed_window(|_| {
                    with_app(|a| ends.map(|end| done(a, end)));
                });
                assert!(log.contains("The invoice is from May 3."), "{log}");
                assert_eq!(notices(), ends.map(t::end_notice));
                with_a_closed_window(|task| {
                    show(task);
                    with_app(|a| done(a, t::End::Ended));
                });
                assert!(notices().is_empty(), "an open window has the log");
            }

            /// Nobody needs to hear of their own Stop. The next request's end is told.
            #[test]
            fn a_request_the_user_stopped_ends_without_a_notice() {
                if !given_desktop() {
                    return;
                }
                with_a_closed_window(|task| {
                    let end = |number| {
                        with_app(|a| {
                            a.request = number;
                            on_event(a, Event::Done(number, t::End::Failed, "Stopped.".into()));
                        });
                    };
                    with_app(|a| a.request = 1);
                    unsafe { SendMessageW(task, WM_COMMAND, Some(WPARAM(ID_STOP)), Some(LPARAM(0))) };
                    end(1);
                    assert!(notices().is_empty());
                    end(2);
                    assert_eq!(notices(), [t::end_notice(t::End::Failed)]);
                });
            }

            #[test]
            fn a_click_on_the_notice_opens_the_window() {
                if !given_desktop() {
                    return;
                }
                let (_, open) = with_a_closed_window(|task| {
                    let click = Some(LPARAM(NIN_BALLOONUSERCLICK as isize));
                    unsafe { SendMessageW(task, WM_TRAY, Some(WPARAM(1)), click) };
                });
                assert!(open);
            }

            /// A minimized window shows no log either, and a click brings it back.
            #[test]
            fn a_minimized_window_counts_as_closed_and_a_click_restores_it() {
                if !given_desktop() {
                    return;
                }
                with_a_closed_window(|task| {
                    let minimized = || unsafe { IsIconic(task) }.as_bool();
                    unsafe {
                        let _ = ShowWindow(task, SW_SHOWMINNOACTIVE);
                    }
                    assert!(minimized());
                    let key = Some(WPARAM(HOTKEY_TALK as usize));
                    unsafe { SendMessageW(task, WM_HOTKEY, key, Some(LPARAM(0))) };
                    assert_eq!(notices(), ["The brain is not ready yet."]);
                    let click = Some(LPARAM(NIN_BALLOONUSERCLICK as isize));
                    unsafe { SendMessageW(task, WM_TRAY, Some(WPARAM(1)), click) };
                    assert!(!minimized());
                });
            }

            /// The brain stopped before the question got a yes: that is told.
            /// The user's own Stop is not.
            #[test]
            fn a_question_that_closes_by_itself_is_told_with_the_window_closed() {
                if !given_desktop() {
                    return;
                }
                for by_the_user in [false, true] {
                    with_a_closed_window(|_| {
                        let number = with_app(|a| {
                            a.request = a.runs.begin().unwrap();
                            if by_the_user {
                                user_stop(a)
                            } else {
                                stop_task(a)
                            }
                            a.request
                        })
                        .unwrap();
                        // Stopped already, so no box opens.
                        ask_consent(Consent {
                            number,
                            question: "Synthetic question".into(),
                            url: String::new(),
                            token: None,
                            args: Vec::new(),
                            kind: t::Kind::Text,
                            request: None,
                            conversation: None,
                        });
                        let told = notices();
                        if by_the_user {
                            assert!(told.is_empty(), "{told:?}");
                        } else {
                            assert_eq!(told, [t::end_notice(t::End::NotStarted)]);
                        }
                    });
                }
            }

            /// What the client prints reaches the next request.
            #[test]
            fn an_answer_in_the_log_is_kept_for_the_follow_up() {
                if !given_desktop() {
                    return;
                }
                with_a_closed_window(|_| {
                    with_app(|a| {
                        let now = Instant::now();
                        let chat = Conversation::of("guide", "synthetic", "none", "", false, true);
                        a.follow_ups.before(chat.as_ref(), now);
                        a.follow_ups.asked(Some("Rename the invoice"), now);
                        on_event(a, Event::Line("say: March or April?".into()));
                        let told = a.follow_ups.before(chat.as_ref(), Instant::now()).unwrap();
                        assert!(told.ends_with("Freefall answered: March or April?"));
                    });
                });
            }

            /// A running request whose client writes down the first line it is told.
            fn a_client_that_repeats(a: &mut App) -> BufReader<ChildStdout> {
                a.request = a.runs.begin().unwrap();
                let mut cmd = Command::new("cmd.exe");
                cmd.args(["/d", "/v:on", "/c", "set /p x= & echo !x!"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .creation_flags(CREATE_NO_WINDOW);
                let mut output = None;
                let started = a.runs.run(a.request, || {
                    let (process, out, _) = spawn(&mut cmd, true)?;
                    output = Some(out);
                    Ok(process)
                });
                assert!(matches!(started, Start::Started));
                BufReader::new(output.unwrap())
            }

            /// Ask, let `act` answer, and return what the client was told.
            /// The pointer waits in the other corner.
            fn told_after(lines: &[&str], act: impl FnOnce(HWND)) -> String {
                let mut told = String::new();
                with_a_closed_window(|_| {
                    unsafe { SetCursorPos(2, 2) }.unwrap();
                    let (window, mut client) = with_app(|a| {
                        let client = a_client_that_repeats(a);
                        let number = a.request;
                        for line in lines {
                            on_event(a, Event::Question(number, line.to_string()));
                        }
                        (a.ask_window, client)
                    })
                    .unwrap();
                    assert!(unsafe { IsWindowVisible(window) }.as_bool());
                    act(window);
                    // Nothing it was told ends it too.
                    with_app(|a| a.runs.tell(|p| p.input = None));
                    client.read_line(&mut told).unwrap();
                });
                told.trim().into()
            }

            /// Let the windows work until `done`, for this long at most.
            fn work_until(seconds: u64, done: impl Fn() -> bool) -> bool {
                let until = Instant::now() + std::time::Duration::from_secs(seconds);
                let mut msg = MSG::default();
                while Instant::now() < until {
                    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        unsafe { DispatchMessageW(&msg) };
                    }
                    if done() {
                        return true;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                false
            }

            fn heading() -> String {
                with_app(|a| a.question.as_ref().map(|q| q.words().0))
                    .flatten()
                    .unwrap_or_default()
            }

            #[test]
            fn a_question_leaves_the_keyboard_where_it_was_and_a_click_on_yes_answers() {
                use windows::Win32::UI::Input::KeyboardAndMouse::{
                    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT, SendInput,
                };
                if !given_desktop() {
                    return;
                }
                let front = || unsafe { GetForegroundWindow() };
                let told = told_after(&["ask k_1 55 In \"Notes\": press #1"], |window| {
                    let before = front();
                    let yes = item(window, ask_window::ID_YES);
                    let works = || unsafe { IsWindowEnabled(yes) }.as_bool();
                    assert!(!works(), "a click on its way there is no yes");
                    assert!(work_until(5, works), "{:?}", ask_window::sight(window));
                    let mut at = RECT::default();
                    unsafe {
                        GetWindowRect(yes, &mut at).unwrap();
                        SetCursorPos((at.left + at.right) / 2, (at.top + at.bottom) / 2).unwrap();
                    }
                    let press = [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP].map(|flag| INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dwFlags: flag,
                                ..Default::default()
                            },
                        },
                    });
                    assert_eq!(unsafe { SendInput(&press, size_of::<INPUT>() as i32) }, 2);
                    assert!(work_until(5, || !works()), "the click was taken");
                    assert_eq!(front(), before);
                    assert_ne!(front(), window);
                });
                assert_eq!(told, "answer k_1 yes");
            }

            /// The person asked for this send. It goes by itself, and only while
            /// they can see the window.
            #[test]
            fn a_send_waits_while_something_lies_over_its_window() {
                if !given_desktop() {
                    return;
                }
                let lines = ["goes k_1 55 1 In \"Dana\": Hi", "answer: microphone off"];
                let told = told_after(&lines, |window| {
                    let cover = unsafe {
                        let mut at = RECT::default();
                        GetWindowRect(window, &mut at).unwrap();
                        // Not a STATIC: Windows looks through one of the same thread.
                        CreateWindowExW(
                            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                            w!("FreefallTrayTest"),
                            w!(""),
                            WS_POPUP | WS_VISIBLE,
                            at.left + 60,
                            at.top + 60,
                            200,
                            100,
                            None,
                            None,
                            None,
                            None,
                        )
                        .unwrap()
                    };
                    work_until(3, || false);
                    assert!(heading().contains("Move it away"), "{}", heading());
                    unsafe { DestroyWindow(cover) }.unwrap();
                    let sent = || heading() == "Sending.";
                    assert!(work_until(5, sent), "{:?} {}", ask_window::sight(window), heading());
                });
                assert_eq!(told, "answer k_1 yes");
            }

            #[test]
            fn closing_the_question_or_esc_is_a_no_and_stop_takes_it_away() {
                if !given_desktop() {
                    return;
                }
                let send = |window, message, id: usize| unsafe {
                    SendMessageW(window, message, Some(WPARAM(id)), Some(LPARAM(0)));
                };
                for (message, id) in [(WM_CLOSE, 0), (WM_COMMAND, IDCANCEL.0 as usize)] {
                    let told = told_after(&["ask k_1 55 press #1"], |window| {
                        send(window, message, id);
                        assert!(!unsafe { IsWindowVisible(window) }.as_bool());
                    });
                    assert_eq!(told, "answer k_1 no");
                }
                let told = told_after(&["ask k_1 55 press #1"], |window| {
                    send(with_app(|a| a.task).unwrap(), WM_COMMAND, ID_STOP);
                    assert!(!unsafe { IsWindowVisible(window) }.as_bool());
                });
                assert_eq!(told, "");
            }

            /// Passes without the notices too: this always opened the window.
            #[test]
            fn a_brain_that_cannot_start_opens_the_closed_window() {
                if !given_desktop() {
                    return;
                }
                let (log, open) = with_a_closed_window(|_| {
                    with_app(|a| on_event(a, Event::Brain(0, Err("synthetic".into()))));
                });
                assert!(log.contains("The brain did not start: synthetic"), "{log}");
                assert!(open);
            }

            #[test]
            fn a_brain_that_does_not_answer_twice_is_started_again() {
                if !given_desktop() {
                    return;
                }
                let (log, open) = with_a_closed_window(|_| {
                    with_app(|a| {
                        let _listener = a_brain_that_hangs(a);
                        on_event(a, Event::NoAnswer(1));
                        assert_eq!(a.brains.with(|b| b.gone()), Some(false), "once may be a busy brain");
                        assert!(a.url.is_some() && a.again.is_none());
                        on_event(a, Event::NoAnswer(1));
                        // Before the start it asked for gets anywhere.
                        a.brains.stop();
                        assert_eq!(a.status, "The brain does not answer. Starting it again...");
                        assert!(a.url.is_none() && a.again.is_some());
                    });
                });
                assert!(log.contains(t::NO_ANSWER_YET), "{log}");
                assert!(!open);
                let told = [t::NO_ANSWER_YET, "Not started. Try again when the brain is ready."];
                assert_eq!(notices(), told);
            }

            /// Not over and over: the window opens and says what to do.
            #[test]
            fn a_brain_that_hangs_again_soon_is_stopped_and_the_window_opens() {
                if !given_desktop() {
                    return;
                }
                let (_, open) = with_a_closed_window(|_| {
                    with_app(|a| {
                        let _listener = a_brain_that_hangs(a);
                        a.again = Some(Instant::now());
                        on_event(a, Event::NoAnswer(1));
                        on_event(a, Event::NoAnswer(1));
                        assert_eq!(a.status, t::Lost::NoAnswer.again_and_again());
                        assert!(a.url.is_none() && a.brains.with(|_| ()).is_none());
                    });
                });
                assert!(open);
            }

            /// One the tray only found is not its to stop, and an answer that
            /// comes after a new start says nothing about the new brain.
            #[test]
            fn only_the_trays_own_brain_that_was_asked_is_given_up() {
                if !given_desktop() {
                    return;
                }
                let (log, _) = with_a_closed_window(|_| {
                    with_app(|a| {
                        a.request = 1;
                        a.url = Some("ws://127.0.0.1:1/v1/session".into());
                        for _ in 0..3 {
                            on_event(a, Event::NoAnswer(1));
                        }
                        assert!(a.url.is_some() && a.again.is_none());
                        let _listener = a_brain_that_hangs(a);
                        a.request = 2;
                        on_event(a, Event::NoAnswer(1));
                        a.url = None;
                        on_event(a, Event::NoAnswer(2));
                        assert_eq!(a.no_answers, 0);
                        assert_eq!(a.brains.with(|b| b.gone()), Some(false));
                    });
                });
                assert!(log.contains(t::FOUND_NO_ANSWER), "{log}");
            }

            /// The box about a failed Save keeps Settings from another Save.
            #[test]
            fn an_error_box_holds_its_window_until_it_is_closed() {
                if !given_desktop() {
                    return;
                }
                let owner = test_window();
                show(owner);
                let window = owner.0 as isize;
                let close = std::thread::spawn(move || {
                    let window = HWND(window as *mut c_void);
                    let mut found = None;
                    for _ in 0..100 {
                        found = open_question(window);
                        if found.is_some() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    let held = found.is_some() && !unsafe { IsWindowEnabled(window) }.as_bool();
                    // Never leave the test waiting for an answer.
                    let open = found.or_else(|| unsafe { FindWindowW(w!("#32770"), w!("Freefall")) }.ok());
                    if let Some(open) = open {
                        unsafe { PostMessageW(Some(open), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
                    }
                    held
                });
                error_box_over(Some(owner), "Synthetic error.");
                assert!(close.join().unwrap(), "the box holds its window");
                assert!(unsafe { IsWindowEnabled(owner) }.as_bool());
                unsafe { DestroyWindow(owner) }.unwrap();
            }
        }

        /// `cmd.exe` as the client: Stop ends a real process, and a check's
        /// client gets no input to wait on.
        #[test]
        fn stop_ends_a_real_client_process() {
            let cmd = |line: &str| {
                let mut cmd = Command::new("cmd.exe");
                cmd.args(["/d", "/c", line])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .creation_flags(CREATE_NO_WINDOW);
                cmd
            };
            let runs: Runs<Process> = Runs::new();
            let n = runs.begin().unwrap();
            // Reads a line that never comes: only a closed input lets it end.
            let started = runs.check(n, || spawn(&mut cmd("set /p x= & exit 0"), false).map(|(p, _, _)| p));
            assert!(matches!(started, Start::Started));
            assert_eq!(runs.wait(n), Some(0));
            let started = runs.run(n, || spawn(&mut cmd("set /p x= & exit 0"), true).map(|(p, _, _)| p));
            assert!(matches!(started, Start::Started));
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert_eq!(runs.tell(|p| p.ended()), Some(None), "it waits for its input");
            assert!(runs.stop());
            assert_eq!(runs.wait(n), None, "ended by Stop, not by itself");
            assert!(!runs.busy());
            // One that failed by itself keeps its code, also when Stop comes late.
            let (mut failed, _, _) = spawn(&mut cmd("exit 1"), true).unwrap();
            while failed.ended().is_none() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            failed.kill();
            assert_eq!(failed.ended(), Some(Some(1)));
        }
    }
}
