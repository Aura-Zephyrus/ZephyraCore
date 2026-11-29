//! 音频输出：把解码后的 PCM 帧送到系统音频设备。
//!
//! 使用 `cpal` 屏蔽 WASAPI / ALSA / CoreAudio 差异。设备输出格式固定为
//! `f32` 或 `i16`，由 constructing 时选择；解码器的 PlanarS16 / PlanarF32 /
//! PlanarS32 由调用方转换为交错格式后送入。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::Stream;

use crate::error::{MediaError, Result};

/// 音量以位模式存进 atomic（设备回调在音频线程里读，不能用锁）。
pub type VolumeHandle = Arc<AtomicU32>;

/// 把音量规范到 0..=1。NaN / 负数 / -Inf → 0（静音），+Inf / 大于 1 → 1。
/// `f32::clamp` 遇到 NaN 会原样返回，设备回调读到 NaN 就会输出 NaN PCM。
fn sanitize_volume(volume: f32) -> f32 {
    if volume.is_nan() || volume < 0.0 {
        0.0
    } else if !volume.is_finite() || volume > 1.0 {
        1.0
    } else {
        volume
    }
}

/// `f32` 音量 → 可原子存取的位模式。
pub fn volume_bits(volume: f32) -> u32 {
    u32::from_ne_bytes(sanitize_volume(volume).to_ne_bytes())
}

/// 位模式 → `f32` 音量（回调读到的原始位可能是 NaN，必须在这里也过滤）。
pub fn bits_volume(bits: u32) -> f32 {
    sanitize_volume(f32::from_ne_bytes(bits.to_ne_bytes()))
}

/// 输出格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputSampleFormat {
    I16,
    F32,
}

impl OutputSampleFormat {
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::F32 => 4,
        }
    }
}

/// 环形缓冲容量（以帧为单位）。256 帧只有几毫秒，一帧解码稍慢就会满，
/// 满出的 PCM 被 `RingBuffer::write` 截断后调用方如果不补写就是静音丢采样。
const RING_FRAMES: usize = 1024;

/// 音频设备输出。
pub struct AudioSink {
    _stream: Stream,
    /// 设备回调读取的环形缓冲区（交错采样，字节）。
    ring: Arc<RingBuffer>,
    bytes_per_frame: u32,
    volume: Arc<AtomicU32>,
}

