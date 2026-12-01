use anyhow::{ensure, Context, Result};

// The first 16 bytes of a PCM fmt chunk. Extra format bytes are optional.
const PCM_FORMAT: [u8; 16] = [
    1, 0, 1, 0, // linear PCM, mono
    0x80, 0x3e, 0, 0, // 16,000 samples per second
    0, 0x7d, 0, 0, // 32,000 bytes per second
    2, 0, 16, 0, // 2 bytes per frame, 16 bits per sample
];

pub(crate) fn pcm(wav: &[u8]) -> Result<&[u8]> {
    ensure!(
        wav.len() >= 12 && &wav[..4] == b"RIFF" && &wav[8..12] == b"WAVE",
        "无效的 RIFF/WAVE 音频"
    );
    let size = u32::from_le_bytes(wav[4..8].try_into()?) as usize;
    let riff = wav[8..].get(..size).context("WAV 的 RIFF 数据不完整")?;
    let mut chunks = riff.get(4..).context("无效的 WAV 容器长度")?;
    let mut has_format = false;
    let mut audio = None;
    while !chunks.is_empty() {
        let header = chunks.get(..8).context("WAV 数据块头不完整")?;
        let size = u32::from_le_bytes(header[4..8].try_into()?) as usize;
        let payload = &chunks[8..];
        let data = payload.get(..size).context("WAV 数据块不完整")?;
        match &header[..4] {
            b"fmt " => {
                ensure!(
                    !has_format && data.starts_with(&PCM_FORMAT),
                    "听写需要 16 kHz、16 位、单声道的 PCM WAV"
                );
                has_format = true;
            }
            b"data" => {
                ensure!(audio.is_none(), "WAV 含多个音频数据块");
                ensure!(data.len().is_multiple_of(2), "WAV 缺少完整的 PCM 采样");
                audio = Some(data);
            }
            _ => {}
        }
        // Odd-sized RIFF chunks have one pad byte outside their declared length.
        chunks = payload[size..]
            .get(size % 2..)
            .context("WAV 数据块缺少填充字节")?;
    }
    ensure!(has_format, "WAV 缺少格式块");
    audio.context("WAV 缺少音频数据块")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = b"RIFF\0\0\0\0WAVE".to_vec();
        for (name, data) in chunks {
            out.extend_from_slice(*name);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
            if data.len() % 2 == 1 {
                out.push(0);
            }
        }
        let size = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&size.to_le_bytes());
        out
    }

    #[test]
    fn extracts_pcm_with_odd_padded_metadata_and_extended_format() {
        let mut format = PCM_FORMAT.to_vec();
        format.extend_from_slice(&[0, 0]);
        let samples = [0xfe, 0xff, 1, 0];
        let recording = wav(&[
            (b"JUNK", &[1]),
            (b"fmt ", &format),
            (b"data", &samples),
            (b"LIST", &[2, 3]),
        ]);
        assert_eq!(pcm(&recording).unwrap(), samples);
    }

    #[test]
    fn rejects_missing_truncated_or_incompatible_audio() {
        let mut format = PCM_FORMAT;
        for offset in [0, 2, 4, 8, 12, 14] {
            format[offset] ^= 1;
            assert!(pcm(&wav(&[(b"fmt ", &format), (b"data", &[1, 0])])).is_err());
            format[offset] ^= 1;
        }
        assert!(pcm(&wav(&[(b"data", &[1, 0])])).is_err());
        assert!(pcm(&wav(&[(b"fmt ", &format)])).is_err());
        assert!(pcm(&wav(&[(b"fmt ", &format), (b"data", &[1])])).is_err());
        let mut recording = wav(&[(b"fmt ", &format), (b"data", &[1, 0])]);
        for end in 0..recording.len() {
            assert!(pcm(&recording[..end]).is_err());
        }
        recording[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(pcm(&recording).is_err());
    }
}
