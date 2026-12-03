#[cfg(test)]
mod tests;
mod transcription;
mod translation;

use crate::{plugins::llm::Llm, storage::user_data_dir, transcription::Provider};
use anyhow::{ensure, Context, Result};
use global_hotkey::hotkey::HotKey;
use serde::Deserialize;
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use transcription::Transcription;
use translation::{FileTranslation, TranslationConfig};

const OPENROUTER_CHAT_URL: &str = "https://openrouter.ai/api/v1/chat/completions";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    hotkey: String,
    #[serde(default)]
    transcription: Transcription,
    #[serde(default)]
    translation: Option<FileTranslation>,
}

fn llm(url: String, model: String, key_file: Option<PathBuf>, config_dir: &Path) -> Result<Llm> {
    let url = reqwest::Url::parse(&url).context("LLM 接口 URL 无效")?;
    let key_file = match key_file {
        Some(path) => {
            ensure!(!path.as_os_str().is_empty(), "key_file 不能为空");
            Some(config_dir.join(path))
        }
        None if url.as_str() == OPENROUTER_CHAT_URL => {
            Some(user_data_dir()?.join("LocalGPT").join("openrouter-api-key"))
        }
        None => None,
    };
    Llm::new(url, model, key_file)
}

fn bearer_token(token_env: Option<String>) -> Result<Option<String>> {
    token_env
        .map(|name| {
            ensure!(!name.is_empty(), "token_env 不能为空");
            let value =
                env::var(&name).with_context(|| format!("请设置插件令牌环境变量 {name}"))?;
            ensure!(!value.is_empty(), "插件令牌为空");
            Ok(value)
        })
        .transpose()
}

pub struct Config {
    pub hotkey: HotKey,
    pub provider: Option<Provider>,
    pub translation: Option<TranslationConfig>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("读取配置 {}", path.display()))?;
        Self::parse(&bytes, path.parent().unwrap_or(Path::new(".")))
    }

    fn parse(bytes: &[u8], config_dir: &Path) -> Result<Self> {
        let config: FileConfig = serde_json::from_slice(bytes).context("JSON 配置无效")?;
        let hotkey: HotKey = config
            .hotkey
            .parse()
            .map_err(|e| anyhow::anyhow!("无效快捷键: {e}"))?;
        let provider = config.transcription.resolve(config_dir)?;
        let translation = config
            .translation
            .map(|spec| {
                ensure!(
                    provider.is_some(),
                    "转译需要先配置语音转写，不能将 transcription 设为 null"
                );
                spec.resolve(config_dir, hotkey)
            })
            .transpose()?;
        Ok(Self {
            hotkey,
            provider,
            translation,
        })
    }
}
