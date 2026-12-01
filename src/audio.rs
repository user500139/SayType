mod wav;
pub(crate) use wav::pcm as wav_pcm;

use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

const WAV_RATE: u32 = 16_000;
const HEADER_BYTES: usize = 44;
const MAX_WAV_BYTES: usize = 64 * 1024 * 1024;
const DEVICE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Recorder {
    state: Shared,
    // Dropping the sender wakes the worker, which owns and releases the CPAL stream.
    _stop: mpsc::Sender<()>,
}

type Shared = Arc<Mutex<Recording>>;

enum Recording {
    Starting(Instant),
    Active(Capture),
    Failed(String),
    Stopped,
}

impl Recording {
    fn configure(&mut self, rate: u32, channels: u16) -> Result<bool> {
        if !matches!(self, Self::Starting(_)) {
            return Ok(false);
        }
        *self = Self::Active(Capture::new(rate, channels)?);
        Ok(true)
    }

    fn feed<T: Sample>(&mut self, samples: &[T])
    where
        f32: FromSample<T>,
    {
        if let Self::Active(capture) = self {
            if let Err(err) = capture.feed(samples) {
                *self = Self::Failed(err.to_string());
            }
        }
    }

    fn fail(&mut self, err: String) {
        if matches!(self, Self::Starting(_) | Self::Active(_)) {
            *self = Self::Failed(err);
        }
    }
}

fn lock(state: &Shared) -> MutexGuard<'_, Recording> {
    state.lock().unwrap_or_else(|err| err.into_inner())
}

impl Recorder {
    fn pending() -> (Self, DeviceRequest) {
        let state = Arc::new(Mutex::new(Recording::Starting(Instant::now())));
        let (stop, stopped) = mpsc::channel();
        (
            Self {
                state: Arc::clone(&state),
                _stop: stop,
            },
            DeviceRequest { state, stopped },
        )
    }

    pub fn start() -> Result<Self> {
        let (recorder, request) = Self::pending();
        let mut slot = WORKER.lock().unwrap_or_else(|err| err.into_inner());
        if slot.is_none() {
            *slot = Some(DeviceWorker::start()?);
        }
        slot.as_ref()
            .unwrap()
            .queue
            .send(request)
            .map_err(|_| anyhow!("microphone worker unavailable"))?;
        Ok(recorder)
    }

    pub fn has_samples(&self) -> bool {
        matches!(&*lock(&self.state), Recording::Active(capture) if capture.sampled)
    }

    pub fn level(&self) -> f32 {
        match &*lock(&self.state) {
            Recording::Active(capture) => capture.level,
            _ => 0.0,
        }
    }

    pub fn error(&self) -> Option<String> {
        match &*lock(&self.state) {
            Recording::Active(capture) => capture.error(),
            Recording::Failed(reason) => Some(reason.clone()),
            Recording::Starting(start) if start.elapsed() > DEVICE_TIMEOUT => {
                Some("microphone startup timed out".into())
            }
            _ => None,
        }
    }

