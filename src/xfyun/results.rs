use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, ops::RangeInclusive};

#[derive(Deserialize)]
struct Response {
    code: i32,
    data: Option<Value>,
}

#[derive(Deserialize)]
struct Data {
    status: u8,
    result: Option<Recognition>,
}

#[derive(Deserialize)]
struct Recognition {
    sn: u32,
    pgs: Option<String>,
    rg: Option<[u32; 2]>,
    ws: Vec<Word>,
}

#[derive(Deserialize)]
struct Word {
    cw: Vec<Candidate>,
}

#[derive(Deserialize)]
struct Candidate {
    w: String,
}

struct Segment {
    text: String,
    replaces: Option<RangeInclusive<u32>>,
}

#[derive(Default)]
pub(super) struct Transcript {
    segments: BTreeMap<u32, Segment>,
}

impl Transcript {
    pub(super) fn accept(&mut self, data: &str) -> Result<Option<String>> {
        // Service messages and serde type errors can echo values from the request.
        let response: Response =
            serde_json::from_str(data).map_err(|_| anyhow!("讯飞听写响应格式无效"))?;
        if response.code != 0 {
            bail!(
                "讯飞听写错误 {}，{}",
                response.code,
                service_error(response.code)
            );
        }
        let data: Data = serde_json::from_value(response.data.context("讯飞听写响应缺少 data")?)
            .map_err(|_| anyhow!("讯飞听写结果格式无效"))?;
        ensure!(data.status <= 2, "讯飞听写结果的 status 无效");
        if let Some(result) = data.result {
            let replaces = match result.pgs.as_deref() {
                None | Some("apd") => None,
                Some("rpl") => {
                    let [start, end] = result.rg.context("讯飞听写修正结果缺少 rg")?;
                    ensure!(start <= end && end < result.sn, "讯飞听写修正范围无效");
                    Some(start..=end)
                }
                Some(_) => bail!("讯飞听写结果的 pgs 无效"),
            };
            let text = result
                .ws
                .into_iter()
                .filter_map(|word| word.cw.into_iter().next())
                .map(|candidate| candidate.w)
                .collect();
            self.segments.insert(result.sn, Segment { text, replaces });
        }
        Ok((data.status == 2).then(|| self.text()))
    }

    fn text(&self) -> String {
        // Apply edits in serial order so retransmitted results never revive a replaced segment.
        let mut active = Vec::new();
        for (&sn, segment) in &self.segments {
            if let Some(range) = &segment.replaces {
                active.retain(|(serial, _)| !range.contains(serial));
            }
            active.push((sn, segment.text.as_str()));
        }
        active.into_iter().map(|(_, text)| text).collect()
    }
}

fn service_error(code: i32) -> &'static str {
    match code {
        10005 | 10313 => "请核对 AppID 并确认该应用已开通流式语音听写",
        10010 | 10110 => "请在讯飞控制台核对该应用的听写引擎授权",
        11200 => "请在讯飞控制台核对听写套餐余量、功能授权和有效期",
        11201 => "当日听写调用次数已用完，请检查套餐或次日重试",
        11202 => "听写调用过于频繁，请稍后重试",
        11203 => "听写授权已过期，请检查套餐有效期",
        10014 | 10019 | 10114 | 10200 => "听写会话超时，请分段录音后重试",
        10006 | 10007 | 10043 | 10044 => "请检查上传音频的编码和采样率",
        10009 | 10109 | 10139 | 10160 | 10161 | 10163 | 10165 | 10303 => {
            "请检查听写请求参数和音频帧格式"
        }
        _ => "请根据错误码查询讯飞流式语音听写文档",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn send(transcript: &mut Transcript, status: u8, result: Value) -> Result<Option<String>> {
        transcript
            .accept(&json!({"code": 0, "data": {"status": status, "result": result}}).to_string())
    }

    fn segment(sn: u32, text: &str) -> Value {
        json!({"sn": sn, "ws": [{"cw": [{"w": text}]}]})
    }

    fn correction(sn: u32, range: [u32; 2], text: &str) -> Value {
        let mut value = segment(sn, text);
        value["pgs"] = json!("rpl");
        value["rg"] = json!(range);
        value
    }

    #[test]
    fn ordered_fragments_first_candidates_and_final_punctuation() {
        let mut transcript = Transcript::default();
        let second = json!({"sn": 2, "ls": true, "ws": [
            {"cw":[{"w":"语音"},{"w":"余音"}]}, {"cw":[]}, {"cw":[{"w":"输入"}]}
        ]});
        assert_eq!(send(&mut transcript, 1, second).unwrap(), None);
        send(&mut transcript, 0, segment(1, "是")).unwrap();
        send(&mut transcript, 1, segment(1, "试试")).unwrap();
        assert_eq!(
            send(&mut transcript, 2, segment(3, "。"))
                .unwrap()
                .as_deref(),
            Some("试试语音输入。")
        );
    }

    #[test]
    fn chained_replacements_use_inclusive_serial_ranges_and_ignore_late_duplicates() {
        let mut transcript = Transcript::default();
        let mut start = segment(1, "今天");
        start["pgs"] = json!("apd");
        send(&mut transcript, 0, start).unwrap();
        send(&mut transcript, 1, segment(2, "星")).unwrap();
        send(&mut transcript, 1, segment(3, "期")).unwrap();
        send(&mut transcript, 1, correction(4, [2, 3], "星期一")).unwrap();
        send(&mut transcript, 1, segment(3, "期")).unwrap();
        send(&mut transcript, 1, correction(5, [4, 4], "星期二")).unwrap();
        assert_eq!(
            transcript
                .accept(r#"{"code":0,"data":{"status":2}}"#)
                .unwrap()
                .as_deref(),
            Some("今天星期二")
        );
    }

    #[test]
    fn empty_final_is_a_completed_empty_transcript() {
        assert_eq!(
            send(&mut Transcript::default(), 2, Value::Null)
                .unwrap()
                .as_deref(),
            Some("")
        );
    }

    #[test]
    fn service_errors_report_the_code_without_echoing_cloud_payloads() {
        let data = r#"{"code":11200,"message":"private-test-marker","data":{"status":"private-test-marker"}}"#;
        let error = Transcript::default().accept(data).unwrap_err().to_string();
        assert!(error.contains("11200") && error.contains("套餐"));
        assert!(!error.contains("private-test-marker"));
    }

    #[test]
    fn rejects_invalid_results_without_echoing_field_values() {
        for data in [
            "private-test-marker",
            r#"{"code":0,"data":{"status":"private-test-marker"}}"#,
            r#"{"code":0,"data":{"status":2,"result":{"sn":2,"pgs":"private-test-marker","ws":[]}}}"#,
        ] {
            let error = Transcript::default().accept(data).unwrap_err();
            assert!(!format!("{error:#}").contains("private-test-marker"));
        }
        assert!(send(&mut Transcript::default(), 2, correction(3, [2, 1], "")).is_err());
    }
}
