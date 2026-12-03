use super::capture::{HEADER_BYTES, WAV_RATE};
use super::*;
use anyhow::ensure;

#[test]
#[ignore = "opens the default microphone; run explicitly after checking microphone permission"]
fn default_microphone_smoke() -> Result<()> {
    let recorder = Recorder::start()?;
    let deadline = Instant::now() + DEVICE_TIMEOUT;
    while !recorder.has_samples() {
        if let Some(err) = recorder.error() {
            bail!(err);
        }
        ensure!(
            Instant::now() < deadline,
            "default microphone produced no frames"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
    let wav = recorder.finish()?;
    shutdown();
    ensure!(wav.len() > HEADER_BYTES);
    ensure!(&wav[..4] == b"RIFF" && &wav[8..12] == b"WAVE");
    ensure!(&wav[24..28] == WAV_RATE.to_le_bytes().as_slice());
    ensure!(&wav[40..44] == ((wav.len() - HEADER_BYTES) as u32).to_le_bytes().as_slice());
    Ok(())
}

fn decode(wav: &[u8]) -> Vec<i16> {
    wav[HEADER_BYTES..]
        .chunks(2)
        .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]))
        .collect()
}

#[test]
fn pcm_header_and_native_stereo_folding() {
    let mut audio = Capture::new(WAV_RATE, 2).unwrap();
    audio
        .feed(&[0u16, 32768, 32768, 32768, 65535, 65535])
        .unwrap();
    let wav = audio.finish().unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[4..8], &42u32.to_le_bytes());
    assert_eq!(&wav[8..20], b"WAVEfmt \x10\0\0\0");
    assert_eq!(&wav[20..24], &[1, 0, 1, 0]);
    assert_eq!(&wav[24..28], &16_000u32.to_le_bytes());
    assert_eq!(&wav[28..32], &32_000u32.to_le_bytes());
    assert_eq!(&wav[32..40], b"\x02\0\x10\0data");
    assert_eq!(&wav[40..44], &6u32.to_le_bytes());
    assert_eq!(decode(&wav), [-16384, 0, 32767]);
}

#[test]
fn fractional_rates_preserve_time_and_callback_boundaries() {
    let input: Vec<f32> = (0..44_101).map(|i| (i as f32 * 0.03).sin()).collect();
    let mut full = Capture::new(44_100, 1).unwrap();
    full.feed(&input).unwrap();
    let mut split = Capture::new(44_100, 1).unwrap();
    for chunk in input.chunks(127) {
        split.feed(chunk).unwrap();
    }
    let wav = full.finish().unwrap();
    assert_eq!(wav.len(), HEADER_BYTES + 16_001 * 2);
    assert_eq!(wav, split.finish().unwrap());
}

#[test]
fn interpolates_low_rate_input_including_the_final_frame() {
    let mut audio = Capture::new(8000, 1).unwrap();
    audio.feed(&[-1.0f64, 1.0]).unwrap();
    assert_eq!(decode(&audio.finish().unwrap()), [-32768, 0, 32767, 32767]);
}

#[test]
fn downsampling_attenuates_frequencies_above_nyquist() {
    let amplitude = |hz: f64| {
        let mut audio = Capture::new(48_000, 1).unwrap();
        let tone: Vec<f64> = (0..4800)
            .map(|n| (std::f64::consts::TAU * hz * f64::from(n) / 48_000.0).sin())
            .collect();
        audio.feed(&tone).unwrap();
        let pcm = decode(&audio.finish().unwrap());
        pcm[100..].iter().map(|&s| f64::from(s).abs()).sum::<f64>()
    };
    assert!(amplitude(13_000.0) < amplitude(1_000.0) * 0.1);
}

#[test]
fn recording_level_tracks_loudness_and_decays_during_pauses() {
    let mut audio = Capture::new(WAV_RATE, 1).unwrap();
    audio.feed(&[0.01f32; 1600]).unwrap();
    let quiet = audio.level;
    audio.feed(&[0.75f32; 1600]).unwrap();
    let loud = audio.level;
    audio.feed(&[0f32; 1600]).unwrap();
    assert!(quiet > 0.0 && loud > quiet && loud <= 1.0);
    assert!(audio.level > 0.0 && audio.level < loud);
}

#[test]
fn failed_or_empty_recordings_do_not_emit_partial_wav() {
    let mut audio = Capture::new(48_000, 2).unwrap();
    assert!(audio.finish().is_err());
    assert!(audio.feed(&[0i16]).is_err());
    let (recorder, request) = Recorder::pending();
    lock(&request.state).configure(48_000, 2).unwrap();
    lock(&request.state).feed(&[0i16; 8]);
    lock(&request.state).fail("device lost".into());
    assert_eq!(recorder.finish().unwrap_err().to_string(), "device lost");
}

#[test]
fn release_before_device_start_cancels_and_wakes_worker() {
    let (recorder, request) = Recorder::pending();
    assert!(recorder.finish().is_err());
    assert!(matches!(
        request.stopped.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(!lock(&request.state).configure(WAV_RATE, 1).unwrap());
    lock(&request.state).feed(&[1234i16; 16]);
    assert!(matches!(*lock(&request.state), Recording::Stopped));
}

#[test]
fn late_frames_and_errors_from_previous_hold_cannot_reach_next_recording() {
    let (first, old) = Recorder::pending();
    lock(&old.state).configure(WAV_RATE, 1).unwrap();
    lock(&old.state).feed(&[250i16, -100]);
    assert_eq!(decode(&first.finish().unwrap()), [250, -100]);

    let (next, new_request) = Recorder::pending();
    lock(&new_request.state).configure(WAV_RATE, 1).unwrap();
    lock(&old.state).feed(&[9999i16; 8]);
    lock(&old.state).fail("late disconnect".into());
    assert!(!next.has_samples());
    assert!(next.error().is_none());
    lock(&new_request.state).feed(&[-20i16; 3]);
    assert_eq!(decode(&next.finish().unwrap()), [-20; 3]);
}
