use super::{bearer_token, llm};
use crate::transcription::Provider;
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Transcription {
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
    Llm {
        url: String,
        model: String,
        key_file: Option<PathBuf>,
    },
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

impl Transcription {
    pub(super) fn resolve(self, config_dir: &Path) -> Result<Option<Provider>> {
        Ok(match self {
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
                    PluginConfig::Llm {
                        url,
                        model,
                        key_file,
                    } => Provider::Llm(llm(url, model, key_file, config_dir)?),
                    PluginConfig::Http { url, token_env } => {
                        let url = reqwest::Url::parse(&url).context("识别服务 URL 无效")?;
                        ensure!(
                            matches!(url.scheme(), "https" | "http") && url.host().is_some(),
                            "需要 HTTP(S) 识别服务地址"
                        );
                        Provider::http(url, bearer_token(token_env)?)?
                    }
                    PluginConfig::Command { program, args } => {
                        if program.trim().is_empty() {
                            bail!("program 不能为空");
                        }
                        Provider::Command { program, args }
                    }
                })
            }
        })
    }
}
