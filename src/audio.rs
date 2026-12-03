mod capture;
use capture::Capture;
mod wav;
pub(crate) use wav::pcm as wav_pcm;

use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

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

#[cfg(test)]
pub(crate) fn fixture_wav() -> Vec<u8> {
    // Exercise the same stereo downmix, resampler and WAV encoder as a device callback.
    let mut captured = Capture::new(48_000, 2).unwrap();
    captured.feed(&[1024i16, -256].repeat(480)).unwrap();
    captured.finish().unwrap()
}

#[cfg(test)]
mod tests;
