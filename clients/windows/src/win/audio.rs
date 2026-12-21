//! The microphone and the speaker through WASAPI, shared mode, with
//! Windows' own format conversion (AUTOCONVERTPCM): Freefall asks for what
//! the brain speaks, PCM16 24 kHz mono, whatever the device runs at. Each
//! stream lives on a thread of its own (COM, multithreaded apartment) and
//! stops when its handle is dropped.
//!
//! The microphone opens only after the user's consent (the runner calls
//! [`open_mic`] then), and Windows shows its microphone-in-use icon while
//! it is open.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use freefall_client_core::voice::{AudioSink, AudioSource, Chunk, RATE, Sound};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};

/// 100 ns units: the shared buffer Windows keeps for us.
const BUFFER_HNS: i64 = 2_000_000; // 200 ms
/// How often the threads move audio.
const TICK: Duration = Duration::from_millis(10);
/// How long a stream may take to start.
const START_WAIT: Duration = Duration::from_secs(5);

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

/// What to tell the user when Windows refuses the device.
fn explain(what: &str, e: windows::core::Error) -> String {
    let hint = if e.code().0 as u32 == 0x8007_0005 {
        // E_ACCESSDENIED: Settings > Privacy & security > Microphone.
        " Windows refused access: turn on \"Let desktop apps access your microphone\" in \
         Settings > Privacy & security > Microphone."
    } else if e.code().0 as u32 == 0x8889_0004 || e.code().0 as u32 == 0x8007_0490 {
        // AUDCLNT_E_DEVICE_INVALIDATED or ERROR_NOT_FOUND: no device.
        " No device: plug one in or pick a default one in Settings > System > Sound."
    } else {
        ""
    };
    format!("{what}: {e}.{hint}")
}

/// Activate the default device of `flow` as an initialized shared client.
unsafe fn client(flow: EDataFlow, what: &str) -> Result<IAudioClient, String> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| explain(what, e))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(flow, eConsole)
            .map_err(|e| explain(what, e))?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| explain(what, e))?;
        let fmt = format();
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER_HNS,
                0,
                &fmt,
                None,
            )
            .map_err(|e| explain(what, e))?;
        Ok(client)
    }
}

/// Stops a stream thread when dropped.
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Waits for a stream thread to say it started, and returns the guard that
/// stops it. The guard exists before the wait, so on a timeout it is dropped
/// here: a thread that starts late sees the stop at once, never starts the
/// device (or stops it straight away) and lets go of it and its buffer.
fn wait_started(
    started: Receiver<Result<(), String>>,
    stop: Arc<AtomicBool>,
    wait: Duration,
    late: &str,
) -> Result<Stop, String> {
    let guard = Stop(stop);
    started.recv_timeout(wait).map_err(|_| late.to_string())??;
    Ok(guard)
}

/// The default microphone as an [`AudioSource`]: each call returns the
/// samples captured since the last one. A device that fails while open ends
/// the source (`done`) and the next call returns the error.
pub fn open_mic() -> Result<AudioSource, String> {
    let captured: Arc<Mutex<Vec<i16>>> = Arc::default();
    let failed: Arc<Mutex<Option<String>>> = Arc::default();
    let stop = Arc::new(AtomicBool::new(false));
    let (ready, started) = channel::<Result<(), String>>();
    {
        let (captured, failed, stop) = (captured.clone(), failed.clone(), stop.clone());
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let run = || -> Result<(), String> {
                let client = client(eCapture, "microphone")?;
                let capture: IAudioCaptureClient = client.GetService().map_err(|e| explain("microphone", e))?;
                if stop.load(Ordering::SeqCst) {
                    return Ok(()); // the opener gave up waiting: never start the microphone
                }
                client.Start().map_err(|e| explain("microphone", e))?;
                let _ = ready.send(Ok(()));
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(TICK);
                    loop {
                        let n = capture.GetNextPacketSize().map_err(|e| explain("microphone", e))?;
                        if n == 0 {
                            break;
                        }
                        let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                        capture
                            .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                            .map_err(|e| explain("microphone", e))?;
                        let mut out = captured.lock().unwrap();
                        if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                            out.extend(std::iter::repeat_n(0i16, frames as usize));
                        } else {
                            out.extend_from_slice(std::slice::from_raw_parts(data as *const i16, frames as usize));
                        }
                        drop(out);
                        capture.ReleaseBuffer(frames).map_err(|e| explain("microphone", e))?;
                    }
                }
                let _ = client.Stop();
                Ok(())
            };
            if let Err(e) = run() {
                // Before start: the opener reports it. After: the source does.
                *failed.lock().unwrap() = Some(e.clone());
                let _ = ready.send(Err(e));
            }
            CoUninitialize();
        });
    }
    let guard = wait_started(
        started,
        stop,
        START_WAIT,
        "microphone: Windows did not start the capture within 5 s",
    )?;
    Ok(Box::new(move || {
        let _keep = &guard; // the capture runs as long as the source lives
        let samples = std::mem::take(&mut *captured.lock().unwrap());
        if let Some(e) = failed.lock().unwrap().take() {
            if samples.is_empty() {
                return Err(e);
            }
            return Ok(Chunk { samples, done: true });
        }
        Ok(Chunk { samples, done: false })
    }))
}