    pub fn finish(self) -> Result<Vec<u8>> {
        let state = std::mem::replace(&mut *lock(&self.state), Recording::Stopped);
        match state {
            Recording::Active(mut capture) => capture.finish(),
            Recording::Failed(reason) => bail!(reason),
            _ => bail!("recording ended before receiving microphone samples"),
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        *lock(&self.state) = Recording::Stopped;
    }
}

struct DeviceRequest {
    state: Shared,
    stopped: mpsc::Receiver<()>,
}

struct DeviceWorker {
    queue: mpsc::Sender<DeviceRequest>,
    thread: std::thread::JoinHandle<()>,
}

static WORKER: Mutex<Option<DeviceWorker>> = Mutex::new(None);

impl DeviceWorker {
    fn start() -> Result<Self> {
        let (queue, requests) = mpsc::channel::<DeviceRequest>();
        let thread = std::thread::Builder::new()
            .name("saytype-microphone".into())
            .spawn(move || {
                for request in requests {
                    if !matches!(*lock(&request.state), Recording::Starting(_)) {
                        continue;
                    }
                    if let Err(err) = request.run() {
                        lock(&request.state).fail(format!("{err:#}"));
                    }
                }
            })
            .context("start microphone worker")?;
        Ok(Self { queue, thread })
    }
}

/// Call after dropping the current session. Queued, already-released gestures
/// are skipped; the active device is dropped on its own thread before exit.
pub fn shutdown() {
    let mut slot = WORKER.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(DeviceWorker { queue, thread }) = slot.take() {
        drop(queue);
        let _ = thread.join();
    }
}

impl DeviceRequest {
    fn run(&self) -> Result<()> {
        // Some devices take seconds to configure or close. All CPAL operations
        // stay on this worker; key-up can seal the recording at any time.
        let device = cpal::default_host()
            .default_input_device()
            .context("no default microphone")?;
        let supported = device
            .default_input_config()
            .context("microphone configuration")?;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        if !lock(&self.state).configure(config.sample_rate.0, config.channels)? {
            return Ok(());
        }
        let stream = match format {
            SampleFormat::F32 => input_stream::<f32>(&device, &config, &self.state),
            SampleFormat::F64 => input_stream::<f64>(&device, &config, &self.state),
            SampleFormat::I8 => input_stream::<i8>(&device, &config, &self.state),
            SampleFormat::I16 => input_stream::<i16>(&device, &config, &self.state),
            SampleFormat::I32 => input_stream::<i32>(&device, &config, &self.state),
            SampleFormat::I64 => input_stream::<i64>(&device, &config, &self.state),
            SampleFormat::U8 => input_stream::<u8>(&device, &config, &self.state),
            SampleFormat::U16 => input_stream::<u16>(&device, &config, &self.state),
            SampleFormat::U32 => input_stream::<u32>(&device, &config, &self.state),
            SampleFormat::U64 => input_stream::<u64>(&device, &config, &self.state),
            _ => bail!("unsupported microphone sample format: {format:?}"),
        }?;
        if matches!(*lock(&self.state), Recording::Active(_)) {
            stream.play().context("start microphone stream")?;
            let _ = self.stopped.recv();
        }
        Ok(())
    }
}

fn input_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    state: &Shared,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let data_state = Arc::clone(state);
    let error_state = Arc::clone(state);
    device
        .build_input_stream(
            config,
            move |samples: &[T], _| lock(&data_state).feed(samples),
            move |err| lock(&error_state).fail(format!("microphone interrupted: {err}")),
            None,
        )
        .context("open microphone stream")
}

struct Capture {
    input_rate: u32,
    channels: usize,
    // Time until the next output sample in units of 1 / (WAV_RATE * input_rate).
    // Integer phase persists across callbacks, including at fractional rates (44.1 kHz).
    next_sample: u64,
    previous: Option<f64>,
    filters: Vec<LowPass>,
    wav: Vec<u8>,
    sampled: bool,
    level: f32,
    last_data: Instant,
}

impl Capture {
    fn new(input_rate: u32, channels: u16) -> Result<Self> {
        ensure!(input_rate > 0 && channels > 0, "invalid microphone format");
        let mut filters = Vec::new();
        if input_rate > WAV_RATE {
            // Fourth-order Butterworth low pass before downsampling. Limit aliasing
            // above the speech signal's 8 kHz output Nyquist frequency.
            for q in [0.541196100146197, 1.306562964876377] {
                filters.push(LowPass::new(input_rate, f64::from(WAV_RATE) * 0.44, q));
            }
        }
        let mut wav = Vec::with_capacity(HEADER_BYTES + 2 * WAV_RATE as usize);
        wav.resize(HEADER_BYTES, 0);
        Ok(Self {
            input_rate,
            channels: channels.into(),
            next_sample: 0,
            previous: None,
            filters,
            wav,
            sampled: false,
            level: 0.0,
            last_data: Instant::now(),
        })
    }

