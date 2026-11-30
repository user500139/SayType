mod audio;
mod results;
mod transport;

use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use hmac::{Hmac, Mac};
use reqwest::Url;
use serde::Deserialize;
use sha2::Sha256;
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const HOST: &str = "iat-api.xfyun.cn";
const PATH: &str = "/v2/iat";
// The server allows at most 60 seconds per connection. Leave a separate budget
// for the TLS handshake and final response while sending each segment at real time.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(75);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    app_id: String,
    api_key: String,
    api_secret: String,
}

impl Credentials {
    fn local_path() -> Result<PathBuf> {
        #[cfg(target_os = "macos")]
        let dir = PathBuf::from(env::var_os("HOME").context("缺少 HOME 环境变量")?)
            .join("Library/Application Support");
        #[cfg(windows)]
        let dir = PathBuf::from(env::var_os("LOCALAPPDATA").context("缺少 LOCALAPPDATA 环境变量")?);
        Ok(dir.join("SayType").join("xfyun.json"))
    }

    fn read(path: &Path) -> Result<Self> {
        let bytes =
            fs::read(path).with_context(|| format!("无法读取讯飞凭据文件 {}", path.display()))?;
        // Raw serde errors can include unrecognized keys and user-provided values.
        let creds: Self = serde_json::from_slice(&bytes).map_err(|_| {
            anyhow!("讯飞凭据文件需要 app_id、api_key 和 api_secret 三个字符串字段")
        })?;
        for value in [&creds.app_id, &creds.api_key, &creds.api_secret] {
            ensure!(
                !value.is_empty()
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\'),
                "讯飞凭据字段为空或包含无效字符"
            );
        }
        Ok(creds)
    }
}

fn signed_url(creds: &Credentials) -> Result<Url> {
    let date = httpdate::fmt_http_date(SystemTime::now());
    sign_at(creds, &date)
}

fn sign_at(creds: &Credentials, date: &str) -> Result<Url> {
    let mut hmac = Hmac::<Sha256>::new_from_slice(creds.api_secret.as_bytes())
        .map_err(|_| anyhow!("无法初始化讯飞签名"))?;
    hmac.update(format!("host: {HOST}\ndate: {date}\nGET {PATH} HTTP/1.1").as_bytes());
    let signature = STANDARD.encode(hmac.finalize().into_bytes());
    let auth = format!(
        r#"api_key="{}", algorithm="hmac-sha256", headers="host date request-line", signature="{signature}""#,
        creds.api_key
    );
    let mut url = Url::parse(&format!("wss://{HOST}{PATH}"))?;
    url.query_pairs_mut()
        .append_pair("authorization", &STANDARD.encode(auth))
        .append_pair("date", date)
        .append_pair("host", HOST);
    Ok(url)
}

pub(crate) async fn transcribe(wav: &[u8]) -> Result<String> {
    let pcm = audio::pcm(wav)?;
    let creds = Credentials::read(&Credentials::local_path()?)?;
    let mut text = String::new();
    for (index, part) in audio::segments(pcm).enumerate() {
        let segment = tokio::time::timeout(REQUEST_TIMEOUT, transport::recognize(&creds, part))
            .await
            .context("讯飞听写连接或识别超时")?
            .with_context(|| format!("讯飞听写第 {} 段失败", index + 1))?;
        text.push_str(&segment);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_time_signature_matches_independent_hmac_vector() {
        let creds = Credentials {
            app_id: "test-app".into(),
            api_key: "unit-key".into(),
            api_secret: "unit-secret".into(),
        };
        let date = "Wed, 10 Jul 2019 07:35:43 GMT";
        let url = sign_at(&creds, date).unwrap();
        assert_eq!(url.scheme(), "wss");
        assert_eq!(url.host_str(), Some(HOST));
        let fields: std::collections::HashMap<_, _> = url.query_pairs().collect();
        let raw = String::from_utf8(STANDARD.decode(fields["authorization"].as_bytes()).unwrap())
            .unwrap();
        assert_eq!(fields["date"], date);
        assert_eq!(fields["host"], HOST);
        assert_eq!(
            raw,
            r#"api_key="unit-key", algorithm="hmac-sha256", headers="host date request-line", signature="o4D7NjlJvfQxFTs16DZM1QbeS7Dy1BnlV3Dielhs2CM=""#
        );
    }

    #[test]
    fn errors_reading_invalid_credentials_do_not_echo_data() {
        let dir = tempfile::tempdir().unwrap();
        let test_file = dir.path().join("test.json");
        fs::write(&test_file, br#"{"private-fixture-value":5}"#).unwrap();
        let error = Credentials::read(&test_file).err().unwrap();
        assert!(!format!("{error:#}").contains("private-fixture-value"));
    }

    #[tokio::test]
    #[ignore = "contacts the official service using local credentials and the explicitly supplied test WAV"]
    async fn live_xfyun_wav() -> Result<()> {
        let file =
            env::var_os("SAYTYPE_XFYUN_TEST_WAV").context("请指定用于在线测试的 WAV 文件")?;
        let wav = fs::read(file)?;
        let result = crate::provider::Provider::Xfyun.transcribe(wav).await?;
        ensure!(!result.text.trim().is_empty(), "测试音频未返回文字");
        println!("在线测试音频识别结果: {}", result.text);
        Ok(())
    }
}
