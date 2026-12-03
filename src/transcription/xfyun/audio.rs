const BYTES_PER_SECOND: usize = 16_000 * 2;
const MAX_SESSION: usize = 55 * BYTES_PER_SECOND;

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

    #[test]
    fn accepts_the_wav_written_by_the_microphone_recorder() {
        let recording = crate::audio::fixture_wav();
        let data = crate::audio::wav_pcm(&recording).unwrap();
        assert_eq!(data, &recording[44..]);
        assert_eq!(segments(data).collect::<Vec<_>>(), [data]);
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
