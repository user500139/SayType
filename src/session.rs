use crate::{
    provider::{Output, Provider},
    storage::Storage,
};
use anyhow::Result;
use tokio::{runtime::Runtime, task::JoinHandle};

pub trait Microphone {
    fn has_samples(&self) -> bool;
    fn level(&self) -> f32;
    fn error(&self) -> Option<String>;
    fn finish(self: Box<Self>) -> Result<Vec<u8>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayState {
    Recording,
    Transcribing,
}

pub trait Desktop {
    type Target;
    fn capture(&mut self) -> Result<Self::Target>;
    fn record(&mut self) -> Result<Box<dyn Microphone>>;
    fn show(&mut self, target: Option<&Self::Target>, state: OverlayState);
    fn level(&mut self, level: f32);
    fn hide(&mut self);
    fn insert(&mut self, target: &Self::Target, text: &str) -> Result<()>;
}

enum Phase<T> {
    Ready,
    Recording {
        target: Option<T>,
        mic: Box<dyn Microphone>,
        visible: bool,
    },
    Recognizing {
        target: Option<T>,
        task: JoinHandle<Result<Output>>,
    },
}

pub struct Session<D: Desktop> {
    desktop: D,
    storage: Storage,
    provider: Option<Provider>,
    runtime: Runtime,
    phase: Phase<D::Target>,
    held: bool,
}

impl<D: Desktop> Session<D> {
    pub fn new(desktop: D, storage: Storage, provider: Option<Provider>) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        Ok(Self {
            desktop,
            storage,
            provider,
            runtime,
            phase: Phase::Ready,
            held: false,
        })
    }

    pub fn press(&mut self) {
        if self.held {
            return;
        }
        self.held = true;
        if !matches!(self.phase, Phase::Ready) {
            self.storage.log("忙碌，继续当前听写");
            return;
        }
        // Opening a device can take time. Queue it before asking the foreground
        // application about focus, so both operations start on this key-down.
        let mic = match self.desktop.record() {
            Ok(mic) => mic,
            Err(e) => {
                self.storage.log(&format!("录音启动失败: {e:#}"));
                return;
            }
        };
        let target = self
            .desktop
            .capture()
            .map_err(|e| {
                self.storage.log(&format!("输入焦点不可用: {e:#}"));
            })
            .ok();
        self.phase = Phase::Recording {
            target,
            mic,
            visible: false,
        };
    }

    pub fn release(&mut self) {
        self.held = false;
        if !matches!(self.phase, Phase::Recording { .. }) {
            return;
        }
        let Phase::Recording { target, mic, .. } = std::mem::replace(&mut self.phase, Phase::Ready)
        else {
            unreachable!()
        };
        self.storage.log("录音结束");
        let wav = match mic.finish() {
            Ok(bytes) => bytes,
            Err(e) => {
                self.desktop.hide();
                self.storage.log(&format!("录音失败: {e:#}"));
                return;
            }
        };
        if let Some(provider) = self.provider.clone() {
            self.desktop
                .show(target.as_ref(), OverlayState::Transcribing);
            self.storage.log("开始识别");
            let task = self
                .runtime
                .spawn(async move { provider.transcribe(wav).await });
            self.phase = Phase::Recognizing { target, task };
        } else {
            self.desktop.hide();
            self.storage.log("未配置语音插件，已结束本次录音");
        }
    }

