mod xfyun;

use crate::plugins::{
    http_client_builder, llm::Llm, run_command, Output, CALL_TIMEOUT, MAX_RESPONSE,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use reqwest::{
    header::{ACCEPT, CONTENT_TYPE},
    Client, Url,
};
use serde::Deserialize;

#[derive(Clone)]
pub enum Provider {
    Xfyun,
    Llm(Llm),
    Http {
        client: Client,
        url: Url,
        token: Option<String>,
    },
    Command {
        program: String,
        args: Vec<String>,
    },
}

#[derive(Deserialize)]
struct Transcript {
    text: String,
}

impl Provider {
    pub fn http(url: Url, token: Option<String>) -> Result<Self> {
        let client = http_client_builder().build()?;
        Ok(Self::Http { client, url, token })
    }

    pub async fn transcribe(&self, wav: Vec<u8>) -> Result<Output> {
        let (body, diagnostics) = match self {
            Self::Llm(model) => {
                return Ok(Output {
                    text: model.transcribe(&wav).await?,
                    diagnostics: String::new(),
                });
            }
            Self::Xfyun => {
                return Ok(Output {
                    text: xfyun::transcribe(&wav).await?,
                    diagnostics: String::new(),
                })
            }
            Self::Http { client, url, token } => {
                let mut request = client
                    .post(url.clone())
                    .header(CONTENT_TYPE, "audio/wav")
                    .header(ACCEPT, "application/json")
                    .body(wav);
                if let Some(token) = token {
                    request = request.bearer_auth(token);
                }
                let mut response = request
                    .send()
                    .await
                    .map_err(|e| e.without_url())
                    .context("请求识别服务失败")?;
                let status = response.status();
                let mut body = Vec::new();
                while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
                    ensure!(chunk.len() <= MAX_RESPONSE - body.len(), "插件响应过大");
                    body.extend_from_slice(&chunk);
                }
                if status != reqwest::StatusCode::OK {
                    let reason = serde_json::from_slice::<serde_json::Value>(&body)
                        .ok()
                        .and_then(|v| {
                            v.get("error")?
                                .as_str()
                                .map(|s| s.chars().take(512).collect::<String>())
                        })
                        .unwrap_or_default();
                    bail!("识别服务 HTTP {status} {reason}");
                }
                (body, String::new())
            }
            Self::Command { program, args } => {
                tokio::time::timeout(CALL_TIMEOUT, run_command(program, args, wav))
                    .await
                    .context("语音插件调用超时")??
            }
        };
        let result: Transcript = serde_json::from_slice(&body)
            .map_err(|e| anyhow!("插件响应应为含 text 字符串的 JSON: {e} {diagnostics}"))?;
        Ok(Output {
            text: result.text,
            diagnostics,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::http_fixture;
    #[tokio::test]
    async fn http_wav_headers_bearer_and_unicode_result() {
        let (addr, server) = http_fixture(200, r#"{"text":"你好，世界"}"#);
        let api = Provider::http(
            format!("http://{addr}/dictate").parse().unwrap(),
            Some("test-token".into()),
        )
        .unwrap();
        let wav = b"RIFF-fixture".to_vec();
        let reply = api.transcribe(wav.clone()).await.unwrap();
        assert_eq!(reply.text, "你好，世界");
        let (head, body) = server.join().unwrap();
        assert!(head.starts_with("POST /dictate HTTP/1.1"));
        assert!(head
            .to_lowercase()
            .contains("authorization: bearer test-token"));
        assert!(head.to_lowercase().contains("content-type: audio/wav"));
        assert_eq!(body, wav);
    }

    #[tokio::test]
    async fn http_surfaces_error_and_malformed_success() {
        for (status, data, expected) in [(503, r#"{"error":"busy"}"#, "busy"), (200, "{}", "text")]
        {
            let (addr, server) = http_fixture(status, data);
            let api = Provider::http(format!("http://{addr}/").parse().unwrap(), None).unwrap();
            let err = api.transcribe(vec![0]).await.err().unwrap();
            assert!(err.to_string().contains(expected));
            server.join().unwrap();
        }
    }

    #[tokio::test]
    async fn command_drains_stdin_reads_stdout_and_captures_stderr() {
        #[cfg(unix)]
        let (program, args) = ("/bin/sh", vec!["-c", "count=$(wc -c); test \"$((count))\" = 150000 || exit 7; echo fixture >&2; echo '{\"text\":\"ok\"}'"]);
        #[cfg(windows)]
        let fixture_dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let script = fixture_dir.path().join("read-audio.cmd");
        #[cfg(windows)]
        let (program, args) = {
            // Use the system command interpreter without requiring PowerShell or a model.
            std::fs::write(&script, b"@echo off\r\nfind \"abcd\" >nul\r\nif errorlevel 1 exit /b 7\r\n1>&2 echo fixture\r\necho {\"text\":\"ok\"}\r\nexit /b 0\r\n").unwrap();
            ("cmd.exe", vec!["/d", "/q", "/c", script.to_str().unwrap()])
        };
        let provider = Provider::Command {
            program: program.into(),
            args: args.into_iter().map(String::from).collect(),
        };
        let output = provider.transcribe(b"abcd\n".repeat(30000)).await.unwrap();
        assert_eq!(output.text, "ok");
        assert_eq!(output.diagnostics, "fixture");
    }
}
