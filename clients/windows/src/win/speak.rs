//! Windows' own voice (SAPI) reads a question aloud: on this computer, with
//! the voice and the speed the person chose in Windows.

use freefall_client_core::spoken::Reader;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::Media::Speech::{
    ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SPVOICESTATUS, SpVoice,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::core::{HSTRING, PCWSTR};

/// The voice, made at the first line. Used on the thread that made it.
#[derive(Default)]
pub struct Voice(Option<ISpVoice>);

fn explain(e: windows::core::Error) -> String {
    format!("Windows cannot read aloud here: {e}.")
}

impl Reader for Voice {
    fn read(&mut self, text: &str) -> Result<(), String> {
        if self.0.is_none() {
            // SAFETY: the session's thread is in a COM apartment (win::init).
            self.0 = Some(unsafe { CoCreateInstance(&SpVoice, None, CLSCTX_ALL) }.map_err(explain)?);
        }
        let Some(voice) = &self.0 else { return Ok(()) };
        // An app's words in the line are never read as speech markup.
        let flags = (SPF_ASYNC.0 | SPF_IS_NOT_XML.0 | SPF_PURGEBEFORESPEAK.0) as u32;
        // SAFETY: SAPI copies the text before an asynchronous call returns.
        unsafe { voice.Speak(&HSTRING::from(text), flags, None) }.map_err(explain)
    }

    fn reading(&mut self) -> Result<bool, String> {
        let Some(voice) = &self.0 else { return Ok(false) };
        let mut status = SPVOICESTATUS::default();
        // SAFETY: `status` outlives the call; the voice owns the event.
        unsafe {
            voice
                .GetStatus(&mut status, std::ptr::null_mut())
                .and_then(|()| status.hrLastResult.ok())
                .map_err(explain)?;
            Ok(WaitForSingleObject(voice.SpeakCompleteEvent(), 0) != WAIT_OBJECT_0)
        }
    }

    fn hush(&mut self) {
        if let Some(voice) = &self.0 {
            let flags = (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32;
            // SAFETY: no text: only drops what is still to be said.
            let _ = unsafe { voice.Speak(PCWSTR::null(), flags, None) };
        }
    }
}
