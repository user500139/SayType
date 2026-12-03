use super::DEVICE_TIMEOUT;
use anyhow::{anyhow, ensure, Context, Result};
use cpal::{FromSample, Sample};
use std::time::Instant;

pub(super) const WAV_RATE: u32 = 16_000;
pub(super) const HEADER_BYTES: usize = 44;
const MAX_WAV_BYTES: usize = 64 * 1024 * 1024;

pub(super) struct Capture {
    input_rate: u32,
    channels: usize,
    // Time until the next output sample in units of 1 / (WAV_RATE * input_rate).
    // Integer phase persists across callbacks, including at fractional rates (44.1 kHz).
    next_sample: u64,
    previous: Option<f64>,
    filters: Vec<LowPass>,
    wav: Vec<u8>,
    pub(super) sampled: bool,
    pub(super) level: f32,
    last_data: Instant,
}

impl Capture {
    pub(super) fn new(input_rate: u32, channels: u16) -> Result<Self> {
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

    pub(super) fn feed<T: Sample>(&mut self, samples: &[T]) -> Result<()>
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

    pub(super) fn error(&self) -> Option<String> {
        (self.last_data.elapsed() > DEVICE_TIMEOUT).then(|| {
            "no microphone data for 10 seconds; check input device and permission".to_string()
        })
    }

    pub(super) fn finish(&mut self) -> Result<Vec<u8>> {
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
