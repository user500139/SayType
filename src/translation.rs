//! Translation protocol v1: recognized text in, translated text out. No audio,
//! hotkeys or desktop handles cross this boundary.
use anyhow::{ensure, Context, Result};
use reqwest::{
    header::{ACCEPT, CONTENT_TYPE},
    Client, Url,
};
use serde::{Deserialize, Serialize};
use std::{future::Future, time::Duration};

use crate::{
    llm::Llm,
    provider::{command, Output},
};

const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REQUEST: usize = 64 * 1024;
const MAX_RESPONSE: usize = 1024 * 1024;

pub(crate) const DEFAULT_MODEL: &str = "upstage/solar-mini-4-5";

#[derive(Serialize)]
pub struct TranslationRequest<'a> {
    pub version: u8,
    pub text: &'a str,
    pub source_language: &'a str,
    pub target_language: &'a str,
}

/// Implementations must return a complete translation or an error. The caller
/// owns recovery and insertion, so a translator never types partial output.
pub trait Translate {
    fn translate(
        &self,
        request: &TranslationRequest<'_>,
    ) -> impl Future<Output = Result<Output>> + Send;
}

#[derive(Clone)]
pub enum Translator {
    Http {
        client: Client,
        url: Url,
        token: Option<String>,
    },
    Llm(Llm),
    Command {
        program: String,
        args: Vec<String>,
    },
}

#[derive(Clone)]
pub struct Translation {
    pub source_language: String,
    pub target_language: String,
    pub translator: Translator,
}

impl Translation {
    pub fn new(
        source_language: String,
        target_language: String,
        translator: Translator,
    ) -> Result<Self> {
        ensure!(
            source_language == "auto" || language_tag(&source_language),
            "source_language 需要语言代码或 auto"
        );
        ensure!(
            target_language != "auto" && language_tag(&target_language),
            "target_language 需要语言代码，例如 en、zh-CN、ja"
        );
        Ok(Self {
            source_language,
            target_language,
            translator,
        })
    }

    pub async fn translate(&self, text: &str) -> Result<Output> {
        self.translator
            .translate(&TranslationRequest {
                version: 1,
                text,
                source_language: &self.source_language,
                target_language: &self.target_language,
            })
            .await
    }
}