/// The default speaker as an [`AudioSink`] for the Live model's voice
/// (PCM16 24 kHz mono bytes), played as it arrives. On [`Sound::Hush`] only
/// the 200 ms Windows already holds still plays.
pub fn open_speaker() -> Result<AudioSink, String> {
    let queue: Arc<Mutex<VecDeque<i16>>> = Arc::default();
    let stop = Arc::new(AtomicBool::new(false));
    let (ready, started) = channel::<Result<(), String>>();
    {
        let (queue, stop) = (queue.clone(), stop.clone());
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let run = || -> Result<(), String> {
                let client = client(eRender, "speaker")?;
                let render: IAudioRenderClient = client.GetService().map_err(|e| explain("speaker", e))?;
                let size = client.GetBufferSize().map_err(|e| explain("speaker", e))?;
                if stop.load(Ordering::SeqCst) {
                    return Ok(()); // the opener gave up waiting: never start playback
                }
                client.Start().map_err(|e| explain("speaker", e))?;
                let _ = ready.send(Ok(()));
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(TICK);
                    let padding = client.GetCurrentPadding().map_err(|e| explain("speaker", e))?;
                    let free = size.saturating_sub(padding);
                    if free == 0 {
                        continue;
                    }
                    let mut q = queue.lock().unwrap();
                    if q.is_empty() {
                        continue; // nothing to say: Windows plays silence by itself
                    }
                    let n = free.min(q.len() as u32);
                    let data = render.GetBuffer(n).map_err(|e| explain("speaker", e))?;
                    let out = std::slice::from_raw_parts_mut(data as *mut i16, n as usize);
                    for s in out.iter_mut() {
                        *s = q.pop_front().unwrap_or(0);
                    }
                    drop(q);
                    render.ReleaseBuffer(n, 0).map_err(|e| explain("speaker", e))?;
                }
                let _ = client.Stop();
                Ok(())
            };
            if let Err(e) = run() {
                let _ = ready.send(Err(e));
            }
            CoUninitialize();
        });
    }
    let guard = wait_started(
        started,
        stop,
        START_WAIT,
        "speaker: Windows did not start playback within 5 s",
    )?;
    Ok(Box::new(move |sound: Sound<'_>| {
        let _keep = &guard;
        put(&mut queue.lock().unwrap(), sound);
    }))
}

/// What the speaker thread plays next.
fn put(queue: &mut VecDeque<i16>, sound: Sound<'_>) {
    match sound {
        Sound::Play(pcm) => queue.extend(pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]))),
        Sound::Hush => queue.clear(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stream thread that says it started after `after`, then reports
    /// whether it saw the stop by then.
    fn stream(
        after: Duration,
    ) -> (
        Receiver<Result<(), String>>,
        Arc<AtomicBool>,
        std::thread::JoinHandle<bool>,
    ) {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, started) = channel();
        let seen = stop.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(after);
            let _ = ready.send(Ok(()));
            seen.load(Ordering::SeqCst)
        });
        (started, stop, thread)
    }

    #[test]
    fn a_stream_that_starts_after_the_wait_is_stopped_at_once() {
        let (started, stop, thread) = stream(Duration::from_millis(300));
        let err = wait_started(started, stop.clone(), Duration::from_millis(50), "late").err();
        assert_eq!(err.as_deref(), Some("late"));
        assert!(stop.load(Ordering::SeqCst), "the stop is set before the opener returns");
        assert!(thread.join().unwrap(), "the late thread sees the stop when it starts");
    }

    #[test]
    fn hush_drops_the_queued_voice_and_keeps_the_next_reply() {
        let mut queue = VecDeque::new();
        put(&mut queue, Sound::Play(&[1, 0, 2, 0]));
        put(&mut queue, Sound::Play(&[3, 0]));
        assert_eq!(queue, [1, 2, 3]);
        put(&mut queue, Sound::Hush);
        assert!(queue.is_empty());
        put(&mut queue, Sound::Play(&[4, 0]));
        assert_eq!(queue, [4]);
    }

    #[test]
    fn a_stream_that_starts_in_time_runs_until_its_guard_is_dropped() {
        let (started, stop, thread) = stream(Duration::ZERO);
        let guard = wait_started(started, stop.clone(), Duration::from_secs(5), "late").unwrap();
        assert!(!thread.join().unwrap());
        assert!(!stop.load(Ordering::SeqCst));
        drop(guard);
        assert!(stop.load(Ordering::SeqCst));
    }
}
