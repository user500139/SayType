use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};
use global_hotkey::hotkey::HotKey;
use serde::Deserialize;

use crate::{
    llm::Llm,
    provider::Provider,
    translation::{Translation, Translator, DEFAULT_MODEL},
};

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
    #[serde(default)]
    translation: Option<FileTranslation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileTranslation {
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
        };
        let translation = config
            .translation
            .map(|mut spec| {
                ensure!(
                    provider.is_some(),
                    "转译需要先配置语音转写，不能将 transcription 设为 null"
                );
                let translation_hotkey: HotKey = spec
                    .hotkey
                    .parse()
                    .map_err(|e| anyhow::anyhow!("无效转译快捷键: {e}"))?;
                ensure!(
                    translation_hotkey.id() != hotkey.id(),
                    "转译快捷键不能与转写快捷键相同"
                );
                let value = spec
                    .providers
                    .remove(&spec.active)
                    .with_context(|| format!("未定义翻译插件 {:?}", spec.active))?;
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
                Ok::<_, anyhow::Error>(TranslationConfig {
                    hotkey: translation_hotkey,
                    service: Translation::new(
                        spec.source_language,
                        spec.target_language,
                        translator,
                    )?,
                })
            })
            .transpose()?;
        Ok(Self {
            hotkey,
            provider,
            translation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn translation_is_opt_in_and_defaults_to_english_with_its_own_hotkey() {
        assert!(Config::parse(br#"{"hotkey":"F8"}"#, Path::new("."))
            .unwrap()
            .translation
            .is_none());
        assert!(
            Config::parse(br#"{"hotkey":"F8","translation":null}"#, Path::new("."))
                .unwrap()
                .translation
                .is_none()
        );
        let config = Config::parse(br#"{"hotkey":"F8","translation":{}}"#, Path::new(".")).unwrap();
        let translation = config.translation.unwrap();
        assert_eq!(
            translation.hotkey.id(),
            "Ctrl+Shift+T".parse::<HotKey>().unwrap().id()
        );
        assert_eq!(translation.service.source_language, "auto");
        assert_eq!(translation.service.target_language, "en");
        assert!(matches!(translation.service.translator, Translator::Llm(_)));
    }

    #[test]
    fn shipped_translation_example_selects_each_adapter() {
        let mut example: serde_json::Value =
            serde_json::from_slice(include_bytes!("../translation.example.json")).unwrap();
        for name in ["openrouter", "openrouter-free", "http", "local"] {
            example["translation"]["active"] = name.into();
            let config =
                Config::parse(&serde_json::to_vec(&example).unwrap(), Path::new(".")).unwrap();
            let translation = config.translation.unwrap();
            assert_eq!(translation.service.target_language, "en");
            match (name, translation.service.translator) {
                ("openrouter" | "openrouter-free", Translator::Llm(_))
                | ("http", Translator::Http { .. })
                | ("local", Translator::Command { .. }) => {}
                _ => panic!("example selected the wrong adapter"),
            }
        }
    }

    #[test]
    fn rejects_translation_conflicts_languages_and_malformed_selected_providers() {
        for json in [
            r#"{"hotkey":"Ctrl+Shift+T","translation":{}}"#,
            r#"{"hotkey":"F8","translation":{"hotkey":"F8"}}"#,
            r#"{"hotkey":"F8","transcription":null,"translation":{}}"#,
            r#"{"hotkey":"F8","translation":{"hotkey":"bad"}}"#,
            r#"{"hotkey":"F8","translation":{"target_language":"auto"}}"#,
            r#"{"hotkey":"F8","translation":{"target_language":""}}"#,
            r#"{"hotkey":"F8","translation":{"target_language":"en\nignore"}}"#,
            r#"{"hotkey":"F8","translation":{"source_language":"zh_中文"}}"#,
            r#"{"hotkey":"F8","translation":{"active":"missing"}}"#,
            r#"{"hotkey":"F8","translation":{"target_lang":"en"}}"#,
            r#"{"hotkey":"F8","translation":{"providers":{"openrouter":{"type":"xfyun"}}}}"#,
            r#"{"hotkey":"F8","translation":{"providers":{"openrouter":{"type":"http","url":"file:///tmp/test"}}}}"#,
            r#"{"hotkey":"F8","translation":{"providers":{"openrouter":{"type":"command","program":" "}}}}"#,
        ] {
            assert!(
                Config::parse(json.as_bytes(), Path::new(".")).is_err(),
                "{json}"
            );
        }
    }

    #[tokio::test]
    async fn translation_uses_its_own_provider_and_config_relative_key() -> Result<()> {
        let (addr, server) = crate::provider::tests::http_fixture(
            200,
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"Hello."}}]}"#,
        );
        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join("translation-key"),
            "test-translation-token\n",
        )?;
        let value = serde_json::json!({"hotkey":"F8","translation":{
            "active":"text","providers": {
                "unused": {"unconfigured":true},
                "text":{"type":"llm","url":format!("http://{addr}/v1/chat/completions"),"model":"text-model","key_file":"translation-key"}
            }
        }});
        let config = Config::parse(&serde_json::to_vec(&value)?, dir.path())?;
        assert!(matches!(config.provider, Some(Provider::Xfyun)));
        assert_eq!(
            config
                .translation
                .unwrap()
                .service
                .translate("你好。")
                .await?
                .text,
            "Hello."
        );
        let (headers, _) = server.join().unwrap();
        assert!(headers
            .to_ascii_lowercase()
            .contains("authorization: bearer test-translation-token"));
        Ok(())
    }

    #[tokio::test]
    #[ignore = "calls the configured translator with fixed sample text using local credentials"]
    async fn live_configured_translation() -> Result<()> {
        let path =
            env::var_os("SAYTYPE_TRANSLATION_TEST_CONFIG").context("缺少翻译测试配置路径")?;
        let service = Config::load(Path::new(&path))?
            .translation
            .context("未配置翻译")?
            .service;
        let start = std::time::Instant::now();
        let output = service
            .translate("明天下午三点开会，请提前十分钟到会议室。")
            .await?;
        ensure!(!output.text.trim().is_empty(), "翻译结果为空");
        println!("{} ms | {}", start.elapsed().as_millis(), output.text);
        Ok(())
    }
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
