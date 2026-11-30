use anyhow::{ensure, Context, Result};

const BYTES_PER_SECOND: usize = 16_000 * 2;
const MAX_SESSION: usize = 55 * BYTES_PER_SECOND;

// The first 16 bytes of a PCM fmt chunk. Extra format bytes are optional.
const PCM_FORMAT: [u8; 16] = [
    1, 0, 1, 0, // linear PCM, mono
    0x80, 0x3e, 0, 0, // 16,000 samples per second
    0, 0x7d, 0, 0, // 32,000 bytes per second
    2, 0, 16, 0, // 2 bytes per frame, 16 bits per sample
];

pub(super) fn pcm(wav: &[u8]) -> Result<&[u8]> {
    ensure!(
        wav.len() >= 12 && &wav[..4] == b"RIFF" && &wav[8..12] == b"WAVE",
        "无效的 RIFF/WAVE 音频"
    );
    let size = u32::from_le_bytes(wav[4..8].try_into()?) as usize;
    let riff = wav[8..].get(..size).context("WAV 的 RIFF 数据不完整")?;
    let mut chunks = riff.get(4..).context("无效的 WAV 容器长度")?;
    let mut has_format = false;
    let mut audio = None;
    while !chunks.is_empty() {
        let header = chunks.get(..8).context("WAV 数据块头不完整")?;
        let size = u32::from_le_bytes(header[4..8].try_into()?) as usize;
        let payload = &chunks[8..];
        let data = payload.get(..size).context("WAV 数据块不完整")?;
        match &header[..4] {
            b"fmt " => {
                ensure!(
                    !has_format && data.starts_with(&PCM_FORMAT),
                    "讯飞听写需要 16 kHz、16 位、单声道的 PCM WAV"
                );
                has_format = true;
            }
            b"data" => {
                ensure!(audio.is_none(), "WAV 含多个音频数据块");
                ensure!(
                    !data.is_empty() && data.len().is_multiple_of(2),
                    "WAV 缺少完整的 PCM 采样"
                );
                audio = Some(data);
            }
            _ => {}
        }
        // Odd-sized RIFF chunks have one pad byte outside their declared length.
        chunks = payload[size..]
            .get(size % 2..)
            .context("WAV 数据块缺少填充字节")?;
    }
    ensure!(has_format, "WAV 缺少格式块");
    audio.context("WAV 缺少音频数据块")
}

pub(super) fn segments(pcm: &[u8]) -> impl Iterator<Item = &[u8]> {
    split_long_pauses(pcm)
        .into_iter()
        .flat_map(|mut remaining| {
            std::iter::from_fn(move || {
                if remaining.is_empty() {
                    return None;
                }
                let end = if remaining.len() > MAX_SESSION {
                    quiet_boundary(remaining)
                } else {
                    remaining.len()
                };
                let (head, tail) = remaining.split_at(end);
                remaining = tail;
                Some(head)
            })
        })
}

fn split_long_pauses(pcm: &[u8]) -> Vec<&[u8]> {
    // The endpoint can finish after 10 s of silence. Split only when every
    // sample in 8 s stays at or below -72 dBFS, with 200 ms around each edge.
    const PAUSE: usize = 8 * BYTES_PER_SECOND;
    const PAD: usize = BYTES_PER_SECOND / 5;
    const WINDOW: usize = BYTES_PER_SECOND / 50;
    let mut spans = Vec::new();
    let mut start = 0;
    let mut last_sound_end = 0;
    for (index, window) in pcm.chunks(WINDOW).enumerate() {
        let (samples, _) = window.as_chunks::<2>();
        if samples.iter().all(|pair| magnitude(pair) <= 8) {
            continue;
        }
        let offset = index * WINDOW;
        if offset - last_sound_end >= PAUSE {
            if last_sound_end > start {
                spans.push(&pcm[start..last_sound_end + PAD]);
            }
            start = offset - PAD;
        }
        last_sound_end = offset + window.len();
    }
    if pcm.len() - last_sound_end >= PAUSE {
        if last_sound_end > start {
            spans.push(&pcm[start..last_sound_end + PAD]);
        }
    } else if start < pcm.len() {
        spans.push(&pcm[start..]);
    }
    spans
}

