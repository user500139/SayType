use super::{results::Transcript, signed_url, Credentials};
use anyhow::{anyhow, bail, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::{SinkExt, StreamExt};
use reqwest::Url;
use serde_json::json;
use std::time::Duration;
use tokio::time::{interval, MissedTickBehavior};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{
        protocol::{frame::coding::CloseCode, CloseFrame, WebSocketConfig},
        Error, Message,
    },
};

// 40 ms of mono, 16 kHz, signed 16-bit PCM, per the IAT streaming protocol.
const FRAME_BYTES: usize = 1280;
const FRAME_INTERVAL: Duration = Duration::from_millis(40);

pub(super) async fn recognize(creds: &Credentials, pcm: &[u8]) -> Result<String> {
    recognize_at(&signed_url(creds)?, &creds.app_id, pcm).await
}

async fn recognize_at(url: &Url, app_id: &str, pcm: &[u8]) -> Result<String> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(1024 * 1024))
        .max_frame_size(Some(1024 * 1024));
    let (socket, _) = connect_async_with_config(url.as_str(), Some(config), true)
        .await
        .map_err(|error| match error {
            // The URL contains the signature and API key. Never forward a handshake
            // error, response body or headers to logs or the user.
            Error::Http(response) => {
                anyhow!("讯飞听写握手失败（HTTP {}）", response.status().as_u16())
            }
            Error::Tls(_) => anyhow!("讯飞听写 TLS 连接失败"),
            _ => anyhow!("无法连接讯飞听写服务"),
        })?;
    let (mut outgoing, mut incoming) = socket.split();

    let upload = async {
        let mut ticks = interval(FRAME_INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        for (index, chunk) in pcm.chunks(FRAME_BYTES).enumerate() {
            ticks.tick().await;
            let mut frame = json!({"data": {
                "status": if index == 0 { 0 } else { 1 },
                "format": "audio/L16;rate=16000",
                "encoding": "raw",
                "audio": STANDARD.encode(chunk)
            }});
            if index == 0 {
                frame["common"] = json!({"app_id": app_id});
                frame["business"] = json!({
                    "domain": "iat", "language": "zh_cn", "accent": "mandarin",
                    "dwa": "wpgs", "eos": 10000
                });
            }
            outgoing
                .send(Message::text(frame.to_string()))
                .await
                .map_err(|_| anyhow!("向讯飞发送音频失败"))?;
        }
        outgoing
            .send(Message::text(r#"{"data":{"status":2}}"#))
            .await
            .map_err(|_| anyhow!("向讯飞发送音频结束标记失败"))
    };
    let receive = async {
        let mut transcript = Transcript::default();
        while let Some(message) = incoming.next().await {
            match message.map_err(|_| anyhow!("接收讯飞听写结果失败"))? {
                Message::Text(text) => {
                    if let Some(final_text) = transcript.accept(text.as_str())? {
                        return Ok::<_, anyhow::Error>(final_text);
                    }
                }
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) => break,
                _ => bail!("讯飞返回了非文本识别结果"),
            }
        }
        bail!("讯飞在返回最终识别结果前断开连接")
    };
    tokio::pin!(receive);
    let text = tokio::select! {
        biased;
        sent = upload => {
            sent?;
            receive.await?
        }
        result = &mut receive => {
            result?;
            bail!("讯飞在音频上传完成前结束了识别，请缩短录音或减少长时间停顿")
        }
    };
    let _ = outgoing
        .send(Message::Close(Some(CloseFrame {
            code: CloseCode::Normal,
            reason: "".into(),
        })))
        .await;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::future::Future;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        time::timeout,
    };
    use tokio_tungstenite::{accept_async, WebSocketStream};

    async fn run_fixture<F, Fut>(pcm: &[u8], serve: F) -> Result<String>
    where
        F: FnOnce(WebSocketStream<TcpStream>) -> Fut,
        Fut: Future<Output = ()>,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = Url::parse(&format!("ws://{}/v2/iat", listener.local_addr().unwrap())).unwrap();
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            serve(accept_async(stream).await.unwrap()).await
        };
        timeout(Duration::from_secs(5), async {
            tokio::join!(recognize_at(&url, "fixture-app", pcm), server).0
        })
        .await
        .expect("WebSocket fixture timed out")
    }

    fn reply(status: u8, sn: u8, word: &str) -> Message {
        Message::text(
            json!({
                "code": 0,
                "data": {"status": status, "result": {
                    "sn": sn, "ls": status == 2, "ws": [{"cw": [{"w": word}]}]
                }}
            })
            .to_string(),
        )
    }

    #[tokio::test]
    async fn streams_all_pcm_in_order_and_waits_for_final_result() {
        let pcm: Vec<u8> = (0..(2 * FRAME_BYTES + 18)).map(|i| i as u8).collect();
        let expected = pcm.as_slice();
        let text = run_fixture(&pcm, |mut socket| async move {
            for (index, chunk) in expected.chunks(FRAME_BYTES).enumerate() {
                let message = socket.next().await.unwrap().unwrap();
                let frame: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
                let data = &frame["data"];
                assert_eq!(data["status"], if index == 0 { 0 } else { 1 });
                assert_eq!(data["format"], "audio/L16;rate=16000");
                assert_eq!(data["encoding"], "raw");
                assert_eq!(
                    STANDARD.decode(data["audio"].as_str().unwrap()).unwrap(),
                    chunk
                );
                if index == 0 {
                    assert_eq!(frame["common"]["app_id"], "fixture-app");
                    assert_eq!(frame["business"]["language"], "zh_cn");
                    socket.send(reply(1, 1, "你好")).await.unwrap();
                } else {
                    assert!(frame.get("common").is_none() && frame.get("business").is_none());
                }
            }
            let end = socket.next().await.unwrap().unwrap();
            let frame: Value = serde_json::from_str(end.to_text().unwrap()).unwrap();
            assert_eq!(frame, json!({"data": {"status": 2}}));
            socket.send(reply(2, 2, "！")).await.unwrap();
            assert!(matches!(socket.next().await, Some(Ok(Message::Close(_)))));
        })
        .await
        .unwrap();
        assert_eq!(text, "你好！");
    }

    #[tokio::test]
    async fn refuses_partial_transcript_if_server_finishes_during_upload() {
        let pcm = vec![0; FRAME_BYTES * 100];
        let error = run_fixture(&pcm, |mut socket| async move {
            let _first = socket.next().await.unwrap().unwrap();
            socket.send(reply(2, 1, "片段")).await.unwrap();
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("上传完成前"));
    }

    #[tokio::test]
    async fn close_after_partial_result_reports_failure_without_echoing_reason() {
        let error = run_fixture(&[0, 0], |mut socket| async move {
            let _first = socket.next().await.unwrap().unwrap();
            socket.send(reply(1, 1, "片段")).await.unwrap();
            let _end = socket.next().await.unwrap().unwrap();
            socket
                .close(Some(CloseFrame {
                    code: CloseCode::Normal,
                    reason: "private-close-reason".into(),
                }))
                .await
                .unwrap();
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("最终"));
        assert!(!format!("{error:#}").contains("private-close-reason"));
    }

    #[tokio::test]
    async fn handshake_diagnostics_only_expose_http_status() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = Url::parse(&format!(
            "ws://{}/v2/iat?authorization=fixture-signature",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let reject = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 2048];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            stream.write_all(b"HTTP/1.1 403 Forbidden\r\nX-Debug: private-header\r\nContent-Length: 12\r\n\r\nprivate-body").await.unwrap();
        };
        let (result, ()) = tokio::join!(recognize_at(&url, "fixture-app", &[0, 0]), reject);
        let message = format!("{:#}", result.unwrap_err());
        assert_eq!(message, "讯飞听写握手失败（HTTP 403）");
    }
}
