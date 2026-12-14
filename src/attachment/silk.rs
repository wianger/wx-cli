//! 微信语音（腾讯版 SILK v3）转成普通播放器能放的 wav。

use anyhow::{bail, Context, Result};
use std::ffi::{c_int, c_void};

const SAMPLE_RATE: i32 = 24_000;
/// 一帧最多 20 ms
const MAX_FRAME: usize = SAMPLE_RATE as usize / 50;

/// vendor/silk/SKP_Silk_control.h 的 SKP_SILK_SDK_DecControlStruct
#[repr(C)]
struct DecControl {
    sample_rate: i32,
    frame_size: c_int,
    frames_per_packet: c_int,
    more_internal_frames: c_int,
    in_band_fec_offset: c_int,
}

unsafe extern "C" {
    fn SKP_Silk_SDK_Get_Decoder_Size(size: *mut i32) -> c_int;
    fn SKP_Silk_SDK_InitDecoder(state: *mut c_void) -> c_int;
    fn SKP_Silk_SDK_Decode(
        state: *mut c_void,
        control: *mut DecControl,
        lost: c_int,
        input: *const u8,
        input_len: c_int,
        samples: *mut i16,
        samples_len: *mut i16,
    ) -> c_int;
}

pub fn to_wav(silk: &[u8]) -> Result<Vec<u8>> {
    Ok(wav(&decode(silk)?))
}

fn decode(silk: &[u8]) -> Result<Vec<i16>> {
    let mut rest = silk
        .strip_prefix(b"\x02")
        .unwrap_or(silk)
        .strip_prefix(b"#!SILK_V3")
        .context("不是 SILK 语音")?;

    let mut size = 0;
    // SAFETY: 写入一个 i32
    if unsafe { SKP_Silk_SDK_Get_Decoder_Size(&mut size) } != 0 {
        bail!("SILK 解码器初始化失败");
    }
    // 用 u64 保证对齐
    let mut state = vec![0u64; (size as usize).div_ceil(8)];
    let state = state.as_mut_ptr().cast::<c_void>();
    // SAFETY: state 的大小由解码器给出
    if unsafe { SKP_Silk_SDK_InitDecoder(state) } != 0 {
        bail!("SILK 解码器初始化失败");
    }
    let mut control = DecControl {
        sample_rate: SAMPLE_RATE,
        frame_size: 0,
        frames_per_packet: 1,
        more_internal_frames: 0,
        in_band_fec_offset: 0,
    };

    let mut pcm = Vec::new();
    // 每包：2 字节长度（小端）+ 数据；负数表示结束
    while let Some((len, data)) = rest.split_first_chunk::<2>() {
        let Ok(len) = usize::try_from(i16::from_le_bytes(*len)) else {
            break;
        };
        if len == 0 || len > data.len() {
            break;
        }
        let (packet, next) = data.split_at(len);
        rest = next;
        loop {
            let mut frame = [0i16; MAX_FRAME];
            let mut samples = MAX_FRAME as i16;
            // SAFETY: packet 和 frame 的长度都如实传入，frame 放得下 24 kHz 的一帧
            let code = unsafe {
                SKP_Silk_SDK_Decode(
                    state,
                    &mut control,
                    0,
                    packet.as_ptr(),
                    packet.len() as c_int,
                    frame.as_mut_ptr(),
                    &mut samples,
                )
            };
            if code != 0 {
                bail!("SILK 解码失败（{}）", code);
            }
            pcm.extend_from_slice(&frame[..(samples.max(0) as usize).min(MAX_FRAME)]);
            if control.more_internal_frames == 0 {
                break;
            }
        }
    }
    if pcm.is_empty() {
        bail!("语音是空的");
    }
    Ok(pcm)
}

/// 单声道 16 位 PCM 加上 wav 文件头。
fn wav(pcm: &[i16]) -> Vec<u8> {
    let data_len = pcm.len() as u32 * 2;
    let rate = SAMPLE_RATE as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend(b"RIFF");
    out.extend((36 + data_len).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // PCM
    out.extend(1u16.to_le_bytes()); // 单声道
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data_len.to_le_bytes());
    out.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_one_second_of_wechat_voice() {
        // 1 秒 440 Hz 正弦波，用 SILK SDK 编码，带腾讯前缀
        let wav = to_wav(include_bytes!("testdata/tone.silk")).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        let pcm: Vec<i16> = wav[44..]
            .as_chunks::<2>().0.iter()
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        assert_eq!(pcm.len(), SAMPLE_RATE as usize);
        // 过零次数 ≈ 2 × 频率
        let crossings = pcm.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
        assert!((860..=900).contains(&crossings), "{crossings}");
    }

    #[test]
    fn rejects_other_data() {
        assert!(to_wav(b"RIFF").is_err());
        assert!(to_wav(b"\x02#!SILK_V3").is_err());
    }
}
