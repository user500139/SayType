use std::{collections::BTreeMap, env, fs, path::Path};

use anyhow::{bail, ensure, Context, Result};
use global_hotkey::hotkey::HotKey;
use serde::Deserialize;

use crate::provider::Provider;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    hotkey: String,
    #[serde(default)]
    transcription: Transcription,
}

#[derive(Default, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Transcription {
    Named {
        active: String,
        providers: BTreeMap<String, serde_json::Value>,
    },
    Disabled(()),
    #[default]
    #[serde(skip)]
    BuiltIn,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum PluginConfig {
    Xfyun {},
    Http {
        url: String,
        token_env: Option<String>,
    },
    Command {
        program: String,
        #[serde(default)]
        args: Vec<String>,
    },
}

pub struct Config {
    pub hotkey: HotKey,
    pub provider: Option<Provider>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("读取配置 {}", path.display()))?;
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Result<Self> {
        let config: FileConfig = serde_json::from_slice(bytes).context("JSON 配置无效")?;
        let hotkey = config
            .hotkey
            .parse()
            .map_err(|e| anyhow::anyhow!("无效快捷键: {e}"))?;
        let provider = match config.transcription {
            Transcription::BuiltIn => Some(Provider::Xfyun),
            Transcription::Disabled(()) => None,
            Transcription::Named {
                active,
                mut providers,
            } => {
                let value = providers
                    .remove(&active)
                    .with_context(|| format!("未定义语音插件 {active:?}"))?;
                let spec = serde_json::from_value(value).context("当前语音插件配置无效")?;
                Some(match spec {
                    PluginConfig::Xfyun {} => Provider::Xfyun,
                    PluginConfig::Http { url, token_env } => {
                        let url = reqwest::Url::parse(&url).context("识别服务 URL 无效")?;
                        ensure!(
                            matches!(url.scheme(), "https" | "http") && url.host().is_some(),
                            "需要 HTTP(S) 识别服务地址"
                        );
                        let token = token_env
                            .map(|name| {
                                ensure!(!name.is_empty(), "token_env 不能为空");
                                let value = env::var(&name)
                                    .with_context(|| format!("请设置插件令牌环境变量 {name}"))?;
                                ensure!(!value.is_empty(), "插件令牌为空");
                                Ok::<_, anyhow::Error>(value)
                            })
                            .transpose()?;
                        Provider::http(url, token)?
                    }
                    PluginConfig::Command { program, args } => {
                        if program.trim().is_empty() {
                            bail!("program 不能为空");
                        }
                        Provider::Command { program, args }
                    }
                })
            }
        };
        Ok(Self { hotkey, provider })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xfyun_is_default_and_record_only_remains_explicit() {
        for json in [
            r#"{"hotkey":"Ctrl+Shift+Space"}"#,
            r#"{"hotkey":"F8","transcription":{"active":"cloud","providers":{"cloud":{"type":"xfyun"}}}}"#,
        ] {
            assert!(matches!(
                Config::parse(json.as_bytes()).unwrap().provider,
                Some(Provider::Xfyun)
            ));
        }
        assert!(Config::parse(br#"{"hotkey":"F8","transcription":null}"#)
            .unwrap()
            .provider
            .is_none());
    }
    #[test]
    fn rejects_bad_shortcut_provider_and_url() {
        for json in [
            r#"{"hotkey":"NoSuchKey"}"#,
            r#"{"hotkey":"F8","transciption":{}}"#,
            r#"{"hotkey":"F8","transcription":{"active":"x","providers":{}}}"#,
            r#"{"hotkey":"F8","transcription":{"active":"x","providers":{"x":{"type":"xfyun","api_key":"fixture"}}}}"#,
            r#"{"hotkey":"F8","transcription":{"active":"x","providers":{"x":{"type":"http","url":"file:///tmp/test"}}}}"#,
            r#"{"hotkey":"F8","transcription":{"active":"x","providers":{"x":{"type":"command","program":" "}}}}"#,
        ] {
            assert!(Config::parse(json.as_bytes()).is_err(), "{json}");
        }
    }
}