    fn feed<T: Sample>(&mut self, samples: &[T]) -> Result<()>
    where
        f32: FromSample<T>,
    {
        if samples.is_empty() {
            return Ok(());
        }
        let frames = samples.chunks_exact(self.channels);
        ensure!(
            frames.remainder().is_empty(),
            "microphone returned a partial frame"
        );
        let frame_count = frames.len();
        let mut energy = 0.0;
        for frame in frames {
            let mut mono = 0.0;
            for sample in frame {
                let value = sample.to_sample::<f32>();
                if value.is_finite() {
                    mono += f64::from(value.clamp(-1.0, 1.0));
                }
            }
            mono /= self.channels as f64;
            energy += mono * mono;
            for filter in &mut self.filters {
                mono = filter.process(mono);
            }
            self.resample(mono)?;
        }
        let rms = (energy / frame_count as f64).sqrt();
        // Map -55..0 dBFS onto the visible range. Fast attack and slower decay
        // keep speech onsets visible and avoid flicker between syllables.
        let target = ((20.0 * rms.max(1.0e-8).log10() + 55.0) / 55.0).clamp(0.0, 1.0);
        let smoothing = if target > f64::from(self.level) {
            0.025
        } else {
            0.13
        };
        let seconds = frame_count as f64 / f64::from(self.input_rate);
        self.level +=
            ((target - f64::from(self.level)) * (1.0 - (-seconds / smoothing).exp())) as f32;
        self.sampled = true;
        self.last_data = Instant::now();
        Ok(())
    }

    fn resample(&mut self, current: f64) -> Result<()> {
        if let Some(prev) = self.previous.replace(current) {
            while self.next_sample < u64::from(WAV_RATE) {
                ensure!(
                    self.wav.len() + 2 <= MAX_WAV_BYTES,
                    "recording exceeds the 64 MiB WAV limit"
                );
                let fraction = self.next_sample as f64 / f64::from(WAV_RATE);
                let value = prev + (current - prev) * fraction;
                let pcm = (value.clamp(-1.0, 1.0) * 32768.0).round() as i16;
                self.wav.extend_from_slice(&pcm.to_le_bytes());
                self.next_sample += u64::from(self.input_rate);
            }
            self.next_sample -= u64::from(WAV_RATE);
        }
        Ok(())
    }

    fn error(&self) -> Option<String> {
        (self.last_data.elapsed() > DEVICE_TIMEOUT).then(|| {
            "no microphone data for 10 seconds; check input device and permission".to_string()
        })
    }

    fn finish(&mut self) -> Result<Vec<u8>> {
        if let Some(reason) = self.error() {
            return Err(anyhow!(reason));
        }
        let last = self.previous.context("no microphone samples received")?;
        self.resample(last)?;
        let bytes = (self.wav.len() - HEADER_BYTES) as u32;
        let header = &mut self.wav[..HEADER_BYTES];
        header[0..4].copy_from_slice(b"RIFF");
        header[4..8].copy_from_slice(&(36 + bytes).to_le_bytes());
        header[8..16].copy_from_slice(b"WAVEfmt ");
        header[16..20].copy_from_slice(&16u32.to_le_bytes());
        header[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
        header[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
        header[24..28].copy_from_slice(&WAV_RATE.to_le_bytes());
        header[28..32].copy_from_slice(&(WAV_RATE * 2).to_le_bytes());
        header[32..34].copy_from_slice(&2u16.to_le_bytes());
        header[34..36].copy_from_slice(&16u16.to_le_bytes());
        header[36..40].copy_from_slice(b"data");
        header[40..44].copy_from_slice(&bytes.to_le_bytes());
        Ok(std::mem::take(&mut self.wav))
    }
}

// Direct form II transposed biquad, with coefficients fixed for the device rate.
struct LowPass {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl LowPass {
    fn new(rate: u32, cutoff: f64, q: f64) -> Self {
        let omega = std::f64::consts::TAU * cutoff / f64::from(rate);
        let alpha = omega.sin() / (2.0 * q);
        let cos = omega.cos();
        let b0 = (1.0 - cos) / (2.0 * (1.0 + alpha));
        Self {
            b0,
            b1: 2.0 * b0,
            b2: b0,
            a1: -2.0 * cos / (1.0 + alpha),
            a2: (1.0 - alpha) / (1.0 + alpha),
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, input: f64) -> f64 {
        let out = self.b0 * input + self.z1;
        self.z1 = self.b1 * input - self.a1 * out + self.z2;
        self.z2 = self.b2 * input - self.a2 * out;
        out
    }
}

#[cfg(test)]
pub(crate) fn fixture_wav() -> Vec<u8> {
    // Exercise the same stereo downmix, resampler and WAV encoder as a device callback.
    let mut captured = Capture::new(48_000, 2).unwrap();
    captured.feed(&[1024i16, -256].repeat(480)).unwrap();
    captured.finish().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