impl AudioSink {
    /// 打开默认输出设备。
    pub fn open(sample_rate: u32, channels: u16, format: OutputSampleFormat) -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| MediaError::Platform("no default audio output device".into()))?;

        // 不做 supported_output_configs() 预检：cpal 0.15.3 的 WASAPI 实现里
        // 每次调用都会泄漏一小块 COM 枚举资源（实测 ~2.6KB/次，2000 次后
        // pagefile +5MB）。而 build_output_stream 本身就会校验配置并在不支持时
        // 返回错误 —— 调用方 MediaPlayer::open 已经做了 F32→I16→降级的尝试，
        // 预检是多余的。去掉它既堵住泄漏，又让"设备到底支持什么"由真正的
        // 构建调用来裁决（比枚举结果更准）。
        let config = cpal::StreamConfig {
            channels,
            sample_rate: cpal::SampleRate(sample_rate),
            buffer_size: cpal::BufferSize::Default,
        };

        let bytes_per_sample = if format == OutputSampleFormat::F32 {
            4
        } else {
            2
        };
        let bytes_per_frame = channels as u32 * bytes_per_sample;
        let ring = Arc::new(RingBuffer::new(bytes_per_frame as usize * RING_FRAMES));
        let volume = Arc::new(AtomicU32::new(u32::from_ne_bytes(1.0f32.to_ne_bytes())));

        let ring_for_callback = Arc::clone(&ring);
        let vol_for_callback = Arc::clone(&volume);
        let channels_usize = channels as usize;

        let err_fn = |e| eprintln!("audio output error: {e}");
        let stream = match format {
            OutputSampleFormat::I16 => device.build_output_stream(
                &config,
                move |data: &mut [i16], _| {
                    let vol = bits_volume(vol_for_callback.load(Ordering::Relaxed));
                    let mut buf = [0u8; 8];
                    for frame in data.chunks_exact_mut(channels_usize) {
                        for sample in frame.iter_mut() {
                            if ring_for_callback.read_exact(&mut buf[..2]) {
                                let v = i16::from_ne_bytes([buf[0], buf[1]]);
                                *sample = (v as f32 * vol) as i16;
                            } else {
                                *sample = 0;
                            }
                        }
                    }
                },
                err_fn,
                None,
            ),
            OutputSampleFormat::F32 => device.build_output_stream(
                &config,
                move |data: &mut [f32], _| {
                    let vol = bits_volume(vol_for_callback.load(Ordering::Relaxed));
                    let mut buf = [0u8; 4];
                    for frame in data.chunks_exact_mut(channels_usize) {
                        for sample in frame.iter_mut() {
                            if ring_for_callback.read_exact(&mut buf[..4]) {
                                let v = f32::from_ne_bytes(buf[0..4].try_into().unwrap());
                                *sample = v * vol;
                            } else {
                                *sample = 0.0;
                            }
                        }
                    }
                },
                err_fn,
                None,
            ),
        }
        .map_err(|e| MediaError::Platform(format!("build output stream: {e}")))?;

        stream
            .play()
            .map_err(|e| MediaError::Platform(format!("play audio stream: {e}")))?;

        Ok(Self {
            _stream: stream,
            ring,
            bytes_per_frame,
            volume,
        })
    }

    /// 写入交错 PCM 字节（格式与 `open` 时一致），返回本次写入的字节数。
    /// 环形缓冲满时返回值会小于 `pcm.len()` —— 调用方要么补写，要么报告，
    /// 不能像旧代码那样把返回值丢掉（那等于静默丢 PCM）。
    pub fn write(&self, pcm: &[u8]) -> usize {
        match write_all_bytes(&self.ring, pcm) {
            Ok(()) => pcm.len(),
            Err(written) => written,
        }
    }

    /// 写满整块 PCM；缓冲满而写不完时返回 `Err(已写入字节数)`。
    pub fn write_all(&self, pcm: &[u8]) -> std::result::Result<(), usize> {
        write_all_bytes(&self.ring, pcm)
    }

    pub fn bytes_per_frame(&self) -> u32 {
        self.bytes_per_frame
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume.store(volume_bits(volume), Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        bits_volume(self.volume.load(Ordering::Relaxed))
    }

    /// 设备回调读的那一份共享音量。宿主持有它即可在播放中改音量，不需要锁。
    pub fn volume_handle(&self) -> VolumeHandle {
        Arc::clone(&self.volume)
    }

    /// 丢弃所有未播放的数据。
    pub fn clear(&self) {
        self.ring.clear();
    }
}

/// 把整块 PCM 写进环形缓冲：部分写入时从剩余处继续，直到写全或一点也写不进去。
///
/// `Ok(())` = 全部写入；`Err(n)` = 只写入了前 `n` 个字节，环形缓冲满（或锁中毒）。
/// 绝不把返回值静默丢掉 —— 那是旧实现丢 PCM 的根因。
fn write_all_bytes(ring: &RingBuffer, pcm: &[u8]) -> std::result::Result<(), usize> {
    let mut written = 0;
    while written < pcm.len() {
        let n = ring.write(&pcm[written..]);
        if n == 0 {
            return Err(written);
        }
        written += n;
    }
    Ok(())
}

/// 简单的环形字节缓冲（音频线程读，解码线程写）。
struct RingBuffer {
    inner: Mutex<RingInner>,
}

struct RingInner {
    buf: Vec<u8>,
    read: usize,
    write: usize,
    /// 已用字节数。不能靠 `read == write` 判断空：写满时也相等，
    /// 旧代码把「满」当成「空」，于是继续覆盖未播放的数据（静音丢 PCM）。
    len: usize,
}

