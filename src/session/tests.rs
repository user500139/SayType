use super::*;
use crate::test_support::{http_fixture, http_fixture_with_gate};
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
        let (translate_addr, translate_server) =
            http_fixture_with_gate(200, r#"{"text":"Meeting tomorrow."}"#, Some(translate_gate));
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
