mod audio;
mod config;
mod llm;
mod platform;
mod provider;
mod session;
mod shortcut;
mod storage;
mod translation;
mod xfyun;

use anyhow::{bail, Context, Result};
use global_hotkey::HotKeyState;
use session::{Desktop, Microphone, Mode, OverlayState, Session};
use std::{
    env,
    path::PathBuf,
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use storage::Storage;

const USAGE: &str = "say-type [--config <config.json>]";

impl Microphone for audio::Recorder {
    fn has_samples(&self) -> bool {
        self.has_samples()
    }
    fn level(&self) -> f32 {
        self.level()
    }
    fn error(&self) -> Option<String> {
        self.error()
    }
    fn finish(self: Box<Self>) -> Result<Vec<u8>> {
        (*self).finish()
    }
}

struct LiveDesktop(platform::Overlay);

impl Desktop for LiveDesktop {
    type Target = platform::Target;
    fn capture(&mut self) -> Result<Self::Target> {
        platform::capture()
    }
    fn record(&mut self) -> Result<Box<dyn Microphone>> {
        #[cfg(target_os = "macos")]
        platform::microphone_ready()?;
        Ok(Box::new(audio::Recorder::start()?))
    }
    fn show(&mut self, target: Option<&Self::Target>, state: OverlayState) {
        self.0.show(target, state);
    }
    fn level(&mut self, level: f32) {
        self.0.level(level);
    }
    fn hide(&mut self) {
        self.0.hide();
    }
    fn insert(&mut self, target: &Self::Target, text: &str) -> Result<()> {
        platform::insert(target, text)
    }
    #[cfg(target_os = "macos")]
    fn target_diagnostics(&self, target: &Self::Target) -> String {
        platform::target_diagnostics(target)
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args.len() == 1 && args[0] == "--version" {
        println!("say-type {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let Ok(mut storage) = Storage::open() else {
        return ExitCode::FAILURE;
    };
    let result = (|| {
        let path = match args.as_slice() {
            [] => config::user_config_dir()?.join("config.json"),
            [flag, path] if flag == "--config" => PathBuf::from(path),
            _ => bail!("用法: {USAGE}"),
        };
        let config = config::Config::load(&path)?;
        run(config, &mut storage)
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            storage.log(&format!("启动或运行失败: {e:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run(config: config::Config, storage: &mut Storage) -> Result<()> {
    let running = Arc::new(AtomicBool::new(true));
    let signal = Arc::clone(&running);
    ctrlc::set_handler(move || signal.store(false, Ordering::Release)).context("注册退出信号")?;
    let mut keys = vec![(Mode::Transcription, config.hotkey)];
    if let Some(translation) = &config.translation {
        keys.push((Mode::Translation, translation.hotkey));
    }
    let _shortcut_locks = keys
        .iter()
        .map(|(_, key)| storage.claim_shortcut(key.id()))
        .collect::<Result<Vec<_>>>()?;
    platform::init()?;
    let overlay = platform::Overlay::new()?;
    let mut shortcut = shortcut::Shortcut::register(&keys)?;
    let mut session = Session::new(
        LiveDesktop(overlay),
        storage.duplicate()?,
        config.provider,
        config.translation.map(|c| c.service),
    )?;
    storage.log("就绪");
    while running.load(Ordering::Acquire) {
        platform::pump();
        while let Some((mode, event)) = shortcut.next() {
            match event {
                HotKeyState::Pressed => session.press(mode),
                HotKeyState::Released => session.release(mode),
            }
        }
        session.tick();
        std::thread::sleep(Duration::from_millis(12));
    }
    drop(session);
    audio::shutdown();
    Ok(())
}