impl RingBuffer {
    fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(RingInner {
                buf: vec![0u8; capacity],
                read: 0,
                write: 0,
                len: 0,
            }),
        }
    }

    fn write(&self, data: &[u8]) -> usize {
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        let cap = inner.buf.len();
        let n = data.len().min(cap - inner.len);
        for &b in &data[..n] {
            let w = inner.write;
            inner.buf[w] = b;
            inner.write = (w + 1) % cap;
        }
        inner.len += n;
        n
    }

    fn read_exact(&self, out: &mut [u8]) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        let cap = inner.buf.len();
        if inner.len < out.len() {
            return false;
        }
        for b in out.iter_mut() {
            *b = inner.buf[inner.read];
            inner.read = (inner.read + 1) % cap;
        }
        inner.len -= out.len();
        true
    }

    fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.read = inner.write;
            inner.len = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_wraps() {
        let r = RingBuffer::new(8);
        assert_eq!(r.write(&[1, 2, 3]), 3);
        let mut out = [0u8; 3];
        assert!(r.read_exact(&mut out));
        assert_eq!(out, [1, 2, 3]);
        assert_eq!(r.write(&[4, 5, 6, 7, 8, 9, 10]), 7);
        let mut out2 = [0u8; 7];
        assert!(r.read_exact(&mut out2));
        assert_eq!(out2, [4, 5, 6, 7, 8, 9, 10]);
    }

    #[test]
    fn write_all_bytes_retries_partial_writes() {
        let r = RingBuffer::new(16);
        // 先占 6 字节，接着要写 12 字节：第一次只能进 10 字节，补写后剩 2 字节写不进。
        assert_eq!(r.write(&[1; 6]), 6);
        assert_eq!(write_all_bytes(&r, &[2; 12]), Err(10));
        let mut out = [0u8; 16];
        assert!(r.read_exact(&mut out));
        assert_eq!(&out[..6], &[1; 6]);
        assert_eq!(&out[6..], &[2; 10]);
        // 腾空后整块写入必须成功。
        assert_eq!(write_all_bytes(&r, &[3; 16]), Ok(()));
    }

    #[test]
    fn write_all_bytes_empty_is_success() {
        let r = RingBuffer::new(4);
        assert_eq!(write_all_bytes(&r, &[]), Ok(()));
        assert_eq!(write_all_bytes(&r, &[9; 4]), Ok(()));
        assert_eq!(write_all_bytes(&r, &[9]), Err(0));
    }

    #[test]
    fn volume_bits_clamps_both_ends() {
        // 上/下溢与无穷都被夹到 0/1 的位模式上。
        assert_eq!(volume_bits(-1.0), volume_bits(0.0));
        assert_eq!(volume_bits(f32::NEG_INFINITY), volume_bits(0.0));
        assert_eq!(volume_bits(1.5), volume_bits(1.0));
        assert_eq!(volume_bits(f32::INFINITY), volume_bits(1.0));
        // 边界本身是精确的 IEEE 位模式。
        assert_eq!(volume_bits(0.0), 0.0f32.to_bits());
        assert_eq!(volume_bits(1.0), 1.0f32.to_bits());
    }

    #[test]
    fn volume_bits_bits_volume_roundtrip_representative_values() {
        for v in [0.0f32, 0.1, 0.25, 1.0 / 3.0, 0.5, 0.75, 0.9, 1.0] {
            assert_eq!(bits_volume(volume_bits(v)), v, "v={v}");
        }
    }

    #[test]
    fn bits_volume_sanitizes_nan_infinity_and_out_of_range_bits() {
        assert_eq!(bits_volume(0.5f32.to_bits()), 0.5);
        assert_eq!(bits_volume((-2.0f32).to_bits()), 0.0);
        assert_eq!(bits_volume(9.0f32.to_bits()), 1.0);
        // 旧行为的钉子：NaN 会活着穿过 clamp；现在回调读到 NaN 位也必须是静音。
        assert_eq!(bits_volume(f32::NAN.to_bits()), 0.0);
        assert_eq!(bits_volume(volume_bits(f32::NAN)), 0.0);
        assert_eq!(bits_volume(f32::INFINITY.to_bits()), 1.0);
        assert_eq!(bits_volume(f32::NEG_INFINITY.to_bits()), 0.0);
    }

    #[test]
    fn volume_bits_sanitizes_nan_infinity_and_negative() {
        assert_eq!(volume_bits(f32::NAN), 0.0f32.to_bits());
        assert_eq!(volume_bits(-1.0), 0.0f32.to_bits());
        assert_eq!(volume_bits(f32::NEG_INFINITY), 0.0f32.to_bits());
        assert_eq!(volume_bits(f32::INFINITY), 1.0f32.to_bits());
        assert_eq!(volume_bits(2.0), 1.0f32.to_bits());
        assert_eq!(volume_bits(0.5), 0.5f32.to_bits());
    }

    #[test]
    fn callback_raw_volume_read_never_yields_nan() {
        // vol_for_callback 直接 load atomic 的原始位；sanitize 必须在读取处生效。
        let vol = Arc::new(AtomicU32::new(f32::NAN.to_bits()));
        assert_eq!(bits_volume(vol.load(Ordering::Relaxed)), 0.0);
        vol.store(
            u32::from_ne_bytes((-3.0f32).to_ne_bytes()),
            Ordering::Relaxed,
        );
        assert_eq!(bits_volume(vol.load(Ordering::Relaxed)), 0.0);
        vol.store(u32::from_ne_bytes(7.0f32.to_ne_bytes()), Ordering::Relaxed);
        assert_eq!(bits_volume(vol.load(Ordering::Relaxed)), 1.0);
    }
}