    pub fn tick(&mut self) {
        match &mut self.phase {
            Phase::Ready => return,
            Phase::Recording {
                target,
                mic,
                visible,
            } => {
                if let Some(error) = mic.error() {
                    self.desktop.hide();
                    self.phase = Phase::Ready;
                    self.storage.log(&format!("录音中断: {error}"));
                } else if mic.has_samples() {
                    if !*visible {
                        self.desktop.show(target.as_ref(), OverlayState::Recording);
                        *visible = true;
                        self.storage.log("录音中");
                    }
                    self.desktop.level(mic.level());
                }
                return;
            }
            Phase::Recognizing { task, .. } if !task.is_finished() => return,
            Phase::Recognizing { .. } => {}
        }
        let Phase::Recognizing { target, task } = std::mem::replace(&mut self.phase, Phase::Ready)
        else {
            unreachable!()
        };
        // Every completion path (including empty output and provider failures)
        // ends the busy indicator before attempting to insert the result.
        self.desktop.hide();
        let result = self
            .runtime
            .block_on(task)
            .map_err(anyhow::Error::from)
            .and_then(|r| r);
        match result {
            Ok(output) => {
                if !output.diagnostics.is_empty() {
                    self.storage.log(&format!("插件: {}", output.diagnostics));
                }
                if output.text.is_empty() {
                    self.storage.log("识别完成，结果为空");
                    return;
                }
                self.storage.log("识别完成");
                let inserted = target
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("说话时未确认原输入框"))
                    .and_then(|target| self.desktop.insert(target, &output.text));
                match inserted {
                    Ok(()) => self.storage.log("文字已交给目标控件"),
                    Err(reason) => match self.storage.recover(&output.text) {
                        Ok(path) => self.storage.log(&format!(
                            "未确认写入: {reason:#}；可取回 {}",
                            path.display()
                        )),
                        Err(e) => self
                            .storage
                            .log(&format!("未确认写入: {reason:#}；保存结果失败: {e:#}")),
                    },
                }
            }
            Err(e) => self.storage.log(&format!("识别失败: {e:#}")),
        }
    }
}