fn language_tag(language: &str) -> bool {
    let mut parts = language.split('-');
    let first = parts.next().unwrap_or("");
    language.len() <= 64
        && (2..=8).contains(&first.len())
        && first.bytes().all(|b| b.is_ascii_alphabetic())
        && parts
            .all(|p| !p.is_empty() && p.len() <= 8 && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

impl Translator {
    pub fn http(url: Url, token: Option<String>) -> Result<Self> {
        ensure!(
            matches!(url.scheme(), "http" | "https") && url.host().is_some(),
            "需要 HTTP(S) 翻译服务地址"
        );
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(TIMEOUT)
            .build()?;
        Ok(Self::Http { client, url, token })
    }
}

impl Translate for Translator {
    async fn translate(&self, input: &TranslationRequest<'_>) -> Result<Output> {
        ensure!(input.version == 1, "不支持的翻译协议版本");
        ensure!(
            input.source_language == "auto" || language_tag(input.source_language),
            "无效源语言"
        );
        ensure!(
            input.target_language != "auto" && language_tag(input.target_language),
            "无效目标语言"
        );
        if input.text.trim().is_empty() {
            return Ok(Output {
                text: String::new(),
                diagnostics: String::new(),
            });
        }
        ensure!(
            input.text.len() <= MAX_REQUEST,
            "翻译原文超过 64 KiB，请分段听写"
        );
        let (body, diagnostics) = match self {
            Self::Llm(model) => {
                let text = model.translate(input).await?;
                ensure!(!text.trim().is_empty(), "翻译服务返回空译文");
                return Ok(Output {
                    text,
                    diagnostics: String::new(),
                });
            }
            Self::Http { client, url, token } => {
                let mut request = client
                    .post(url.clone())
                    .header(CONTENT_TYPE, "application/json")
                    .header(ACCEPT, "application/json")
                    .body(serde_json::to_vec(input)?);
                if let Some(token) = token {
                    request = request.bearer_auth(token);
                }
                let mut response = request
                    .send()
                    .await
                    .map_err(|e| e.without_url())
                    .context("请求翻译服务失败")?;
                ensure!(
                    response.status() == reqwest::StatusCode::OK,
                    "翻译服务 HTTP {}",
                    response.status().as_u16()
                );
                let mut body = Vec::new();
                while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
                    ensure!(
                        chunk.len() <= MAX_RESPONSE - body.len(),
                        "翻译响应超过 1 MiB"
                    );
                    body.extend_from_slice(&chunk);
                }
                (body, String::new())
            }
            Self::Command { program, args } => {
                tokio::time::timeout(TIMEOUT, command(program, args, serde_json::to_vec(input)?))
                    .await
                    .context("本地翻译插件调用超时")??
            }
        };
        #[derive(Deserialize)]
        struct Response {
            text: String,
        }
        let response: Response = serde_json::from_slice(&body)
            .map_err(|_| anyhow::anyhow!("翻译响应应为含 text 字符串的 JSON"))?;
        ensure!(!response.text.trim().is_empty(), "翻译服务返回空译文");
        Ok(Output {
            text: response.text,
            diagnostics,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::tests::http_fixture;
    use serde_json::{json, Value};

    #[tokio::test]
    async fn http_translation_has_a_separate_text_protocol() {
        let (addr, server) =
            http_fixture(200, r#"{"text":"Tomorrow at 3 pm.\nPlease arrive early."}"#);
        let service = Translation::new(
            "auto".into(),
            "en".into(),
            Translator::http(
                format!("http://{addr}/translate").parse().unwrap(),
                Some("translation-key".into()),
            )
            .unwrap(),
        )
        .unwrap();
        let output = service
            .translate("明天下午三点。\n请提前到。")
            .await
            .unwrap();
        assert_eq!(output.text, "Tomorrow at 3 pm.\nPlease arrive early.");
        let (headers, body) = server.join().unwrap();
        let headers = headers.to_ascii_lowercase();
        assert!(headers.starts_with("post /translate http/1.1"));
        assert!(headers.contains("content-type: application/json"));
        assert!(headers.contains("authorization: bearer translation-key"));
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({
                "version": 1, "text": "明天下午三点。\n请提前到。", "source_language": "auto", "target_language": "en"
            })
        );
    }

    #[tokio::test]
    async fn llm_sends_only_source_text_and_target_language_not_audio() {
        let (addr, server) = http_fixture(
            200,
            r#"{"choices":[{"finish_reason":"stop","message":{"content":"Bonjour."}}]}"#,
        );
        let translator = Translator::Llm(
            Llm::new(
                format!("http://{addr}/v1/chat/completions")
                    .parse()
                    .unwrap(),
                "local-text".into(),
                None,
            )
            .unwrap(),
        );
        let service = Translation::new("zh".into(), "fr".into(), translator).unwrap();
        assert_eq!(service.translate("你好。").await.unwrap().text, "Bonjour.");
        let (_, body) = server.join().unwrap();
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["model"], "local-text");
        assert_eq!(payload["messages"][0]["role"], "system");
        assert!(payload["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("from zh into fr"));
        assert_eq!(
            payload["messages"][1],
            json!({"role":"user", "content":"你好。"})
        );
        assert!(payload.get("modalities").is_none());
        assert!(
            payload.get("reasoning").is_none(),
            "generic local servers may reject OpenRouter extensions"
        );
    }

    #[tokio::test]
    async fn failures_never_return_partial_or_empty_translations() {
        for (status, body) in [
            (429, r#"{"error":"private data"}"#),
            (200, "private data"),
            (200, r#"{"text":null}"#),
            (200, r#"{"text":" \n "}"#),
        ] {
            let (addr, server) = http_fixture(status, body);
            let service = Translation::new(
                "auto".into(),
                "en".into(),
                Translator::http(format!("http://{addr}").parse().unwrap(), None).unwrap(),
            )
            .unwrap();
            let err = service.translate("private source").await.err().unwrap();
            assert!(!format!("{err:#}").contains("private"));
            server.join().unwrap();
        }
        let (addr, server) = http_fixture(
            200,
            r#"{"choices":[{"finish_reason":"length","message":{"content":"partial private translation"}}]}"#,
        );
        let service = Translation::new(
            "auto".into(),
            "en".into(),
            Translator::Llm(
                Llm::new(
                    format!("http://{addr}").parse().unwrap(),
                    "text".into(),
                    None,
                )
                .unwrap(),
            ),
        )
        .unwrap();
        let err = service.translate("private source").await.err().unwrap();
        assert!(err.to_string().contains("翻译达到输出上限"));
        assert!(!err.to_string().contains("private"));
        server.join().unwrap();
    }

    #[tokio::test]
    async fn empty_input_and_oversized_input_do_not_start_a_plugin() {
        let service = Translation::new(
            "auto".into(),
            "en".into(),
            Translator::Command {
                program: "nonexistent-translation-fixture".into(),
                args: vec![],
            },
        )
        .unwrap();
        assert!(service.translate(" \n ").await.unwrap().text.is_empty());
        assert!(service
            .translate(&"x".repeat(MAX_REQUEST + 1))
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("64 KiB"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_receives_json_and_nonzero_exit_is_not_success() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.json");
        for (script, succeeds) in [
            (
                "cat > \"$1\"; printf '{\"text\":\"Hello.\"}'; printf 'fixture' >&2",
                true,
            ),
            (
                "cat > \"$1\"; printf '{\"text\":\"partial\"}'; exit 7",
                false,
            ),
        ] {
            let service = Translation::new(
                "zh".into(),
                "en".into(),
                Translator::Command {
                    program: "/bin/sh".into(),
                    args: vec![
                        "-c".into(),
                        script.into(),
                        "fixture".into(),
                        input.to_str().unwrap().into(),
                    ],
                },
            )
            .unwrap();
            let result = service.translate("你好。").await;
            if succeeds {
                let output = result.unwrap();
                assert_eq!(output.text, "Hello.");
                assert_eq!(output.diagnostics, "fixture");
            } else {
                assert!(result.is_err());
            }
            let request: Value = serde_json::from_slice(&std::fs::read(&input).unwrap()).unwrap();
            assert_eq!(
                request,
                json!({"version":1,"text":"你好。","source_language":"zh","target_language":"en"})
            );
        }
    }
}
