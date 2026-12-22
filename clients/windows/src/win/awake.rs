//! Windows sleeps after a few minutes without a key or a mouse move, also
//! while a task works or someone talks to Live. A running task keeps the PC
//! awake, and an open microphone the screen too, as in a call. Neither stops
//! a lock or a sleep the user asks for. `powercfg /requests` shows both.

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Power::{
    POWER_REQUEST_TYPE, PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired,
    PowerSetRequest,
};
use windows::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
use windows::core::{PWSTR, w};

/// Given back when dropped, and by Windows when the process ends.
pub struct Awake(HANDLE, POWER_REQUEST_TYPE);

impl Awake {
    pub fn pc() -> Option<Awake> {
        Awake::hold(PowerRequestSystemRequired)
    }

    pub fn screen() -> Option<Awake> {
        Awake::hold(PowerRequestDisplayRequired)
    }

    /// None when Windows refuses: the task then runs as without it.
    fn hold(kind: POWER_REQUEST_TYPE) -> Option<Awake> {
        let why = REASON_CONTEXT {
            Version: 0, // POWER_REQUEST_CONTEXT_VERSION
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(w!("Freefall is working on a task").0.cast_mut()),
            },
        };
        // SAFETY: Windows copies the reason during the call; the handle is
        // owned by the result from here on.
        unsafe {
            let held = Awake(PowerCreateRequest(&why).ok()?, kind);
            PowerSetRequest(held.0, kind).ok()?;
            Some(held)
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: our own open handle, used no more after this.
        unsafe {
            let _ = PowerClearRequest(self.0, self.1);
            let _ = CloseHandle(self.0);
        }
    }
}
