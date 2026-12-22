//! A yes or no in a box of its own, above other windows. The run may have no
//! terminal to ask in: the tray starts it without one.

use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, IDOK, MB_DEFBUTTON2, MB_ICONQUESTION, MB_OKCANCEL, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW,
    PostMessageW, WM_CLOSE,
};
use windows::core::{BOOL, HSTRING, w};

use crate::open_app::Start;

/// True only for OK. The box opens on Cancel and its buttons have no letter
/// keys, so typing or Enter meant for another window says no. It closes when
/// `go` is called off.
pub fn ask(question: &str, go: &Start) -> bool {
    let (tx, answer) = channel();
    let (tell, thread) = channel();
    let question = HSTRING::from(question);
    std::thread::spawn(move || {
        // SAFETY: strings that outlive the call; the box has no owner.
        let button = unsafe {
            let _ = tell.send(GetCurrentThreadId());
            let style = MB_OKCANCEL | MB_DEFBUTTON2 | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND;
            MessageBoxW(None, &question, w!("Freefall"), style)
        };
        let _ = tx.send(button == IDOK);
    });
    let Ok(thread) = thread.recv() else { return false };
    loop {
        match answer.recv_timeout(Duration::from_millis(50)) {
            Ok(yes) => return yes && !go.is_off(),
            Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) if go.is_off() => close(thread),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Close the box of `thread`, as its X does: that is a no.
fn close(thread: u32) {
    unsafe extern "system" fn each(hwnd: HWND, _: LPARAM) -> BOOL {
        // SAFETY: a message to a window of this process.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        true.into()
    }
    // SAFETY: the callback above keeps nothing.
    let _ = unsafe { EnumThreadWindows(thread, Some(each), LPARAM(0)) };
}
