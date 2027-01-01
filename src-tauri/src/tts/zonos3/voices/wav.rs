//! Strict WAV validation for imported voices.
//!
//! Mirrors the reader of the `zonos3` library
//! (`zonos3-rs/crates/zonos3/src/wav.rs`, contract §11): RIFF/WAVE with a
//! `fmt ` chunk and one `data` chunk, PCM16 or float32, mono or stereo mixed
//! down, 44100 or 16000 Hz — what the speaker encoder consumes without any
//! resampling. Anything else is rejected: the import fails with
//! `zonos3.voice_invalid_wav` instead of producing a resampled guess. The
//! parser is a local stopgap while the native `zonos3` crate is not yet a
//! Cargo dependency (it arrives with task 006); the mixdown arithmetic is
//! kept bit-identical to the library so the stored hash and durations stay
//! stable across the switch.

/// Decoded sample payload of a validated WAV.
#[derive(Debug)]
pub(super) struct WavAudio {
    /// Mono f32 samples after the stereo mixdown.
    pub samples: Vec<f32>,
    /// Source sample rate: 44100 or 16000.
    pub sample_rate: u32,
}

/// Parse RIFF/WAVE bytes under the speaker-encoder rules.
///
/// The error text describes the problem for logs; it never contains a path.
pub(super) fn parse(bytes: &[u8]) -> Result<WavAudio, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".to_string());
    }
    let mut format: Option<(u16, u16, u32, u16)> = None; // (tag, channels, rate, bits)
    let mut data: Option<&[u8]> = None;
    let mut at = 12usize;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32le(bytes, at + 4)? as usize;
        let body = bytes
            .get(at + 8..at + 8 + size)
            .ok_or_else(|| "truncated WAV chunk".to_string())?;
        match id {
            b"fmt " => {
                if size < 16 {
                    return Err("short fmt chunk".to_string());
                }
                format = Some((
                    u16le(body, 0)?,
                    u16le(body, 2)?,
                    u32le(body, 4)?,
                    u16le(body, 14)?,
                ));
            }
            b"data" => data = Some(body),
            _ => {}
        }
        at += 8 + size + (size & 1); // chunks are 2-aligned
    }
    let (tag, channels, sample_rate, bits) = format.ok_or_else(|| "no fmt chunk".to_string())?;
    let data = data.ok_or_else(|| "no data chunk".to_string())?;
    if channels != 1 && channels != 2 {
        return Err(format!("unsupported channel count {channels}"));
    }
    if sample_rate != 44100 && sample_rate != 16000 {
        return Err(format!(
            "unsupported sample rate {sample_rate} (44100 or 16000 without resampling)"
        ));
    }
    let channel_count = usize::from(channels);
    let mut samples = Vec::new();
    match (tag, bits) {
        (1, 16) => {
            if data.len() % (2 * channel_count) != 0 {
                return Err("unaligned 16-bit data".to_string());
            }
            for frame in data.chunks_exact(2 * channel_count) {
                let mut acc = 0.0f32;
                for channel in 0..channel_count {
                    let value = i16::from_le_bytes([frame[2 * channel], frame[2 * channel + 1]]);
                    acc += f32::from(value) / 32768.0;
                }
                samples.push(acc / channel_count as f32);
            }
        }
        (3, 32) => {
            if data.len() % (4 * channel_count) != 0 {
                return Err("unaligned float data".to_string());
            }
            for frame in data.chunks_exact(4 * channel_count) {
                let mut acc = 0.0f32;
                for channel in 0..channel_count {
                    acc += f32::from_le_bytes([
                        frame[4 * channel],
                        frame[4 * channel + 1],
                        frame[4 * channel + 2],
                        frame[4 * channel + 3],
                    ]);
                }
                samples.push(acc / channel_count as f32);
            }
        }
        (1, other) => return Err(format!("unsupported {other}-bit PCM")),
        (3, other) => return Err(format!("unsupported {other}-bit float")),
        (other, _) => return Err(format!("unsupported WAV format tag {other}")),
    }
    if samples.is_empty() {
        return Err("empty audio".to_string());
    }
    Ok(WavAudio {
        samples,
        sample_rate,
    })
}

fn u16le(bytes: &[u8], at: usize) -> Result<u16, String> {
    let chunk = bytes
        .get(at..at + 2)
        .ok_or_else(|| "truncated WAV".to_string())?;
    Ok(u16::from_le_bytes([chunk[0], chunk[1]]))
}

