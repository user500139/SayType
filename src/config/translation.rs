use super::{bearer_token, llm, OPENROUTER_CHAT_URL};
use crate::translation::{Translation, Translator, DEFAULT_MODEL};
use anyhow::{ensure, Context, Result};
use global_hotkey::hotkey::HotKey;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileTranslation {
    #[serde(default = "translation_hotkey")]
    hotkey: String,
    #[serde(default = "source_language")]
    source_language: String,
    #[serde(default = "target_language")]
    target_language: String,
    #[serde(default = "translation_active")]
    active: String,
    #[serde(default = "translation_providers")]
    providers: BTreeMap<String, serde_json::Value>,
}

fn translation_hotkey() -> String {
    "Ctrl+Shift+T".into()
}
fn source_language() -> String {
    "auto".into()
}
fn target_language() -> String {
    "en".into()
}
fn translation_active() -> String {
    "openrouter".into()
}
fn translation_providers() -> BTreeMap<String, serde_json::Value> {
    BTreeMap::from([(
        "openrouter".into(),
        serde_json::json!({
            "type": "llm", "url": OPENROUTER_CHAT_URL, "model": DEFAULT_MODEL
        }),
    )])
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum TranslationPluginConfig {
    Http {
        url: String,
        token_env: Option<String>,
    },
    Llm {
        url: String,
        model: String,
        key_file: Option<PathBuf>,
    },
    Command {
        program: String,
        #[serde(default)]
        args: Vec<String>,
    },
}

pub struct TranslationConfig {
    pub hotkey: HotKey,
    pub service: Translation,
}

impl FileTranslation {
    pub(super) fn resolve(
        mut self,
        config_dir: &Path,
        hotkey: HotKey,
    ) -> Result<TranslationConfig> {
        let translation_hotkey: HotKey = self
            .hotkey
            .parse()
            .map_err(|e| anyhow::anyhow!("无效转译快捷键: {e}"))?;
        ensure!(
            translation_hotkey.id() != hotkey.id(),
            "转译快捷键不能与转写快捷键相同"
        );
        let value = self
            .providers
            .remove(&self.active)
            .with_context(|| format!("未定义翻译插件 {:?}", self.active))?;
        let plugin: TranslationPluginConfig =
            serde_json::from_value(value).context("当前翻译插件配置无效")?;
        let translator = match plugin {
            TranslationPluginConfig::Llm {
                url,
                model,
                key_file,
            } => Translator::Llm(llm(url, model, key_file, config_dir)?),
            TranslationPluginConfig::Http { url, token_env } => Translator::http(
                reqwest::Url::parse(&url).context("翻译服务 URL 无效")?,
                bearer_token(token_env)?,
            )?,
            TranslationPluginConfig::Command { program, args } => {
                ensure!(!program.trim().is_empty(), "翻译插件 program 不能为空");
                Translator::Command { program, args }
            }
        };
        Ok(TranslationConfig {
            hotkey: translation_hotkey,
            service: Translation::new(self.source_language, self.target_language, translator)?,
        })
    }
}
