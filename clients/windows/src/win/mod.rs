//! The real Windows backends. Compiled on Windows only; every decision they
//! make lives in the OS-neutral modules next to this one, tested on any OS.

pub mod apps;
pub mod ask_window;
pub mod audio;
pub mod awake;
pub mod ax;
pub mod capture;
pub mod input;
pub mod jpeg;
pub mod monitor;
pub mod paint;
pub mod probe;
pub mod question;
pub mod speak;

use freefall_client_core::backend::Backends;
use freefall_client_core::privacy::TargetBinding;
use std::sync::OnceLock;

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

use crate::winlist;

/// Once per process, on the thread that runs the session: per-monitor DPI
/// awareness (every coordinate is a physical pixel) and a COM apartment.
pub fn init() -> Result<(), String> {
    // SAFETY: process-wide settings, called before any window or COM object.
    unsafe {
        // Fails when already set (by a manifest): fine either way.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() {
            return Err(format!("COM: {}", windows::core::Error::from(hr)));
        }
    }
    keep_com_alive()
}

/// Hold the multithreaded apartment for the life of the process, once.
///
/// `windows` caches WinRT activation factories in statics (the capture
/// backend's `GraphicsCaptureSession::IsSupported()` is the first). When the
/// last thread that initialized COM exits, Windows tears the apartment down
/// and the cached factory is left dangling: the next thread to call `init`
/// and build a capture backend crashed with an access violation (seen on
/// Windows 11 running `tests/e2e_windows.rs` in one process). The usage
/// count keeps the apartment, and what the statics point at, alive.
fn keep_com_alive() -> Result<(), String> {
    static HELD: OnceLock<Result<(), String>> = OnceLock::new();
    HELD.get_or_init(|| {
        // SAFETY: no preconditions. The cookie is never released, on purpose.
        unsafe { CoIncrementMTAUsage() }
            .map(|_| ())
            .map_err(|e| format!("COM: {e}"))
    })
    .clone()
}

/// The app instance for `--private NAME`: the process of the topmost visible
/// window whose executable is NAME.exe (a Store app's through its frame).
/// When none matches, the error lists the windows that were considered.
pub fn find_target(name: &str) -> Result<TargetBinding, String> {
    winlist::find_target_in(
        &probe::raw_windows(),
        name,
        &probe::memo_start_time(),
        &probe::image_path,
        &probe::title,
    )
}

/// Capture, UI Automation, input and the process probe. `target` is the
/// bound instance in Private mode; None for full screen.
pub fn backends(target: Option<TargetBinding>, background: bool) -> Result<Backends, String> {
    Ok(Backends {
        capture: Box::new(capture::WinCapture::new(target)?),
        ax: Box::new(ax::WinAx::new(background)?),
        input: Box::new(input::WinInput::new(target)),
        probe: Box::new(probe::WinProbe),
    })
}
