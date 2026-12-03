use crate::{plugins::Output, storage::Storage, transcription::Provider, translation::Translation};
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
mod tests;
