use super::*;
use crate::translation::Translator;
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
        serde_json::from_slice(include_bytes!("../../translation.example.json")).unwrap();
    for name in ["openrouter", "openrouter-free", "http", "local"] {
        example["translation"]["active"] = name.into();
        let config = Config::parse(&serde_json::to_vec(&example).unwrap(), Path::new(".")).unwrap();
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
    let (addr, server) = crate::test_support::http_fixture(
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
    let path = env::var_os("SAYTYPE_TRANSLATION_TEST_CONFIG").context("缺少翻译测试配置路径")?;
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
    let (addr, server) = crate::test_support::http_fixture(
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
