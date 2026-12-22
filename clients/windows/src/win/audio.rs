//! The microphone and the speaker through WASAPI, shared mode, with
//! Windows' own format conversion (AUTOCONVERTPCM): Freefall asks for what
//! the brain speaks, PCM16 24 kHz mono, whatever the device runs at. Each
//! stream lives on a thread of its own (COM, multithreaded apartment) and
//! stops when its handle is dropped.
//!
//! The microphone opens only after the user's consent (the runner calls
//! [`open_mic`] then), and Windows shows its microphone-in-use icon while
//! it is open.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freefall_client_core::voice::{AudioSink, AudioSource, Chunk, RATE, Sound};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};

use super::awake::Awake;
use super::probe;

/// 100 ns units: the shared buffer Windows keeps for us.
const BUFFER_HNS: i64 = 2_000_000; // 200 ms
/// How often the threads move audio.
const TICK: Duration = Duration::from_millis(10);
/// How long a stream may take to start.
const START_WAIT: Duration = Duration::from_secs(5);
/// How long after a device failed the next one is opened.
const REOPEN_WAIT: Duration = Duration::from_millis(500);
/// How long Live waits for a microphone after its own is gone.
const MIC_BACK: Duration = Duration::from_secs(5);

const LOCKED: &str = "the PC was locked, so Freefall turned the microphone off. Unlock it, then start again.";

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
    } else if e.code().0 as u32 == 0x8889_000A {
        // AUDCLNT_E_DEVICE_IN_USE: opened in exclusive mode by another program.
        " Another program is using it alone: close that program, then try again."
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
/// samples captured since the last one. A device that fails while open gives
/// what it still captured, then its error on every call.
///
/// With `back` (Live) the next default microphone takes over first: a headset
/// that is unplugged or runs out of battery does not end the conversation. A
/// talk is one request, and one with words missing must not be sent.
pub fn open_mic(back: bool) -> Result<AudioSource, String> {
    if probe::locked() {
        return Err(LOCKED.into());
    }
    let captured: Arc<Mutex<Vec<i16>>> = Arc::default();
    let failed: Arc<Mutex<Option<String>>> = Arc::default();
    let stop = Arc::new(AtomicBool::new(false));
    let (ready, started) = channel::<Result<(), String>>();
    {
        let (captured, failed, stop) = (captured.clone(), failed.clone(), stop.clone());
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let run = |on: &Cell<bool>| -> Result<(), String> {
                let client = client(eCapture, "microphone")?;
                let capture: IAudioCaptureClient = client.GetService().map_err(|e| explain("microphone", e))?;
                if stop.load(Ordering::SeqCst) {
                    return Ok(()); // the opener gave up waiting: never start the microphone
                }
                client.Start().map_err(|e| explain("microphone", e))?;
                on.set(true);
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
            let limit = if back { MIC_BACK } else { Duration::ZERO };
            if let Err(e) = keep_on(run, &stop, REOPEN_WAIT, limit) {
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
    let awake = Awake::screen();
    Ok(Box::new(move || {
        let _keep = (&guard, &awake); // both run as long as the source lives
        read(&captured, &failed, probe::locked())
    }))
}

/// One read of the microphone. On a locked PC it is an error, which ends the
/// talk or Live and closes the microphone: nobody sits there to stop it.
fn read(captured: &Mutex<Vec<i16>>, failed: &Mutex<Option<String>>, locked: bool) -> Result<Chunk, String> {
    if locked {
        return Err(LOCKED.into());
    }
    // The error first: the thread captures nothing after it.
    let error = failed.lock().unwrap().clone();
    let samples = std::mem::take(&mut *captured.lock().unwrap());
    match error {
        Some(e) if samples.is_empty() => Err(e),
        _ => Ok(Chunk { samples, done: false }),
    }
}

/// Runs `stream` until it ends. Once it was on (it sets the flag), a failure
/// opens it again after `pause`: headphones that are unplugged or lose their
/// connection leave the sound on the next default device. When none stays on
/// within `limit`, the last error is returned, as it is for a stream that
/// never started. One that starts and fails at once is not back.
fn keep_on(
    stream: impl Fn(&Cell<bool>) -> Result<(), String>,
    stop: &AtomicBool,
    pause: Duration,
    limit: Duration,
) -> Result<(), String> {
    let on = Cell::new(false);
    let mut lost = None;
    loop {
        let began = Instant::now();
        let ended = stream(&on);
        if on.replace(false) && (lost.is_none() || began.elapsed() >= limit) {
            lost = Some(Instant::now());
        }
        let gone = lost.is_none_or(|t| t.elapsed() >= limit);
        if ended.is_ok() || gone || stop.load(Ordering::SeqCst) {
            return ended;
        }
        std::thread::sleep(pause);
    }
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
            let run = |on: &Cell<bool>| -> Result<(), String> {
                let client = client(eRender, "speaker")?;
                let render: IAudioRenderClient = client.GetService().map_err(|e| explain("speaker", e))?;
                let size = client.GetBufferSize().map_err(|e| explain("speaker", e))?;
                if stop.load(Ordering::SeqCst) {
                    return Ok(()); // the opener gave up waiting: never start playback
                }
                client.Start().map_err(|e| explain("speaker", e))?;
                on.set(true);
                queue.lock().unwrap().clear(); // said while no device was there: too late now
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
            if let Err(e) = keep_on(run, &stop, REOPEN_WAIT, Duration::MAX) {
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
    fn a_microphone_that_fails_while_open_never_reads_as_the_end_of_the_talk() {
        let captured = Mutex::new(vec![1, 2]);
        let failed = Mutex::new(None);
        let part = |samples: &[i16]| {
            Ok(Chunk {
                samples: samples.to_vec(),
                done: false,
            })
        };
        assert_eq!(read(&captured, &failed, false), part(&[1, 2]));
        // It fails with samples not read yet: they come first, then the error, and it stays.
        captured.lock().unwrap().extend([3, 4]);
        *failed.lock().unwrap() = Some("gone".into());
        assert_eq!(read(&captured, &failed, false), part(&[3, 4]));
        assert_eq!(read(&captured, &failed, false), Err("gone".into()));
        assert_eq!(read(&captured, &failed, false), Err("gone".into()));
    }

    #[test]
    fn a_locked_pc_ends_the_talk_and_hands_over_nothing_more() {
        let (captured, failed) = (Mutex::new(vec![1, 2]), Mutex::new(None));
        assert_eq!(read(&captured, &failed, true), Err(LOCKED.into()));
        assert!(read(&captured, &failed, false).is_ok(), "an unlocked PC goes on");
    }

    #[test]
    fn a_device_windows_refuses_is_explained_in_words() {
        let say = |code: u32| {
            let e = windows::core::Error::from_hresult(windows::core::HRESULT(code as i32));
            explain("microphone", e)
        };
        assert!(say(0x8889_000A).ends_with("close that program, then try again."));
        assert!(say(0x8889_0004).contains("No device"));
        assert!(say(0x8007_0005).contains("Let desktop apps access your microphone"));
        assert!(say(0x8000_4005).starts_with("microphone: "), "any other error is named");
    }

    #[test]
    fn a_speaker_that_fails_once_it_was_on_is_opened_again() {
        let stop = AtomicBool::new(false);
        let opened = Cell::new(0);
        // On, unplugged, no device yet, then the next one until the end.
        let run = |on: &Cell<bool>| {
            opened.set(opened.get() + 1);
            match opened.get() {
                1 => {
                    on.set(true);
                    Err("unplugged".to_string())
                }
                2 => Err("no device".to_string()),
                _ => Ok(()),
            }
        };
        let forever = Duration::MAX;
        assert_eq!(keep_on(run, &stop, Duration::ZERO, forever), Ok(()));
        assert_eq!(opened.get(), 3);
        // The run is over: it is not opened again.
        opened.set(0);
        stop.store(true, Ordering::SeqCst);
        let ended = keep_on(run, &stop, Duration::ZERO, forever);
        assert_eq!(ended, Err("unplugged".to_string()));
        assert_eq!(opened.get(), 1);
    }

    #[test]
    fn a_microphone_that_does_not_come_back_says_so() {
        let opened = Cell::new(0);
        let run = |on: &Cell<bool>| {
            opened.set(opened.get() + 1);
            on.set(opened.get() == 1);
            Err(if on.get() { "unplugged" } else { "no device" }.to_string())
        };
        let (go, pause) = (AtomicBool::new(false), Duration::from_millis(5));
        // Live: it is looked for until the limit, then the last error is the answer.
        let ended = keep_on(run, &go, pause, Duration::from_millis(100));
        assert_eq!(ended, Err("no device".to_string()));
        assert!(opened.get() > 2);
        // One that starts and fails at once, for ever, is not back either.
        let flaps = |on: &Cell<bool>| {
            on.set(true);
            Err("broken".to_string())
        };
        let ended = keep_on(flaps, &go, pause, Duration::from_millis(100));
        assert_eq!(ended, Err("broken".to_string()));
        // A talk: one with words missing is not sent, so nothing is opened again.
        opened.set(0);
        assert_eq!(keep_on(run, &go, pause, Duration::ZERO), Err("unplugged".to_string()));
        assert_eq!(opened.get(), 1);
    }

    #[test]
    fn a_speaker_that_never_starts_says_why_at_once() {
        let opened = Cell::new(0);
        let run = |_: &Cell<bool>| {
            opened.set(opened.get() + 1);
            Err("no device".to_string())
        };
        let ended = keep_on(run, &AtomicBool::new(false), Duration::ZERO, Duration::MAX);
        assert_eq!(ended, Err("no device".to_string()));
        assert_eq!(opened.get(), 1);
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
