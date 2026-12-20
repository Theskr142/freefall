//! Binary media frames: `[1 byte kind][8 bytes float64 ts][4 bytes uint32 seq][payload]`,
//! header big endian (struct `>BdI`, 13 bytes).

pub const HEADER_BYTES: usize = 13;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MediaKind {
    /// Client -> brain JPEG screen frame.
    ScreenFrame = 1,
    /// Client -> brain PCM16 24 kHz mono audio.
    AudioIn = 2,
    /// Brain -> client PCM16 24 kHz mono agent voice.
    VoiceOut = 3,
}

impl MediaKind {
    pub fn from_byte(b: u8) -> Option<MediaKind> {
        match b {
            1 => Some(MediaKind::ScreenFrame),
            2 => Some(MediaKind::AudioIn),
            3 => Some(MediaKind::VoiceOut),
            _ => None,
        }
    }
}

fn header(kind: MediaKind, ts: f64, seq: u32) -> [u8; HEADER_BYTES] {
    let mut bytes = [0; HEADER_BYTES];
    bytes[0] = kind as u8;
    bytes[1..9].copy_from_slice(&ts.to_be_bytes());
    bytes[9..].copy_from_slice(&seq.to_be_bytes());
    bytes
}

pub fn encode(kind: MediaKind, ts: f64, seq: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_BYTES + payload.len());
    out.extend_from_slice(&header(kind, ts, seq));
    out.extend_from_slice(payload);
    out
}

/// Reuse a buffer sized for the packet. Growing a full buffer could copy it
/// twice, and sending an oversized one would keep the excess while queued.
pub(crate) fn encode_owned(kind: MediaKind, ts: f64, seq: u32, mut payload: Vec<u8>) -> Vec<u8> {
    let len = payload.len();
    if payload.capacity() - len != HEADER_BYTES {
        return encode(kind, ts, seq, &payload);
    }
    payload.resize(len + HEADER_BYTES, 0);
    payload.copy_within(..len, HEADER_BYTES);
    payload[..HEADER_BYTES].copy_from_slice(&header(kind, ts, seq));
    payload
}

pub fn decode(frame: &[u8]) -> Result<(MediaKind, f64, u32, &[u8]), String> {
    if frame.len() < HEADER_BYTES {
        return Err("short media frame".into());
    }
    let kind = MediaKind::from_byte(frame[0]).ok_or("unknown media kind")?;
    let ts = f64::from_be_bytes(frame[1..9].try_into().unwrap());
    let seq = u32::from_be_bytes(frame[9..13].try_into().unwrap());
    if !ts.is_finite() || ts < 0.0 {
        return Err("invalid media timestamp".into());
    }
    let payload = &frame[HEADER_BYTES..];
    if matches!(kind, MediaKind::AudioIn | MediaKind::VoiceOut) && payload.len() % 2 != 0 {
        return Err("invalid PCM16".into());
    }
    Ok((kind, ts, seq, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_frames_reuse_packet_sized_buffers_and_queue_only_the_frame() {
        for len in [0, 1, HEADER_BYTES - 1, HEADER_BYTES, HEADER_BYTES + 1, 65_537] {
            let data: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let expected = encode(MediaKind::ScreenFrame, 0.5, u32::MAX, &data);
            for spare in [0, HEADER_BYTES - 1, HEADER_BYTES, HEADER_BYTES + 1, 8192] {
                let mut payload = Vec::with_capacity(len + spare);
                payload.extend_from_slice(&data);
                let ptr = payload.as_ptr();
                let frame = encode_owned(MediaKind::ScreenFrame, 0.5, u32::MAX, payload);
                assert_eq!(frame, expected);
                assert_eq!(frame.capacity(), expected.capacity());
                if spare == HEADER_BYTES {
                    assert_eq!(frame.as_ptr(), ptr);
                }
            }
        }
    }

    #[test]
    fn round_trip_matches_python_struct_layout() {
        let f = encode(MediaKind::ScreenFrame, 0.5, 17, b"jpeg");
        // struct.pack(">BdI", 1, 0.5, 17) in Python
        assert_eq!(&f[..13], &[1, 0x3f, 0xe0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 17]);
        let (k, ts, seq, p) = decode(&f).unwrap();
        assert_eq!((k, ts, seq, p), (MediaKind::ScreenFrame, 0.5, 17, &b"jpeg"[..]));
        assert!(decode(&f[..5]).is_err());
        assert!(decode(&encode(MediaKind::VoiceOut, f64::NAN, 1, b"")).is_err());
    }

    #[test]
    fn rejects_incomplete_pcm16_samples() {
        for kind in [MediaKind::AudioIn, MediaKind::VoiceOut] {
            for payload in [&[1][..], &[1, 0, 2]] {
                let frame = encode(kind, 0.5, 17, payload);
                assert!(decode(&frame).is_err(), "{kind:?} accepted {payload:?}");
            }
        }
    }

    #[test]
    fn sample_alignment_applies_only_to_the_audio_payload() {
        for kind in [MediaKind::AudioIn, MediaKind::VoiceOut] {
            for payload in [&[][..], &[1, 0], &[1, 0, 255, 127]] {
                let frame = encode(kind, 0.5, 17, payload);
                assert_eq!(decode(&frame).unwrap(), (kind, 0.5, 17, payload));
            }
        }
        let screen = encode(MediaKind::ScreenFrame, 0.5, 17, b"odd");
        assert_eq!(decode(&screen).unwrap().3, b"odd");
    }
}
