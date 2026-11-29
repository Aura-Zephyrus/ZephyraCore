//! 音频帧 → 设备输出字节：planar 转交错 + 采样格式归一。
//!
//! `zephyra-video` 的解码帧通常每声道一个平面（Chromium `AudioBuffer` 语义），
//! 也可能是单个交错平面（packed S16/F32）；而 `AudioSink` 的环形缓冲区收的是
//! 交错采样。转换在这里做一次，调用方只管 `sink.write(&bytes)`。
//!
//! 音量**不在这里**乘：`AudioSink` 的设备回调按共享 atomic 缩放，这样改音量
//! 不需要重编码已经写进环形缓冲区的 PCM。

use zephyra_video::{AudioFrame, AudioSampleFormat};

use crate::output::OutputSampleFormat;

/// 把一帧 PCM 转成目标格式的交错字节。
///
/// 不支持的格式（U8 / PlanarU8 / Unknown）返回空向量，调用方（`pump_audio`）跳过即可 ——
/// 绝不返回一整块全零 PCM 混进输出。planar 帧按「每声道一个平面」读取；
/// packed 帧（S16 / F32 非 planar，或平面数少于声道数）从唯一平面按帧交错解出。
pub fn interleave(frame: &AudioFrame, target: OutputSampleFormat) -> Vec<u8> {
    let channels = frame.channels() as usize;
    let frames = frame.frames();
    if channels == 0 || frames == 0 {
        return Vec::new();
    }
    let format = frame.format();
    let bps = format.bytes_per_sample() as usize;
    if bps == 0 || matches!(format, AudioSampleFormat::U8 | AudioSampleFormat::PlanarU8) {
        return Vec::new();
    }
    // 4 字节采样既可能是 S32 也可能是 F32：只看 bps 会把 F32 的 IEEE 位模式
    // 当整数读，声音变成噪声 / 静音。必须带上真实采样格式。
    let is_float = matches!(
        format,
        AudioSampleFormat::F32 | AudioSampleFormat::PlanarF32
    );
    let planes = frame.planes();
    // 非 planar 只有一个交错平面；平面数不足也按 packed 处理，不再整帧丢弃。
    let packed = !format.is_planar() || planes.len() < channels;
    let mut out = Vec::with_capacity(frames * channels * target.bytes_per_sample());
    for i in 0..frames {
        for c in 0..channels {
            let (plane, start) = if packed {
                match planes.first() {
                    Some(p) => (p, (i * channels + c) * bps),
                    None => return Vec::new(),
                }
            } else {
                match planes.get(c) {
                    Some(p) => (p, i * bps),
                    None => return Vec::new(),
                }
            };
            let Some(bytes) = plane.get(start..start + bps) else {
                return Vec::new();
            };
            match target {
                OutputSampleFormat::I16 => {
                    let s = sample_i16(bytes, bps, is_float);
                    out.extend_from_slice(&s.to_le_bytes());
                }
                OutputSampleFormat::F32 => {
                    let s = sample_f32(bytes, bps, is_float);
                    out.extend_from_slice(&s.to_le_bytes());
                }
            }
        }
    }
    out
}