fn u32le(bytes: &[u8], at: usize) -> Result<u32, String> {
    let chunk = bytes
        .get(at..at + 4)
        .ok_or_else(|| "truncated WAV".to_string())?;
    Ok(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
}

/// Build synthetic RIFF/WAVE bytes for tests: a canonical 16-byte `fmt `
/// chunk followed by the raw `data` payload.
#[cfg(test)]
pub(super) fn wav_bytes(
    format_tag: u16,
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    data: &[u8],
) -> Vec<u8> {
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample) / 8;
    let block_align = channels * bits_per_sample / 8;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&format_tag.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&byte_rate.to_le_bytes());
    bytes.extend_from_slice(&block_align.to_le_bytes());
    bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(data);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm16_mono(sample_rate: u32, samples: &[i16]) -> Vec<u8> {
        let mut data = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            data.extend_from_slice(&sample.to_le_bytes());
        }
        wav_bytes(1, sample_rate, 1, 16, &data)
    }

    fn f32_mono(sample_rate: u32, samples: &[f32]) -> Vec<u8> {
        let mut data = Vec::with_capacity(samples.len() * 4);
        for sample in samples {
            data.extend_from_slice(&sample.to_le_bytes());
        }
        wav_bytes(3, sample_rate, 1, 32, &data)
    }

    #[test]
    fn parses_pcm16_and_f32_mono() {
        let pcm = parse(&pcm16_mono(44100, &[0, 16384, -16384, 32767])).unwrap();
        assert_eq!(pcm.sample_rate, 44100);
        assert_eq!(pcm.samples, [0.0, 0.5, -0.5, 32767.0 / 32768.0]);

        let float = parse(&f32_mono(16000, &[-1.0, 0.25, 1.0])).unwrap();
        assert_eq!(float.sample_rate, 16000);
        assert_eq!(float.samples, [-1.0, 0.25, 1.0]);
    }

    #[test]
    fn mixes_stereo_down_like_the_library() {
        let mut data = Vec::new();
        for (left, right) in [(1.0f32, -1.0f32), (0.5, 0.25)] {
            data.extend_from_slice(&left.to_le_bytes());
            data.extend_from_slice(&right.to_le_bytes());
        }
        let stereo = parse(&wav_bytes(3, 44100, 2, 32, &data)).unwrap();
        assert_eq!(stereo.samples, [0.0, 0.375]);
    }

    #[test]
    fn rejects_bad_shapes() {
        let mut header_only = pcm16_mono(44100, &[1, 2, 3]);
        header_only.truncate(10); // shorter than the fixed RIFF prefix
        let cases: Vec<(Vec<u8>, &str)> = vec![
            (b"not a riff wave at all".to_vec(), "not a RIFF/WAVE file"),
            (header_only, "not a RIFF/WAVE file"),
            (pcm16_mono(22050, &[1, 2, 3]), "unsupported sample rate"),
            (
                wav_bytes(1, 44100, 3, 16, &[0; 12]),
                "unsupported channel count",
            ),
            (wav_bytes(1, 44100, 1, 8, &[0; 4]), "unsupported 8-bit PCM"),
            (
                wav_bytes(3, 44100, 1, 16, &[0; 8]),
                "unsupported 16-bit float",
            ),
            (
                wav_bytes(7, 44100, 1, 16, &[0; 8]),
                "unsupported WAV format tag",
            ),
            (pcm16_mono(44100, &[]), "empty audio"),
            (
                wav_bytes(1, 44100, 1, 16, &[0, 0, 0]),
                "unaligned 16-bit data",
            ),
            (wav_bytes(3, 44100, 1, 32, &[0; 6]), "unaligned float data"),
        ];
        for (bytes, expected) in cases {
            let error = parse(&bytes).expect_err("must be rejected");
            assert!(
                error.starts_with(expected),
                "expected {expected:?}, got {error:?}"
            );
        }
    }

    /// A truncated chunk and a missing chunk are distinct branches.
    #[test]
    fn rejects_truncated_and_chunkless_files() {
        let mut full = pcm16_mono(44100, &[1, 2, 3, 4]);
        full.truncate(full.len() - 2); // cut into the data chunk
        assert!(parse(&full).unwrap_err().contains("truncated"));

        // RIFF/WAVE with neither fmt nor data.
        let bare = b"RIFF\x04\x00\x00\x00WAVEjunk".to_vec();
        assert_eq!(parse(&bare).unwrap_err(), "no fmt chunk");
    }
}
