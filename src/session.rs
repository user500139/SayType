use crate::{
    provider::{Output, Provider},
    storage::Storage,
    translation::Translation,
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
    Translating,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Transcription,
    Translation,
}

pub trait Desktop {
    type Target;
    fn capture(&mut self) -> Result<Self::Target>;
    fn record(&mut self) -> Result<Box<dyn Microphone>>;
    fn show(&mut self, target: Option<&Self::Target>, state: OverlayState);
    fn level(&mut self, level: f32);
    fn hide(&mut self);
    fn insert(&mut self, target: &Self::Target, text: &str) -> Result<()>;
    fn target_diagnostics(&self, _target: &Self::Target) -> String {
        String::new()
    }
}

enum Phase<T> {
    Ready,
    Recording {
        mode: Mode,
        target: Option<T>,
        mic: Box<dyn Microphone>,
        visible: bool,
    },
    Recognizing {
        mode: Mode,
        target: Option<T>,
        task: JoinHandle<Result<Output>>,
    },
    Translating {
        target: Option<T>,
        source: String,
        task: JoinHandle<Result<Output>>,
    },
}

pub struct Session<D: Desktop> {
    desktop: D,
    storage: Storage,
    provider: Option<Provider>,
    translation: Option<Translation>,
    runtime: Runtime,
    phase: Phase<D::Target>,
    held: [bool; 2],
}

impl<D: Desktop> Session<D> {
    pub fn new(
        desktop: D,
        storage: Storage,
        provider: Option<Provider>,
        translation: Option<Translation>,
    ) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        Ok(Self {
            desktop,
            storage,
            provider,
            translation,
            runtime,
            phase: Phase::Ready,
            held: [false; 2],
        })
    }

    pub fn press(&mut self, mode: Mode) {
        if self.held[mode as usize] {
            return;
        }
        self.held[mode as usize] = true;
        if !matches!(self.phase, Phase::Ready) {
            self.storage.log("忙碌，继续当前听写");
            return;
        }
        if mode == Mode::Translation && (self.translation.is_none() || self.provider.is_none()) {
            self.storage.log("未配置转译功能");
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
        if let Some(target) = &target {
            self.log_target(target);
        }
        self.phase = Phase::Recording {
            mode,
            target,
            mic,
            visible: false,
        };
    }

    pub fn release(&mut self, released_mode: Mode) {
        self.held[released_mode as usize] = false;
        if !matches!(self.phase, Phase::Recording { mode, .. } if mode == released_mode) {
            return;
        }
        let Phase::Recording {
            mode, target, mic, ..
        } = std::mem::replace(&mut self.phase, Phase::Ready)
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
            self.phase = Phase::Recognizing { mode, target, task };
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
                ..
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
            Phase::Recognizing { task, .. } | Phase::Translating { task, .. }
                if !task.is_finished() =>
            {
                return
            }
            Phase::Recognizing { .. } | Phase::Translating { .. } => {}
        }
        let (target, task, mode, source) = match std::mem::replace(&mut self.phase, Phase::Ready) {
            Phase::Recognizing { target, task, mode } => (target, task, mode, None),
            Phase::Translating {
                target,
                task,
                source,
            } => (target, task, Mode::Translation, Some(source)),
            _ => unreachable!(),
        };
        let operation = if source.is_some() { "翻译" } else { "识别" };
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
                if output.text.trim().is_empty() {
                    self.desktop.hide();
                    self.storage.log(&format!("{operation}完成，结果为空"));
                    return;
                }
                self.storage.log(&format!(
                    "{operation}完成，{} 字符",
                    output.text.chars().count()
                ));
                if mode == Mode::Translation && source.is_none() {
                    // Keep the same captured target throughout both stages.
                    // The recognized source stays available if translation fails.
                    let translator = self
                        .translation
                        .clone()
                        .expect("translation configured at press");
                    self.desktop
                        .show(target.as_ref(), OverlayState::Translating);
                    self.storage.log("开始翻译");
                    let text = output.text.clone();
                    let task = self
                        .runtime
                        .spawn(async move { translator.translate(&text).await });
                    self.phase = Phase::Translating {
                        target,
                        source: output.text,
                        task,
                    };
                    return;
                }
                self.desktop.hide();
                let inserted = target
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("说话时未确认原输入框"))
                    .and_then(|target| self.desktop.insert(target, &output.text));
                if let Some(target) = &target {
                    self.log_target(target);
                }
                match inserted {
                    Ok(()) => self.storage.log("文字已交给目标控件"),
                    Err(reason) => self.recover(&output.text, &format!("未确认写入: {reason:#}")),
                }
            }
            Err(e) => {
                self.desktop.hide();
                let reason = format!("{operation}失败: {e:#}");
                if let Some(source) = source {
                    self.recover(&source, &format!("{reason}；保留转写原文"));
                } else {
                    self.storage.log(&reason);
                }
            }
        }
    }

    fn recover(&mut self, text: &str, reason: &str) {
        match self.storage.recover(text) {
            Ok(path) => self
                .storage
                .log(&format!("{reason}；可取回 {}", path.display())),
            Err(e) => self.storage.log(&format!("{reason}；保存结果失败: {e:#}")),
        }
    }

    fn log_target(&mut self, target: &D::Target) {
        let details = self.desktop.target_diagnostics(target);
        if !details.is_empty() {
            self.storage.log(&format!("输入目标: {details}"));
        }
    }
}

