//! Audio for push to talk and Live: what the brain takes is PCM16, 24 kHz,
//! mono, little endian (`audio_in` media frames); the Live model's voice
//! comes back the same way (`voice_out`). OS-neutral: the microphone and the
//! speaker are the OS crates' (WASAPI on Windows); a WAV file stands in for
//! the microphone with `--voice-file`.
//!
//! Also the control lines a launcher writes to the client's stdin: an empty
//! line (Enter) ends a push to talk or a Live session, `yes`/`no` answer a
//! confirmation. One reader thread owns stdin for the whole run.

use std::io::BufRead;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

/// The rate the brain transcribes and Live streams at.
pub const RATE: u32 = 24_000;
/// A push to talk that is not sent by now is dropped (the brain's MAX_TALK_S is 120).
pub const MAX_TALK: Duration = Duration::from_secs(110);

/// Samples captured since the last read, and whether the source has ended (a
/// file played out). A microphone that fails is an error, never an end: what
/// was said is cut off.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Chunk {
    pub samples: Vec<i16>,
    pub done: bool,
}

/// A microphone or a file: each call returns what is new, never blocks.
pub type AudioSource = Box<dyn FnMut() -> Result<Chunk, String>>;
/// What the speaker is asked to do with the Live model's voice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sound<'a> {
    /// Play these PCM16 24 kHz mono little-endian bytes after what is queued.
    Play(&'a [u8]),
    /// Drop what is still queued: the user talked over it.
    Hush,
}

/// Plays the Live model's voice. Dropping it stops the sound.
pub type AudioSink = Box<dyn FnMut(Sound<'_>)>;
/// Opens the microphone (after consent, never before).
pub type OpenMic = Box<dyn FnOnce() -> Result<AudioSource, String>>;

/// PCM16 samples as little-endian bytes (the `audio_in` payload).
pub fn pcm_bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// A WAV file (PCM 8/16/24/32-bit or IEEE float 32-bit, any rate, any
/// channels) as 24 kHz mono PCM16.
pub fn wav_to_pcm24k(bytes: &[u8]) -> Result<Vec<i16>, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a WAV file (RIFF/WAVE)".into());
    }
    let (mut fmt, mut data) = (None, None);
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..(at + 8 + size).min(bytes.len())];
        match id {
            b"fmt " => fmt = Some(body),
            b"data" => data = Some(body),
            _ => {}
        }
        at += 8 + size + (size & 1);
    }
    let fmt = fmt.filter(|f| f.len() >= 16).ok_or("WAV without a fmt chunk")?;
    let data = data.ok_or("WAV without a data chunk")?;
    let mut tag = u16::from_le_bytes([fmt[0], fmt[1]]);
    let channels = u16::from_le_bytes([fmt[2], fmt[3]]) as usize;
    let rate = u32::from_le_bytes(fmt[4..8].try_into().unwrap());
    let bits = u16::from_le_bytes([fmt[14], fmt[15]]) as usize;
    if tag == 0xFFFE && fmt.len() >= 26 {
        tag = u16::from_le_bytes([fmt[24], fmt[25]]); // WAVE_FORMAT_EXTENSIBLE: the sub-format
    }
    if channels == 0 || rate == 0 || bits == 0 || bits % 8 != 0 {
        return Err("WAV with a broken format".into());
    }
    let width = bits / 8;
    let frame = width * channels;
    let sample = |b: &[u8]| -> f32 {
        match (tag, bits) {
            (1, 8) => (b[0] as f32 - 128.0) / 128.0,
            (1, 16) => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
            (1, 24) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
            (1, 32) => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
            (3, 32) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            _ => f32::NAN,
        }
    };
    if sample(&[0; 4]).is_nan() {
        return Err(format!("WAV format {tag} with {bits}-bit samples is not supported"));
    }
    let mono: Vec<f32> = data
        .chunks_exact(frame)
        .map(|f| f.chunks_exact(width).map(sample).sum::<f32>() / channels as f32)
        .collect();
    Ok(to_i16(&resample(&mono, rate, RATE)))
}

/// Linear resampling: enough for speech going to a recognizer.
pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let n = (input.len() as u64 * to as u64 / from as u64) as usize;
    let step = from as f64 / to as f64;
    (0..n)
        .map(|i| {
            let pos = i as f64 * step;
            let k = pos as usize;
            let frac = (pos - k as f64) as f32;
            let a = input[k.min(input.len() - 1)];
            let b = input[(k + 1).min(input.len() - 1)];
            a + (b - a) * frac
        })
        .collect()
}

pub fn to_i16(input: &[f32]) -> Vec<i16> {
    input
        .iter()
        .map(|s| (s * 32768.0).round().clamp(-32768.0, 32767.0) as i16)
        .collect()
}

