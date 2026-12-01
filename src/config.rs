use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};
use global_hotkey::hotkey::HotKey;
use serde::Deserialize;

use crate::{llm::Llm, provider::Provider};

const OPENROUTER_CHAT_URL: &str = "https://openrouter.ai/api/v1/chat/completions";

fn user_data_dir() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let dir = PathBuf::from(env::var_os("HOME").context("缺少 HOME 环境变量")?)
        .join("Library/Application Support");
    #[cfg(windows)]
    let dir = PathBuf::from(env::var_os("LOCALAPPDATA").context("缺少 LOCALAPPDATA 环境变量")?);
    Ok(dir)
}

pub(crate) fn user_config_dir() -> Result<PathBuf> {
    Ok(user_data_dir()?.join("SayType"))
}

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

pub struct Config {
    pub hotkey: HotKey,
    pub provider: Option<Provider>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("读取配置 {}", path.display()))?;
        Self::parse(&bytes, path.parent().unwrap_or(Path::new(".")))
    }

    fn parse(bytes: &[u8], config_dir: &Path) -> Result<Self> {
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
                    PluginConfig::Llm {
                        url,
                        model,
                        key_file,
                    } => {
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
                        Provider::Llm(Llm::new(url, model, key_file)?)
                    }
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
                Config::parse(json.as_bytes(), Path::new("."))
                    .unwrap()
                    .provider,
                Some(Provider::Xfyun)
            ));
        }
        assert!(
            Config::parse(br#"{"hotkey":"F8","transcription":null}"#, Path::new("."))
                .unwrap()
                .provider
                .is_none()
        );
    }

    #[tokio::test]
    async fn configured_llm_resolves_key_relative_to_config_and_returns_transcript() -> Result<()> {
        let (addr, server) = crate::provider::tests::http_fixture(
            200,
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"你好。"}}]}"#,
        );
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.json");
        let json = serde_json::json!({
            "hotkey": "F8", "transcription": {
                "active": "custom", "providers": {"custom": {
                    "type": "llm", "url": format!("http://{addr}/v1/chat/completions"),
                    "model": "test-audio-model", "key_file": "key"
                }}
            }
        });
        fs::write(&path, json.to_string())?;
        fs::write(dir.path().join("key"), "fixture-token\n")?;
        let provider = Config::load(&path)?.provider.unwrap();
        let result = provider.transcribe(crate::audio::fixture_wav()).await?;
        let (headers, body) = server.join().unwrap();
        assert!(headers
            .to_lowercase()
            .contains("authorization: bearer fixture-token"));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body)?["model"],
            "test-audio-model"
        );
        assert_eq!(result.text, "你好。");
        assert!(result.diagnostics.is_empty());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "sends the supplied WAV to the native LLM in the explicitly supplied config"]
    async fn live_configured_llm_wav() -> Result<()> {
        let path = env::var_os("SAYTYPE_LLM_TEST_CONFIG").context("缺少测试配置路径")?;
        let wav = env::var_os("SAYTYPE_LLM_TEST_WAV").context("缺少测试 WAV 路径")?;
        let provider = Config::load(Path::new(&path))?
            .provider
            .context("缺少识别器")?;
        ensure!(matches!(provider, Provider::Llm(_)), "请选择 LLM 识别器");
        let start = std::time::Instant::now();
        let output = provider.transcribe(fs::read(wav)?).await?;
        ensure!(!output.text.trim().is_empty(), "模型没有返回转写文本");
        println!("{} ms | {}", start.elapsed().as_millis(), output.text);
        Ok(())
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
            assert!(
                Config::parse(json.as_bytes(), Path::new(".")).is_err(),
                "{json}"
            );
        }
    }
}