fn sample_i16(bytes: &[u8], bps: usize, is_float: bool) -> i16 {
    match bps {
        2 => i16::from_le_bytes([bytes[0], bytes[1]]),
        4 if is_float => float_to_i16(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        4 => s32_to_i16(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        _ => 0,
    }
}

fn sample_f32(bytes: &[u8], bps: usize, is_float: bool) -> f32 {
    match bps {
        2 => (i16::from_le_bytes([bytes[0], bytes[1]]) as f32) / i16::MAX as f32,
        4 if is_float => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        4 => s32_to_f32(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        _ => 0.0,
    }
}

fn float_to_i16(v: f32) -> i16 {
    if !v.is_finite() {
        return 0;
    }
    (v * 32768.0).clamp(i16::MIN as f32, i16::MAX as f32) as i16
}

fn s32_to_i16(raw: i32) -> i16 {
    // `i32::MIN.abs()` 在 debug 下会溢出 panic；用 f64 的一元负号取满量程。
    let normalized = if raw >= 0 {
        (raw as f64 / i32::MAX as f64) * i16::MAX as f64
    } else {
        // 负半轴用**正的** 32768 作满量程：乘 `i16::MIN` 会把负数翻成正数。
        (raw as f64 / -(i32::MIN as f64)) * -(i16::MIN as f64)
    };
    normalized as i16
}

fn s32_to_f32(raw: i32) -> f32 {
    if raw >= 0 {
        raw as f32 / i32::MAX as f32
    } else {
        raw as f32 / -(i32::MIN as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zephyra_video::AudioSampleFormat;

    fn frame() -> AudioFrame {
        let left = vec![0x00u8, 0x40, 0x00, 0x80];
        let right = vec![0x00u8, 0xc0, 0x00, 0x80];
        AudioFrame::from_planar(
            AudioSampleFormat::PlanarS16,
            2,
            48000,
            vec![left, right],
            2,
            0,
            0,
        )
        .unwrap()
    }

    #[test]
    fn planar_s16_becomes_interleaved_i16() {
        let bytes = interleave(&frame(), OutputSampleFormat::I16);
        assert_eq!(bytes.len(), 2 * 2 * 2);
        assert_eq!(i16::from_le_bytes([bytes[0], bytes[1]]), 0x4000);
        assert_eq!(i16::from_le_bytes([bytes[2], bytes[3]]), -16384);
    }

    #[test]
    fn planar_s16_becomes_interleaved_f32() {
        let bytes = interleave(&frame(), OutputSampleFormat::F32);
        assert_eq!(bytes.len(), 2 * 2 * 4);
        let first = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        assert!((first - 0.5).abs() < 0.01);
    }

    fn f32_frame(values: [f32; 4]) -> AudioFrame {
        // 交错顺序是 (帧0左, 帧0右, 帧1左, 帧1右)，所以平面按隔项取。
        let planes = [0usize, 1]
            .map(|channel| {
                values
                    .iter()
                    .skip(channel)
                    .step_by(2)
                    .flat_map(|v| v.to_le_bytes())
                    .collect::<Vec<u8>>()
            })
            .to_vec();
        AudioFrame::from_planar(AudioSampleFormat::PlanarF32, 2, 48000, planes, 2, 0, 0).unwrap()
    }

    #[test]
    fn planar_f32_bits_are_not_misread_as_i32_when_targeting_i16() {
        let bytes = interleave(
            &f32_frame([0.5, -0.5, 1.5, f32::NAN]),
            OutputSampleFormat::I16,
        );
        assert_eq!(bytes.len(), 4 * 2);
        let samples: Vec<i16> = bytes
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        assert!((samples[0] as i32 - 16384).abs() <= 1, "{:?}", samples);
        assert!((samples[1] as i32 + 16384).abs() <= 1, "{:?}", samples);
        // 超出范围的浮点被夹到满量程，不再是原始 IEEE 位模式被当整数读的噪声。
        assert_eq!(samples[2], i16::MAX);
        assert_eq!(samples[3], 0);
    }

    #[test]
    fn planar_f32_bits_are_passed_through_when_targeting_f32() {
        let values = [0.25f32, -0.75, 1.0, 0.0];
        let bytes = interleave(&f32_frame(values), OutputSampleFormat::F32);
        let got: Vec<f32> = bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert_eq!(got, values);
    }

    #[test]
    fn planar_s32_is_still_normalized_by_full_scale() {
        let l = (i32::MAX / 2).to_le_bytes();
        let r = (i32::MIN / 2).to_le_bytes();
        let frame = AudioFrame::from_planar(
            AudioSampleFormat::PlanarS32,
            2,
            48000,
            vec![l.to_vec(), r.to_vec()],
            1,
            0,
            0,
        )
        .unwrap();
        let bytes = interleave(&frame, OutputSampleFormat::I16);
        let first = i16::from_le_bytes([bytes[0], bytes[1]]);
        let second = i16::from_le_bytes([bytes[2], bytes[3]]);
        assert!((first as i32 - (i16::MAX / 2) as i32).abs() <= 1);
        assert!((second as i32 - (i16::MIN / 2) as i32).abs() <= 1);
    }

    #[test]
    fn unsupported_u8_formats_return_empty_not_zero_pcm() {
        // U8 的 bps=1，旧代码只挡 bps==0，于是排出一整块全零 PCM。
        let packed = AudioFrame::from_planar(
            AudioSampleFormat::U8,
            2,
            48_000,
            vec![vec![128u8; 8]],
            4,
            0,
            0,
        )
        .unwrap();
        assert!(interleave(&packed, OutputSampleFormat::I16).is_empty());
        assert!(interleave(&packed, OutputSampleFormat::F32).is_empty());

        let planar = AudioFrame::from_planar(
            AudioSampleFormat::PlanarU8,
            2,
            48_000,
            vec![vec![128u8; 4], vec![128u8; 4]],
            4,
            0,
            0,
        )
        .unwrap();
        assert!(interleave(&planar, OutputSampleFormat::I16).is_empty());
    }

    #[test]
    fn packed_s16_is_deinterleaved_from_single_plane_without_loss() {
        // packed S16: [L0, R0, L1, R1] 交错放在唯一平面里。
        let samples = [0x4000i16, -0x4000, 0x2000, -0x2000];
        let plane: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let frame = AudioFrame::from_planar(
            AudioSampleFormat::S16,
            2,
            48_000,
            vec![plane.clone()],
            2,
            0,
            0,
        )
        .unwrap();
        let bytes = interleave(&frame, OutputSampleFormat::I16);
        assert_eq!(bytes, plane);
    }

    #[test]
    fn packed_f32_is_deinterleaved_from_single_plane() {
        // packed F32: [L0, R0, L1, R1]，目标 F32 应逐采样原样输出。
        let samples = [0.25f32, -0.75, 0.5, -1.0];
        let plane: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let frame = AudioFrame::from_planar(
            AudioSampleFormat::F32,
            2,
            48_000,
            vec![plane.clone()],
            2,
            0,
            0,
        )
        .unwrap();
        let bytes = interleave(&frame, OutputSampleFormat::F32);
        assert_eq!(bytes, plane);
    }
}