/// Root mean square level, 0.0 to 1.0: says whether a microphone hears anything.
pub fn level(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| (s as f64 / 32768.0).powi(2)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// Plays `samples` out in real time, as a microphone would deliver them, so
/// Live gets audio at its own pace. `now` is the clock (a test drives it).
pub fn paced(samples: Vec<i16>, mut now: impl FnMut() -> Duration + 'static) -> AudioSource {
    let mut sent = 0usize;
    Box::new(move || {
        let due = ((now().as_secs_f64() * RATE as f64) as usize).min(samples.len());
        let chunk = samples[sent.min(due)..due].to_vec();
        sent = sent.max(due);
        Ok(Chunk {
            samples: chunk,
            done: sent >= samples.len(),
        })
    })
}

/// The samples of a WAV file. Read before the run connects, so a file that
/// cannot be used never costs a captured screen.
pub fn read_file(path: &str) -> Result<Vec<i16>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    wav_to_pcm24k(&bytes).map_err(|e| format!("{path}: {e}"))
}

/// A paced source for a file's samples, starting now.
pub fn file_source(samples: Vec<i16>) -> AudioSource {
    let start = Instant::now();
    paced(samples, move || start.elapsed())
}

/// The line that stands for the end of the input: the launcher is gone. It ends
/// Live, and a talk without sending it.
pub const END: &str = "\u{4}";

/// Lines from stdin, read on a thread of their own so a session never blocks
/// on them. The end of the input reads as [`END`] once, then nothing.
pub struct Control {
    lines: Receiver<String>,
}

impl Control {
    pub fn stdin() -> Self {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    return;
                }
            }
            let _ = tx.send(END.into());
        });
        Control { lines: rx }
    }

    /// For tests: lines from a channel.
    pub fn from(lines: Receiver<String>) -> Self {
        Control { lines }
    }

    /// The next line, if one came.
    pub fn try_line(&self) -> Option<String> {
        self.lines.try_recv().ok()
    }

    /// The next line within `timeout`; None when time ran out or input ended for good.
    pub fn line_within(&self, timeout: Duration) -> Option<String> {
        match self.lines.recv_timeout(timeout) {
            Ok(l) => Some(l),
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => None,
        }
    }
}

/// A confirmation answer: only an explicit yes approves.
pub fn approves(line: &str) -> bool {
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes" | "si" | "sí")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn wav(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let mut v = b"RIFF".to_vec();
        v.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        v.extend_from_slice(b"WAVEfmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&tag.to_le_bytes());
        v.extend_from_slice(&channels.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        let align = channels * bits / 8;
        v.extend_from_slice(&(rate * align as u32).to_le_bytes());
        v.extend_from_slice(&align.to_le_bytes());
        v.extend_from_slice(&bits.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v.extend_from_slice(data);
        v
    }

    #[test]
    fn a_24k_mono_wav_passes_through() {
        let pcm = pcm_bytes(&[0, 1000, -1000, 32767]);
        assert_eq!(
            wav_to_pcm24k(&wav(1, 1, 24_000, 16, &pcm)).unwrap(),
            [0, 1000, -1000, 32767]
        );
    }

    #[test]
    fn stereo_48k_becomes_mono_24k() {
        // Left and right differ; 4 frames at 48 kHz are 2 samples at 24 kHz.
        let frames: Vec<i16> = vec![1000, 3000, 1000, 3000, 1000, 3000, 1000, 3000];
        let out = wav_to_pcm24k(&wav(1, 2, 48_000, 16, &pcm_bytes(&frames))).unwrap();
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|&s| (s - 2000).abs() <= 1), "{out:?}");
    }

    #[test]
    fn float_and_bad_wavs() {
        let f: Vec<u8> = [0.5f32, -0.5].iter().flat_map(|s| s.to_le_bytes()).collect();
        assert_eq!(wav_to_pcm24k(&wav(3, 1, 24_000, 32, &f)).unwrap(), [16384, -16384]);
        assert!(wav_to_pcm24k(b"nope").is_err());
        assert!(
            wav_to_pcm24k(&wav(2, 1, 24_000, 16, &[0, 0]))
                .unwrap_err()
                .contains("not supported")
        );
    }

    #[test]
    fn the_file_source_keeps_real_time() {
        let t = Rc::new(Cell::new(Duration::ZERO));
        let clock = t.clone();
        let mut src = paced(vec![7; 24_000], move || clock.get());
        assert_eq!(
            src().unwrap(),
            Chunk {
                samples: vec![],
                done: false
            }
        );
        t.set(Duration::from_millis(500));
        assert_eq!(src().unwrap().samples.len(), 12_000);
        t.set(Duration::from_secs(2));
        let last = src().unwrap();
        assert_eq!((last.samples.len(), last.done), (12_000, true));
    }

    #[test]
    fn levels_and_answers() {
        assert_eq!(level(&[]), 0.0);
        assert!(level(&[16384, -16384]) > 0.49);
        assert!(approves(" Yes\n") && approves("y"));
        assert!(!approves("") && !approves(END) && !approves("no") && !approves("yess"));
        let (tx, rx) = channel();
        let c = Control::from(rx);
        assert_eq!(c.try_line(), None);
        tx.send("stop".into()).unwrap();
        assert_eq!(c.line_within(Duration::from_millis(50)).as_deref(), Some("stop"));
        drop(tx);
        assert_eq!(c.line_within(Duration::from_millis(50)), None);
    }
}