impl<D: Desktop> Drop for Session<D> {
    fn drop(&mut self) {
        self.desktop.hide();
        if let Phase::Recognizing { task, .. } = &mut self.phase {
            task.abort();
            let _ = self.runtime.block_on(task);
        }
        self.storage.log("退出");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::tests::{http_fixture, http_fixture_with_gate};
    use std::{
        fs,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        time::{Duration, Instant},
    };

    struct FakeMic(Arc<AtomicBool>);
    impl Microphone for FakeMic {
        fn has_samples(&self) -> bool {
            true
        }
        fn level(&self) -> f32 {
            0.7
        }
        fn error(&self) -> Option<String> {
            self.0
                .load(Ordering::Relaxed)
                .then(|| "device disconnected".into())
        }
        fn finish(self: Box<Self>) -> Result<Vec<u8>> {
            anyhow::ensure!(!self.0.load(Ordering::Relaxed), "device disconnected");
            Ok(crate::audio::fixture_wav())
        }
    }

    #[derive(Default)]
    struct FakeDesktop {
        focused: usize,
        shown: Option<OverlayState>,
        hides: usize,
        starts: usize,
        meter: f32,
        inserted: Vec<String>,
        inserted_targets: Vec<usize>,
        target_unavailable: bool,
        unplugged: Arc<AtomicBool>,
    }
    impl Desktop for FakeDesktop {
        type Target = usize;
        fn capture(&mut self) -> Result<usize> {
            Ok(self.focused)
        }
        fn record(&mut self) -> Result<Box<dyn Microphone>> {
            self.starts += 1;
            Ok(Box::new(FakeMic(Arc::clone(&self.unplugged))))
        }
        fn show(&mut self, _: Option<&usize>, state: OverlayState) {
            self.shown = Some(state);
        }
        fn level(&mut self, level: f32) {
            self.meter = level;
        }
        fn hide(&mut self) {
            self.shown = None;
            self.hides += 1;
        }
        fn insert(&mut self, target: &usize, text: &str) -> Result<()> {
            anyhow::ensure!(!self.target_unavailable, "original target is unavailable");
            self.inserted.push(text.into());
            self.inserted_targets.push(*target);
            Ok(())
        }
    }

    #[test]
    fn hotkey_to_plugin_to_original_target_or_recovery_file() {
        for (switch_focus, target_unavailable) in [(false, false), (true, false), (true, true)] {
            let (respond, gate) = std::sync::mpsc::channel();
            let (addr, worker) = http_fixture_with_gate(200, r#"{"text":"听写内容"}"#, Some(gate));
            let provider = Provider::http(format!("http://{addr}").parse().unwrap(), None).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let mut s = Session::new(
                FakeDesktop::default(),
                Storage::at(dir.path()).unwrap(),
                Some(provider),
            )
            .unwrap();
            s.press();
            s.press();
            s.tick();
            assert_eq!(s.desktop.shown, Some(OverlayState::Recording));
            assert_eq!(s.desktop.meter, 0.7);
            s.release();
            assert_eq!(s.desktop.shown, Some(OverlayState::Transcribing));
            assert_eq!(s.desktop.hides, 0, "switch state without hiding the panel");
            if switch_focus {
                s.desktop.focused = 1;
            }
            s.desktop.target_unavailable = target_unavailable;
            s.press();
            s.release();
            assert_eq!(s.desktop.starts, 1);
            for _ in 0..5 {
                s.tick();
                assert_eq!(s.desktop.shown, Some(OverlayState::Transcribing));
            }
            respond.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !matches!(s.phase, Phase::Ready) {
                assert!(Instant::now() < deadline, "recognition did not finish");
                s.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(s.desktop.shown, None);
            assert_eq!(worker.join().unwrap().1, crate::audio::fixture_wav());
            assert_eq!(
                s.desktop.focused,
                usize::from(switch_focus),
                "insertion must not steal focus"
            );
            if target_unavailable {
                assert!(s.desktop.inserted.is_empty());
                let file = fs::read_dir(dir.path().join("recovered"))
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                assert_eq!(fs::read_to_string(file).unwrap(), "听写内容");
            } else {
                assert_eq!(s.desktop.inserted, ["听写内容"]);
                assert_eq!(
                    s.desktop.inserted_targets,
                    [0],
                    "always write to the captured target"
                );
                assert!(!dir.path().join("recovered").exists());
            }
            assert!(!fs::read_to_string(dir.path().join("say-type.log"))
                .unwrap()
                .contains("听写内容"));
        }
    }

    #[test]
    fn unplug_and_no_provider_both_recover_to_ready() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::new(
            FakeDesktop::default(),
            Storage::at(dir.path()).unwrap(),
            None,
        )
        .unwrap();
        s.press();
        s.tick();
        s.desktop.unplugged.store(true, Ordering::Relaxed);
        s.tick();
        assert_eq!(s.desktop.shown, None);
        s.release();
        s.desktop.unplugged.store(false, Ordering::Relaxed);
        s.press();
        s.tick();
        s.release();
        assert_eq!(s.desktop.starts, 2);
        assert!(matches!(s.phase, Phase::Ready));
        assert!(s.desktop.inserted.is_empty());
        assert_eq!(s.desktop.shown, None);
    }

    #[test]
    fn empty_output_and_provider_errors_dismiss_transcribing() {
        for (status, response) in [(200, r#"{"text":""}"#), (500, r#"{"error":"unavailable"}"#)] {
            let (addr, worker) = http_fixture(status, response);
            let provider = Provider::http(format!("http://{addr}").parse().unwrap(), None).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let mut s = Session::new(
                FakeDesktop::default(),
                Storage::at(dir.path()).unwrap(),
                Some(provider),
            )
            .unwrap();
            s.press();
            // A quick release can reach transcription before the first meter tick.
            s.release();
            assert_eq!(s.desktop.shown, Some(OverlayState::Transcribing));
            let deadline = Instant::now() + Duration::from_secs(5);
            while !matches!(s.phase, Phase::Ready) {
                assert!(Instant::now() < deadline, "recognition did not finish");
                s.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            worker.join().unwrap();
            assert_eq!(s.desktop.shown, None);
            assert!(s.desktop.inserted.is_empty());
            s.press();
            s.tick();
            assert_eq!(s.desktop.shown, Some(OverlayState::Recording));
        }
    }

    #[test]
    fn recording_failure_on_release_dismisses_overlay() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::new(
            FakeDesktop::default(),
            Storage::at(dir.path()).unwrap(),
            Some(Provider::Xfyun),
        )
        .unwrap();
        s.press();
        s.tick();
        s.desktop.unplugged.store(true, Ordering::Relaxed);
        s.release();
        assert_eq!(s.desktop.shown, None);
        assert!(matches!(s.phase, Phase::Ready));
    }
}