impl<D: Desktop> Drop for Session<D> {
    fn drop(&mut self) {
        self.desktop.hide();
        match &mut self.phase {
            Phase::Recognizing { task, .. } | Phase::Translating { task, .. } => {
                task.abort();
                let _ = self.runtime.block_on(task);
            }
            _ => {}
        }
        if let Phase::Translating { source, .. } = std::mem::replace(&mut self.phase, Phase::Ready)
        {
            self.recover(&source, "翻译中断；保留转写原文");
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

    fn wait_until(s: &mut Session<FakeDesktop>, done: impl Fn(&Phase<usize>) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(&s.phase) {
            assert!(
                Instant::now() < deadline,
                "session did not reach expected phase"
            );
            s.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn recovered(dir: &std::path::Path) -> String {
        let files: Vec<_> = fs::read_dir(dir.join("recovered")).unwrap().collect();
        assert_eq!(files.len(), 1);
        fs::read_to_string(files[0].as_ref().unwrap().path()).unwrap()
    }

    #[test]
    fn translation_keeps_original_target_across_both_delayed_stages() {
        for target_unavailable in [false, true] {
            let (asr_send, asr_gate) = std::sync::mpsc::channel();
            let (asr_addr, asr_server) =
                http_fixture_with_gate(200, r#"{"text":"明天开会。"}"#, Some(asr_gate));
            let (translate_send, translate_gate) = std::sync::mpsc::channel();
            let (translate_addr, translate_server) = http_fixture_with_gate(
                200,
                r#"{"text":"Meeting tomorrow."}"#,
                Some(translate_gate),
            );
            let translator = crate::translation::Translator::http(
                format!("http://{translate_addr}").parse().unwrap(),
                None,
            )
            .unwrap();
            let dir = tempfile::tempdir().unwrap();
            let mut s = Session::new(
                FakeDesktop::default(),
                Storage::at(dir.path()).unwrap(),
                Some(Provider::http(format!("http://{asr_addr}").parse().unwrap(), None).unwrap()),
                Some(Translation::new("auto".into(), "en".into(), translator).unwrap()),
            )
            .unwrap();
            s.press(Mode::Translation);
            s.tick();
            s.press(Mode::Transcription);
            s.release(Mode::Transcription);
            assert!(
                matches!(
                    s.phase,
                    Phase::Recording {
                        mode: Mode::Translation,
                        ..
                    }
                ),
                "the other shortcut cannot end recording"
            );
            s.release(Mode::Translation);
            assert_eq!(s.desktop.shown, Some(OverlayState::Transcribing));
            s.desktop.focused = 1;
            asr_send.send(()).unwrap();
            wait_until(&mut s, |p| matches!(p, Phase::Translating { .. }));
            assert_eq!(s.desktop.shown, Some(OverlayState::Translating));
            assert!(
                s.desktop.inserted.is_empty(),
                "source text must not be typed before translation"
            );
            assert_eq!(s.desktop.hides, 0, "spinner stays visible between stages");
            s.desktop.focused = 2;
            s.desktop.target_unavailable = target_unavailable;
            for mode in [Mode::Transcription, Mode::Translation] {
                s.press(mode);
                s.release(mode);
                s.tick();
                assert_eq!(s.desktop.shown, Some(OverlayState::Translating));
            }
            assert_eq!(s.desktop.starts, 1);
            translate_send.send(()).unwrap();
            wait_until(&mut s, |p| matches!(p, Phase::Ready));
            assert_eq!(s.desktop.shown, None);
            assert_eq!(s.desktop.focused, 2);
            if target_unavailable {
                assert!(s.desktop.inserted.is_empty());
                assert_eq!(recovered(dir.path()), "Meeting tomorrow.");
            } else {
                assert_eq!(s.desktop.inserted, ["Meeting tomorrow."]);
                assert_eq!(s.desktop.inserted_targets, [0]);
            }
            assert_eq!(asr_server.join().unwrap().1, crate::audio::fixture_wav());
            let payload: serde_json::Value =
                serde_json::from_slice(&translate_server.join().unwrap().1).unwrap();
            assert_eq!(payload["text"], "明天开会。");
            assert_eq!(payload["target_language"], "en");
            let log = fs::read_to_string(dir.path().join("say-type.log")).unwrap();
            assert!(!log.contains("明天开会") && !log.contains("Meeting tomorrow"));
            s.press(Mode::Transcription);
            s.tick();
            assert_eq!(
                s.desktop.starts, 2,
                "both shortcuts are reusable after completion"
            );
        }
    }

    #[test]
    fn translation_failure_preserves_source_without_typing_it() {
        for (status, response) in [(429, r#"{"error":"busy"}"#), (200, r#"{"text":""}"#)] {
            let (asr_addr, asr_server) = http_fixture(200, r#"{"text":"请保留这句原文。"}"#);
            let (addr, server) = http_fixture(status, response);
            let dir = tempfile::tempdir().unwrap();
            let mut s = Session::new(
                FakeDesktop::default(),
                Storage::at(dir.path()).unwrap(),
                Some(Provider::http(format!("http://{asr_addr}").parse().unwrap(), None).unwrap()),
                Some(
                    Translation::new(
                        "zh".into(),
                        "en".into(),
                        crate::translation::Translator::http(
                            format!("http://{addr}").parse().unwrap(),
                            None,
                        )
                        .unwrap(),
                    )
                    .unwrap(),
                ),
            )
            .unwrap();
            s.press(Mode::Translation);
            s.release(Mode::Translation);
            wait_until(&mut s, |p| matches!(p, Phase::Ready));
            assert_eq!(s.desktop.shown, None);
            assert!(s.desktop.inserted.is_empty());
            assert_eq!(recovered(dir.path()), "请保留这句原文。");
            let log = fs::read_to_string(dir.path().join("say-type.log")).unwrap();
            assert!(log.contains("翻译失败") && !log.contains("请保留这句原文"));
            asr_server.join().unwrap();
            server.join().unwrap();
        }
    }

    #[test]
    fn regular_transcription_and_empty_speech_do_not_call_translation() {
        for (mode, source, expected) in [
            (
                Mode::Transcription,
                r#"{"text":"原文"}"#,
                vec!["原文".to_owned()],
            ),
            (Mode::Translation, r#"{"text":"  "}"#, vec![]),
        ] {
            let (addr, server) = http_fixture(200, source);
            let dir = tempfile::tempdir().unwrap();
            let translator = crate::translation::Translator::Command {
                program: "nonexistent-must-not-be-called".into(),
                args: vec![],
            };
            let mut s = Session::new(
                FakeDesktop::default(),
                Storage::at(dir.path()).unwrap(),
                Some(Provider::http(format!("http://{addr}").parse().unwrap(), None).unwrap()),
                Some(Translation::new("auto".into(), "en".into(), translator).unwrap()),
            )
            .unwrap();
            s.press(mode);
            s.release(mode);
            wait_until(&mut s, |p| matches!(p, Phase::Ready));
            assert_eq!(s.desktop.inserted, expected);
            assert!(!dir.path().join("recovered").exists());
            assert!(!fs::read_to_string(dir.path().join("say-type.log"))
                .unwrap()
                .contains("开始翻译"));
            server.join().unwrap();
        }
    }

    #[test]
    fn shutdown_during_translation_preserves_recognized_source() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::new(
            FakeDesktop::default(),
            Storage::at(dir.path()).unwrap(),
            None,
            None,
        )
        .unwrap();
        s.phase = Phase::Translating {
            target: Some(0),
            source: "已转写但未翻译。".into(),
            task: s.runtime.spawn(std::future::pending()),
        };
        drop(s);
        assert_eq!(recovered(dir.path()), "已转写但未翻译。");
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
                None,
            )
            .unwrap();
            s.press(Mode::Transcription);
            s.press(Mode::Transcription);
            s.tick();
            assert_eq!(s.desktop.shown, Some(OverlayState::Recording));
            assert_eq!(s.desktop.meter, 0.7);
            s.release(Mode::Transcription);
            assert_eq!(s.desktop.shown, Some(OverlayState::Transcribing));
            assert_eq!(s.desktop.hides, 0, "switch state without hiding the panel");
            if switch_focus {
                s.desktop.focused = 1;
            }
            s.desktop.target_unavailable = target_unavailable;
            s.press(Mode::Transcription);
            s.release(Mode::Transcription);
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
            None,
        )
        .unwrap();
        s.press(Mode::Transcription);
        s.tick();
        s.desktop.unplugged.store(true, Ordering::Relaxed);
        s.tick();
        assert_eq!(s.desktop.shown, None);
        s.release(Mode::Transcription);
        s.desktop.unplugged.store(false, Ordering::Relaxed);
        s.press(Mode::Transcription);
        s.tick();
        s.release(Mode::Transcription);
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
                None,
            )
            .unwrap();
            s.press(Mode::Transcription);
            // A quick release can reach transcription before the first meter tick.
            s.release(Mode::Transcription);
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
            s.press(Mode::Transcription);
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
            None,
        )
        .unwrap();
        s.press(Mode::Transcription);
        s.tick();
        s.desktop.unplugged.store(true, Ordering::Relaxed);
        s.release(Mode::Transcription);
        assert_eq!(s.desktop.shown, None);
        assert!(matches!(s.phase, Phase::Ready));
    }
}