fn quiet_boundary(pcm: &[u8]) -> usize {
    // Search the last 5 s for a low-energy 100 ms window. Preserve the
    // minimum number of sessions and leave at least 1 s for the next session.
    const HALF_WINDOW: usize = BYTES_PER_SECOND / 20;
    let minimum_for_session_count = (pcm.len() - 1) % MAX_SESSION + 1;
    let earliest = (MAX_SESSION - 5 * BYTES_PER_SECOND).max(minimum_for_session_count);
    let latest = MAX_SESSION.min(pcm.len() - BYTES_PER_SECOND);
    (earliest..=latest)
        .rev()
        .step_by(HALF_WINDOW)
        .min_by_key(|&cut| {
            let (samples, _) = pcm[cut - HALF_WINDOW..cut + HALF_WINDOW].as_chunks::<2>();
            samples
                .iter()
                .map(|pair| u64::from(magnitude(pair)))
                .sum::<u64>()
        })
        .unwrap_or(latest)
}

fn magnitude(pair: &[u8; 2]) -> u16 {
    i16::from_le_bytes(*pair).unsigned_abs()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = b"RIFF\0\0\0\0WAVE".to_vec();
        for (name, data) in chunks {
            out.extend_from_slice(*name);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
            if data.len() % 2 == 1 {
                out.push(0);
            }
        }
        let size = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&size.to_le_bytes());
        out
    }

    #[test]
    fn extracts_pcm_with_odd_padded_metadata_and_extended_format() {
        let mut format = PCM_FORMAT.to_vec();
        format.extend_from_slice(&[0, 0]);
        let samples = [0xfe, 0xff, 1, 0];
        let recording = wav(&[
            (b"JUNK", &[1]),
            (b"fmt ", &format),
            (b"data", &samples),
            (b"LIST", &[2, 3]),
        ]);
        assert_eq!(pcm(&recording).unwrap(), samples);
    }

    #[test]
    fn accepts_the_wav_written_by_the_microphone_recorder() {
        let recording = crate::audio::fixture_wav();
        let data = pcm(&recording).unwrap();
        assert_eq!(data, &recording[44..]);
        assert_eq!(segments(data).collect::<Vec<_>>(), [data]);
    }

    #[test]
    fn rejects_missing_truncated_or_incompatible_audio() {
        let mut format = PCM_FORMAT;
        for offset in [0, 2, 4, 8, 12, 14] {
            format[offset] ^= 1;
            assert!(pcm(&wav(&[(b"fmt ", &format), (b"data", &[1, 0])])).is_err());
            format[offset] ^= 1;
        }
        assert!(pcm(&wav(&[(b"data", &[1, 0])])).is_err());
        assert!(pcm(&wav(&[(b"fmt ", &format)])).is_err());
        assert!(pcm(&wav(&[(b"fmt ", &format), (b"data", &[1])])).is_err());
        let mut recording = wav(&[(b"fmt ", &format), (b"data", &[1, 0])]);
        for end in 0..recording.len() {
            assert!(pcm(&recording[..end]).is_err());
        }
        recording[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(pcm(&recording).is_err());
    }

    fn sound(seconds: usize, sample: i16) -> Vec<u8> {
        sample
            .to_le_bytes()
            .repeat(seconds * (BYTES_PER_SECOND / 2))
    }

    #[test]
    fn splits_at_a_quiet_boundary_and_preserves_all_samples() {
        let mut samples = sound(64, i16::MIN);
        samples[52 * BYTES_PER_SECOND..53 * BYTES_PER_SECOND].fill(0);
        let parts: Vec<_> = segments(&samples).collect();
        assert_eq!(parts.len(), 2);
        assert!((52 * BYTES_PER_SECOND..53 * BYTES_PER_SECOND).contains(&parts[0].len()));
        assert_eq!(parts.concat(), samples);
    }

    #[test]
    fn quiet_cut_near_duration_limit_does_not_add_an_extra_request() {
        let mut samples = sound(109, 30);
        samples[51 * BYTES_PER_SECOND..52 * BYTES_PER_SECOND].fill(0);
        let parts: Vec<_> = segments(&samples).collect();
        assert_eq!(parts.len(), 2);
        assert!(parts
            .iter()
            .all(|part| part.len() <= MAX_SESSION && part.len().is_multiple_of(2)));
        assert_eq!(parts.concat(), samples);
    }

    #[test]
    fn prolonged_pauses_preserve_both_speech_edges_and_skip_silence_only_sessions() {
        let pause = sound(12, -8);
        let first = sound(1, -9);
        let last = sound(2, 9);
        let samples = [pause.as_slice(), &first, &pause, &last, &pause].concat();
        let parts: Vec<_> = segments(&samples).collect();
        let pad = BYTES_PER_SECOND / 5;
        assert_eq!(parts.len(), 2);
        assert_eq!(&parts[0][pad..parts[0].len() - pad], first);
        assert_eq!(&parts[1][pad..parts[1].len() - pad], last);
        assert!(segments(&pause).next().is_none());
        let short = sound(7, -8);
        assert_eq!(segments(&short).collect::<Vec<_>>(), [&short[..]]);
    }
}
