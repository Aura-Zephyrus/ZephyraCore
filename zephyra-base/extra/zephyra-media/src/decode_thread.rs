//! 解码线程：从 demux 得到的包列表里挑出对应轨道，逐包解码并送进队列。
//!
//! 队列是 `sync_channel`（有界）：满了就阻塞，杜绝整段视频解出来堆在内存里。
//! 阻塞期间仍周期性收命令 / 看停止标志，所以 seek 不会被背压卡死，Drop 也不会挂住。

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "video")]
use zephyra_video::{
    AlphaMode, DecoderBuffer, Rect, Size, VideoCodec, VideoDecoder, VideoDecoderConfig,
};

#[cfg(feature = "audio")]
use crate::demux::audio_codec_from;
#[cfg(feature = "video")]
use crate::demux::video_codec_from;
use crate::demux::MediaPacket;
use crate::pipeline::{is_stop, Command, MediaTrackInfo, Stamped};

#[cfg(all(feature = "audio", feature = "aac"))]
use symphonia::core::audio::{AudioBufferRef, Channels, Layout, SignalSpec};
#[cfg(all(feature = "audio", feature = "aac"))]
use zephyra_video::{AudioFrame, AudioSampleFormat};

/// 解码线程累积的控制状态。`seek` 覆盖旧目标，多个命令只保留最后一次意图。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ControlState {
    /// 尚未消费的 seek 目标。`Some(0)` 也用来表示 Reset（从头解）。
    seek_us: Option<i64>,
    /// 解码器需要重置（seek / reset 都置位）。
    reset: bool,
    /// 暂停期间停止解码：已经解出的帧也不能再送进队列。
    paused: bool,
    /// 当前帧代数，来自玩家下发的 Command。
    epoch: u64,
}

/// 消费当前所有命令。后来者覆盖前者：连续两次 seek 以最后一次为准。
fn take_commands(cmd_rx: &Receiver<Command>, state: &mut ControlState) {
    while let Ok(cmd) = cmd_rx.try_recv() {
        match cmd {
            Command::Seek { media_us, epoch } => {
                state.seek_us = Some(media_us);
                state.reset = true;
                // Seek 保留暂停状态（与 PresentationClock::seek 一致）。
                state.epoch = epoch;
            }
            Command::Reset { epoch } => {
                state.seek_us = Some(0);
                state.reset = true;
                state.paused = false;
                state.epoch = epoch;
            }
            Command::Pause { epoch } => {
                state.paused = true;
                // 暂停瞬间解出的帧属于旧代次，恢复后由播放器按 epoch 丢弃。
                state.epoch = epoch;
            }
            Command::Resume { epoch } => {
                state.paused = false;
                state.epoch = epoch;
            }
        }
    }
}

/// 找到本轨第一个 PTS ≥ `target_us` 的包；没有则返回 `len`（流尾）。
fn seek_start_index(packets: &[MediaPacket], track_id: u32, target_us: i64) -> usize {
    packets
        .iter()
        .position(|p| p.track_id == track_id && p.pts_us >= target_us)
        .unwrap_or(packets.len())
}

/// 把一帧送进有界队列。队列满时每 20ms 醒来一次：检查停止标志、继续收命令。
/// 用 `try_send` + 短睡眠而不是阻塞 `send`：后者在宿主停止取帧时会把 Drop 挂死。
///
/// 返回 `false` 表示线程该退出（停止或接收端已断开）；`true` 表示可以继续解下一帧。
/// 等待期间若来了新的 seek/reset，这一帧属于旧代次，直接丢弃不占队列。
fn send_frame<T>(
    tx: &SyncSender<Stamped<T>>,
    frame: T,
    epoch: u64,
    stop: &Arc<AtomicBool>,
    cmd_rx: &Receiver<Command>,
    control: &mut ControlState,
) -> bool {
    let mut pending = Some(Stamped { epoch, frame });
    loop {
        if is_stop(stop) {
            return false;
        }
        take_commands(cmd_rx, control);
        if control.paused {
            // 暂停后解出的这一帧不能进队列，否则恢复时会先响一声暂停前的声音。
            return true;
        }
        if control.seek_us.is_some() {
            return true;
        }
        let msg = pending.take().expect("pending frame always present");
        match tx.try_send(msg) {
            Ok(()) => return true,
            Err(TrySendError::Full(msg)) => {
                pending = Some(msg);
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(TrySendError::Disconnected(_)) => return false,
        }
    }
}

/// 把一批帧（包括流结束冲刷出来的尾帧）送进队列。
/// 返回 `false` 表示线程该退出；暂停 / seek 到达时帧由 `send_frame` 按代次丢弃。
fn send_all_frames<T>(
    frames: Vec<T>,
    tx: &SyncSender<Stamped<T>>,
    epoch: u64,
    stop: &Arc<AtomicBool>,
    cmd_rx: &Receiver<Command>,
    control: &mut ControlState,
) -> bool {
    for frame in frames {
        if !send_frame(tx, frame, epoch, stop, cmd_rx, control) {
            return false;
        }
    }
    true
}

/// 暂停期间解码线程不消耗码流：每 10ms 醒来看一次命令，避免忙等。
fn wait_while_paused(
    control: &mut ControlState,
    cmd_rx: &Receiver<Command>,
    stop: &Arc<AtomicBool>,
) -> bool {
    if !control.paused {
        return true;
    }
    while control.paused {
        if is_stop(stop) {
            return false;
        }
        take_commands(cmd_rx, control);
        if !control.paused {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

#[cfg(feature = "video")]
pub(crate) fn video_loop(
    packets: Vec<MediaPacket>,
    tracks: Vec<MediaTrackInfo>,
    tx: SyncSender<Stamped<crate::video::VideoFrameSource>>,
    stop: Arc<AtomicBool>,
    cmd_rx: Receiver<Command>,
) {
    let track = tracks.iter().find(|t| video_codec_from(&t.codec).is_some());
    let Some(track) = track else { return };
    let Some(codec) = video_codec_from(&track.codec) else {
        return;
    };
    let (w, h) = match (track.width, track.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
        _ => return,
    };

    let mut converter = {
        #[cfg(feature = "video")]
        {
            use zephyra_video::h264::{AvcDecoderConfigurationRecord, H264ToAnnexBConverter};
            let cfg = track
                .extra_data
                .as_deref()
                .and_then(AvcDecoderConfigurationRecord::parse);
            cfg.map(H264ToAnnexBConverter::new)
        }
        #[cfg(not(feature = "video"))]
        None
    };
    let mut decoder = make_video_decoder(codec);
    let config = VideoDecoderConfig::new(
        codec,
        zephyra_video::VideoCodecProfile::Unknown,
        zephyra_video::level_8bit_420(),
        AlphaMode::IsOpaque,
        zephyra_video::bt709_color_space(),
        zephyra_video::VideoTransformation::None,
        Size::new(w, h),
        Rect::new(0, 0, w, h),
        Size::new(w, h),
        Vec::new(),
    );
    let init = decoder.initialize(&config, false);
    if init.is_error() {
        return;
    }

    let mut control = ControlState::default();
    let mut cursor = 0usize;
    let mut resume_from_us: Option<i64> = None;
    while cursor < packets.len() {
        if is_stop(&stop) {
            return;
        }
        take_commands(&cmd_rx, &mut control);
        if control.reset || control.seek_us.is_some() {
            let target = control.seek_us.take().unwrap_or(0);
            control.reset = false;
            decoder.reset();
            cursor = seek_start_index(&packets, track.id, target);
            resume_from_us = Some(target);
            continue;
        }
        if !wait_while_paused(&mut control, &cmd_rx, &stop) {
            return;
        }
        let packet = &packets[cursor];
        cursor += 1;
        if packet.track_id != track.id {
            continue;
        }
        let data = if codec == VideoCodec::H264 {
            let out = converter
                .as_mut()
                .and_then(|c| c.convert(&packet.data))
                .unwrap_or_else(|| avcc_to_annexb(&packet.data));
            out
        } else {
            packet.data.clone()
        };
        match decoder.decode(&DecoderBuffer::new(data, packet.pts_us, packet.duration_us)) {
            Ok(frames) => {
                for f in frames {
                    let source = crate::video::from_video_frame(f);
                    // 解码器可能吐出目标时间之前的残帧（缺少关键帧时尤其常见）：
                    // 这些帧不能进新代次的队列。
                    if let Some(target) = resume_from_us {
                        if source.timestamp() < target {
                            continue;
                        }
                    }
                    resume_from_us = None;
                    if !send_frame(&tx, source, control.epoch, &stop, &cmd_rx, &mut control) {
                        return;
                    }
                }
            }
            Err(_) => continue,
        }
    }
    // 排空。有待处理 seek/reset/pause 时不能刷流 —— 那会把旧代次的帧吐进新队列。
    take_commands(&cmd_rx, &mut control);
    if is_stop(&stop) || control.paused || control.reset || control.seek_us.is_some() {
        return;
    }
    if let Ok(frames) = decoder.decode(&DecoderBuffer::end_of_stream(0)) {
        let sources = frames
            .into_iter()
            .map(crate::video::from_video_frame)
            .collect();
        if !send_all_frames(sources, &tx, control.epoch, &stop, &cmd_rx, &mut control) {
            return;
        }
    }
}

/// MP4 里的 H.264 是 AVCC（4 字节长度前缀）；解码器要 Annex-B 起始码。
///
/// 不能用「开头是不是 00 00 01」来猜格式：合法的 AVCC 包首个 NAL 长度恰好是 1
/// 时前缀也是 00 00 00 01，会被整包原样透传，第二个 NAL 全部错乱。
#[cfg(feature = "video")]
fn avcc_to_annexb(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut pos = 0;
    while pos + 4 <= data.len() {
        let len = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if len == 0 || len > data.len() - pos {
            break;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&data[pos..pos + len]);
        pos += len;
    }
    out
}

/// 按 codec 选择解码器。
///
/// 每个后端按 feature 单独编译：只开 `video-h264` 时不会引用其它 vendored C 的
/// 解码器类型。未启用对应 feature 的 codec 落到 `NullVideoDecoder`（不输出帧）。
#[cfg(feature = "video")]
fn make_video_decoder(codec: VideoCodec) -> Box<dyn VideoDecoder> {
    match codec {
        VideoCodec::H264 => {
            #[cfg(feature = "video-h264")]
            {
                Box::new(zephyra_video::OpenH264Decoder::new())
            }
            #[cfg(not(feature = "video-h264"))]
            {
                Box::new(NullVideoDecoder)
            }
        }
        #[cfg(feature = "video-hevc")]
        VideoCodec::HEVC => Box::new(zephyra_video::HevcDecoder::new()),
        #[cfg(feature = "video-av1")]
        VideoCodec::AV1 => Box::new(zephyra_video::Dav1dDecoder::new()),
        #[cfg(feature = "video-vp8")]
        VideoCodec::VP8 => Box::new(zephyra_video::Vpx8Decoder::new()),
        #[cfg(feature = "video-vp9")]
        VideoCodec::VP9 => Box::new(zephyra_video::Vpx9Decoder::new()),
        #[cfg(feature = "video-vvc")]
        VideoCodec::Vvc => Box::new(zephyra_video::VvdecDecoder::new()),
        #[cfg(feature = "video-evc")]
        VideoCodec::Evc => Box::new(zephyra_video::XevdDecoder::new()),
        #[cfg(feature = "video-theora")]
        VideoCodec::Theora => Box::new(zephyra_video::TheoraDecoder::new()),
        #[cfg(feature = "video-mjpeg")]
        VideoCodec::Mjpeg => Box::new(zephyra_video::MjpegDecoder::new()),
        #[cfg(feature = "video-avs3")]
        VideoCodec::Av3 => Box::new(zephyra_video::Uavs3dDecoder::new()),
        _ => Box::new(NullVideoDecoder),
    }
}

#[cfg(feature = "video")]
struct NullVideoDecoder;
#[cfg(feature = "video")]
impl VideoDecoder for NullVideoDecoder {
    fn initialize(&mut self, _: &VideoDecoderConfig, _: bool) -> zephyra_video::DecoderStatus {
        zephyra_video::ok()
    }
    fn decode(
        &mut self,
        _: &DecoderBuffer,
    ) -> Result<Vec<zephyra_video::VideoFrame>, zephyra_video::DecoderStatus> {
        Ok(Vec::new())
    }
    fn reset(&mut self) {}
    fn decoder_type(&self) -> zephyra_video::VideoDecoderType {
        zephyra_video::VideoDecoderType::Unknown
    }
}

#[cfg(feature = "audio")]
fn last_packet_end_us(packets: &[MediaPacket], track_id: u32) -> i64 {
    packets
        .iter()
        .rev()
        .find(|p| p.track_id == track_id)
        .map(|p| p.pts_us.saturating_add(p.duration_us.max(0)))
        .unwrap_or(0)
}

/// 流结束冲刷出来的尾帧往往带 0 时间戳；按其长度往后排，避免尾帧 PTS 倒退。
#[cfg(feature = "audio")]
fn restamp_audio_tail(
    frame: &zephyra_video::AudioFrame,
    base_us: i64,
    index: usize,
) -> zephyra_video::AudioFrame {
    let dur = frame.duration().max(1);
    let padded = base_us.saturating_add((index as i64).saturating_mul(dur));
    let ts = frame.timestamp().max(padded);
    if ts == frame.timestamp() {
        return frame.clone();
    }
    zephyra_video::AudioFrame::from_planar(
        frame.format(),
        frame.channels(),
        frame.sample_rate(),
        frame.planes().to_vec(),
        frame.frames(),
        ts,
        frame.duration(),
    )
    .unwrap_or_else(|| frame.clone())
}

#[cfg(feature = "audio")]
pub(crate) fn audio_loop(
    packets: Vec<MediaPacket>,
    tracks: Vec<MediaTrackInfo>,
    tx: SyncSender<Stamped<crate::audio_frames::AudioFrame>>,
    stop: Arc<AtomicBool>,
    cmd_rx: Receiver<Command>,
) {
    use zephyra_video::{
        AudioBuffer, AudioCodec, AudioDecoder, AudioDecoderConfig, AudioSampleFormat,
    };

    let track = tracks
        .iter()
        .find(|t| t.sample_rate.is_some() && t.channels.is_some());
    let Some(track) = track else { return };
    let rate = track.sample_rate.unwrap() as i32;
    let channels = track.channels.unwrap();

    // AAC 走 symphonia-codec-aac；其余交给 zephyra-video。
    let is_aac = track.codec.to_ascii_lowercase().contains("aac");
    #[cfg(feature = "aac")]
    if is_aac && aac_loop(&packets, track.id, rate, channels, &tx, &stop, &cmd_rx) {
        return;
    }
    #[cfg(not(feature = "aac"))]
    let _ = is_aac;

    let Some(codec) = audio_codec_from(&track.codec) else {
        return;
    };
    let cfg = AudioDecoderConfig::new(
        codec,
        AudioSampleFormat::Unknown,
        channels,
        rate,
        Vec::new(),
    );
    let mut decoder: Box<dyn AudioDecoder> = match codec {
        #[cfg(feature = "audio-mp3")]
        AudioCodec::Mp3 => Box::new(zephyra_video::Mp3Decoder::new()),
        #[cfg(feature = "audio-opus")]
        AudioCodec::Opus => Box::new(zephyra_video::OpusDecoder::new()),
        #[cfg(feature = "audio-vorbis")]
        AudioCodec::Vorbis => Box::new(zephyra_video::VorbisDecoder::new()),
        #[cfg(feature = "audio-flac")]
        AudioCodec::Flac => Box::new(zephyra_video::FlacDecoder::new()),
        AudioCodec::Pcm => Box::new(zephyra_video::PcmDecoder::new()),
        _ => return,
    };
    if decoder.initialize(&cfg).is_error() {
        return;
    }

    let mut control = ControlState::default();
    let mut cursor = 0usize;
    let mut resume_from_us: Option<i64> = None;
    while cursor < packets.len() {
        if is_stop(&stop) {
            return;
        }
        take_commands(&cmd_rx, &mut control);
        if control.reset || control.seek_us.is_some() {
            let target = control.seek_us.take().unwrap_or(0);
            control.reset = false;
            decoder.reset();
            cursor = seek_start_index(&packets, track.id, target);
            resume_from_us = Some(target);
            continue;
        }
        if !wait_while_paused(&mut control, &cmd_rx, &stop) {
            return;
        }
        let packet = &packets[cursor];
        cursor += 1;
        if packet.track_id != track.id {
            continue;
        }
        if let Ok(frames) = decoder.decode(&AudioBuffer::new(
            packet.data.clone(),
            packet.pts_us,
            packet.duration_us,
        )) {
            for f in frames {
                if let Some(target) = resume_from_us {
                    if f.timestamp() < target {
                        continue;
                    }
                }
                resume_from_us = None;
                if !send_frame(&tx, f, control.epoch, &stop, &cmd_rx, &mut control) {
                    return;
                }
            }
        }
    }
    // 音频解码器也可能缓存尾帧；和普通包一样在流尾发送 EOS 把它吐出来。
    take_commands(&cmd_rx, &mut control);
    if is_stop(&stop) || control.paused || control.reset || control.seek_us.is_some() {
        return;
    }
    let end_ts = last_packet_end_us(&packets, track.id);
    if let Ok(frames) = decoder.decode(&AudioBuffer::end_of_stream(end_ts)) {
        let tail: Vec<_> = frames
            .into_iter()
            .enumerate()
            .map(|(i, f)| restamp_audio_tail(&f, end_ts, i))
            .collect();
        if !send_all_frames(tail, &tx, control.epoch, &stop, &cmd_rx, &mut control) {
            return;
        }
    }
}

/// 按容器声明的声道数构造 symphonia 的声道掩码。
/// 之前写死左右声道，单声道 / 5.1 的 AAC 会被强行当成立体声。
#[cfg(all(feature = "audio", feature = "aac"))]
fn aac_channel_mask(channels: u16) -> Channels {
    match channels {
        1 => Layout::Mono.into_channels(),
        2 => Layout::Stereo.into_channels(),
        3 => Layout::TwoPointOne.into_channels(),
        6 => Layout::FivePointOne.into_channels(),
        n if n > 0 && n <= 26 => Channels::from_bits_truncate((1u32 << n) - 1),
        _ => Layout::Stereo.into_channels(),
    }
}

/// 把任意 symphonia 采样格式（S16/S32/F64/...）统一转成 f32 平面字节。
/// 之前只认 `AudioBufferRef::F32`，AAC 解出 S16/S32 时整帧都被丢弃。
#[cfg(all(feature = "audio", feature = "aac"))]
fn f32_planes_from(decoded: &AudioBufferRef<'_>) -> Option<(usize, SignalSpec, Vec<Vec<u8>>)> {
    let spec = *decoded.spec();
    let n_samples = decoded.frames();
    if n_samples == 0 || spec.channels.count() == 0 {
        return None;
    }
    let mut f32_buf = decoded.make_equivalent::<f32>();
    decoded.convert(&mut f32_buf);
    let mut planes = Vec::with_capacity(spec.channels.count());
    for plane in f32_buf.planes().planes() {
        let mut bytes = Vec::with_capacity(n_samples * 4);
        for &v in plane.iter().take(n_samples) {
            // NaN/Inf 会让设备回调输出 NaN PCM，静音替代。
            bytes.extend_from_slice(&(if v.is_finite() { v } else { 0.0 }).to_le_bytes());
        }
        planes.push(bytes);
    }
    Some((n_samples, spec, planes))
}

/// 解码结果的声道数可能与容器声明不同；输出统一用声明声道数，少了复制末声道，多了截断。
#[cfg(all(feature = "audio", feature = "aac"))]
fn decoded_to_frame(
    decoded: &AudioBufferRef<'_>,
    channels: u16,
    fallback_rate: i32,
    pts_us: i64,
    duration_us: i64,
) -> Option<AudioFrame> {
    let (n_samples, spec, mut planes) = f32_planes_from(decoded)?;
    let declared = channels as usize;
    if declared == 0 {
        return None;
    }
    if planes.len() != declared {
        let fallback = planes
            .last()
            .cloned()
            .unwrap_or_else(|| vec![0u8; n_samples * 4]);
        planes = (0..declared)
            .map(|c| planes.get(c).cloned().unwrap_or_else(|| fallback.clone()))
            .collect();
    }
    let rate = if spec.rate > 0 {
        spec.rate as i32
    } else {
        fallback_rate
    };
    AudioFrame::from_planar(
        AudioSampleFormat::PlanarF32,
        channels,
        rate,
        planes,
        n_samples,
        pts_us,
        duration_us,
    )
}

#[cfg(all(feature = "audio", feature = "aac"))]
fn aac_loop(
    packets: &[MediaPacket],
    track_id: u32,
    rate: i32,
    channels: u16,
    tx: &SyncSender<Stamped<AudioFrame>>,
    stop: &Arc<AtomicBool>,
    cmd_rx: &Receiver<Command>,
) -> bool {
    use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_AAC};
    use symphonia::core::formats::Packet;

    let opts = DecoderOptions { verify: false };
    let params = symphonia::core::codecs::CodecParameters {
        codec: CODEC_TYPE_AAC,
        sample_rate: Some(rate as u32),
        channels: Some(aac_channel_mask(channels)),
        ..Default::default()
    };
    let mut decoder = match symphonia::default::get_codecs().make(&params, &opts) {
        Ok(d) => d,
        Err(_) => return false,
    };

    let mut control = ControlState::default();
    let mut cursor = 0usize;
    let mut resume_from_us: Option<i64> = None;
    while cursor < packets.len() {
        if is_stop(stop) {
            return true;
        }
        take_commands(cmd_rx, &mut control);
        if control.reset || control.seek_us.is_some() {
            let target = control.seek_us.take().unwrap_or(0);
            control.reset = false;
            decoder.reset();
            cursor = seek_start_index(packets, track_id, target);
            resume_from_us = Some(target);
            continue;
        }
        if !wait_while_paused(&mut control, cmd_rx, stop) {
            return true;
        }
        let packet = &packets[cursor];
        cursor += 1;
        if packet.track_id != track_id {
            continue;
        }
        let p = Packet::new_from_slice(
            packet.track_id,
            packet.pts_us as u64,
            packet.duration_us as u64,
            &packet.data,
        );
        let decoded = match decoder.decode(&p) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let Some(frame) =
            decoded_to_frame(&decoded, channels, rate, packet.pts_us, packet.duration_us)
        else {
            continue;
        };
        if let Some(target) = resume_from_us {
            if frame.timestamp() < target {
                continue;
            }
        }
        resume_from_us = None;
        if !send_frame(tx, frame, control.epoch, stop, cmd_rx, &mut control) {
            return true;
        }
    }
    // symphonia 的 Decoder 没有显式 flush；送一个空包触发实现里可能存在的尾帧输出。
    take_commands(cmd_rx, &mut control);
    if is_stop(stop) || control.paused || control.reset || control.seek_us.is_some() {
        return true;
    }
    let end_ts = last_packet_end_us(packets, track_id);
    let eos = Packet::new_from_slice(track_id, end_ts as u64, 0, &[]);
    if let Ok(decoded) = decoder.decode(&eos) {
        if let Some(frame) = decoded_to_frame(&decoded, channels, rate, end_ts, 0) {
            let tail = restamp_audio_tail(&frame, end_ts, 0);
            if !send_frame(tx, tail, control.epoch, stop, cmd_rx, &mut control) {
                return true;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, sync_channel, TryRecvError};

    fn packet(track_id: u32, pts_us: i64) -> MediaPacket {
        MediaPacket {
            track_id,
            data: Vec::new(),
            pts_us,
            duration_us: 0,
            codec: String::new(),
        }
    }

    #[test]
    fn take_commands_empty_channel_leaves_state_untouched() {
        let (_tx, rx) = channel::<Command>();
        let mut state = ControlState::default();
        take_commands(&rx, &mut state);
        assert_eq!(state, ControlState::default());
    }

    #[test]
    fn take_commands_last_seek_wins_and_carries_epoch() {
        let (tx, rx) = channel::<Command>();
        tx.send(Command::Seek {
            media_us: 1_000,
            epoch: 1,
        })
        .unwrap();
        tx.send(Command::Seek {
            media_us: 9_000,
            epoch: 2,
        })
        .unwrap();
        let mut state = ControlState::default();
        take_commands(&rx, &mut state);
        assert_eq!(state.seek_us, Some(9_000));
        assert!(state.reset);
        assert_eq!(state.epoch, 2);
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn take_commands_reset_seeks_to_zero() {
        let (tx, rx) = channel::<Command>();
        tx.send(Command::Reset { epoch: 3 }).unwrap();
        let mut state = ControlState::default();
        take_commands(&rx, &mut state);
        assert_eq!(state.seek_us, Some(0));
        assert!(state.reset);
        assert_eq!(state.epoch, 3);
    }

    #[test]
    fn seek_start_index_skips_earlier_packets_and_other_tracks() {
        let packets = vec![
            packet(9, 10),  // 别的轨
            packet(1, 100), // 目标之前
            packet(1, 200),
            packet(1, 300),
        ];
        assert_eq!(seek_start_index(&packets, 1, 150), 2);
        assert_eq!(seek_start_index(&packets, 1, 300), 3);
        assert_eq!(seek_start_index(&packets, 1, 400), 4);
        assert_eq!(seek_start_index(&packets, 2, 0), 4);
    }

    #[test]
    fn backpressure_send_returns_false_on_stop() {
        // 容量为 1 的队列已占满 + 停止标志 ⇒ send_frame 必须能退出，不能挂住 Drop。
        let (tx, rx) = sync_channel::<Stamped<u32>>(1);
        tx.send(Stamped { epoch: 0, frame: 1 }).unwrap();
        let stop = Arc::new(AtomicBool::new(true));
        let (_ctx, crx) = channel::<Command>();
        let mut control = ControlState::default();
        assert!(!send_frame(&tx, 2, 0, &stop, &crx, &mut control));
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn backpressure_send_drops_frame_when_seek_arrives() {
        let (tx, rx) = sync_channel::<Stamped<u32>>(1);
        tx.send(Stamped { epoch: 0, frame: 1 }).unwrap();
        let (ctx, crx) = channel::<Command>();
        let stop = Arc::new(AtomicBool::new(false));
        ctx.send(Command::Seek {
            media_us: 500,
            epoch: 1,
        })
        .unwrap();
        let mut control = ControlState::default();
        assert!(send_frame(&tx, 2, 0, &stop, &crx, &mut control));
        assert_eq!(control.seek_us, Some(500));
        assert_eq!(control.epoch, 1);
        // 旧帧没有被塞进已满的队列，下一帧才会按新 epoch 发送。
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
    }

    #[cfg(feature = "video")]
    #[test]
    fn avcc_to_annexb_never_sniffs_start_codes() {
        assert_eq!(avcc_to_annexb(&[]), Vec::<u8>::new());
        // [0,0,1,0xaa,...] 被当作长度 0x1aa（越界）→ 空输出；旧实现整包透传。
        assert_eq!(avcc_to_annexb(&[0, 0, 1, 0xaa, 0xbb]), Vec::<u8>::new());
        // [0,0,0,1,0xaa,0xbb] 是长度 1 的合法 AVCC 包：只吐出第一个 NAL，尾部
        // 只有 1 字节不足以构成下一个长度前缀。旧实现会把 0xbb 也原样带出去。
        assert_eq!(
            avcc_to_annexb(&[0, 0, 0, 1, 0xaa, 0xbb]),
            vec![0, 0, 0, 1, 0xaa]
        );
        // 合法 AVCC：首 NAL 长度为 1，其 4 字节前缀长得也像 00 00 00 01。
        let data = [0, 0, 0, 1, 0x41, 0, 0, 0, 2, 0x42, 0x43];
        assert_eq!(
            avcc_to_annexb(&data),
            vec![0, 0, 0, 1, 0x41, 0, 0, 0, 1, 0x42, 0x43]
        );
    }

    #[cfg(feature = "video")]
    #[test]
    fn avcc_to_annexb_multiple_nals() {
        let data = [
            0, 0, 0, 3, 0xaa, 0xbb, 0xcc, // NAL #1 (长度 3)
            0, 0, 0, 2, 0xdd, 0xee, // NAL #2 (长度 2)
        ];
        assert_eq!(
            avcc_to_annexb(&data),
            vec![0, 0, 0, 1, 0xaa, 0xbb, 0xcc, 0, 0, 0, 1, 0xdd, 0xee]
        );
    }

    #[cfg(feature = "video")]
    #[test]
    fn avcc_to_annexb_malformed_stops_at_bad_length() {
        // len == 0 → 立即停止。
        assert_eq!(avcc_to_annexb(&[0, 0, 0, 0, 0xaa]), Vec::<u8>::new());
        // pos + len 越过末尾 → 立即停止。
        assert_eq!(avcc_to_annexb(&[0, 0, 0, 5, 0xaa, 0xbb]), Vec::<u8>::new());
        // 尾部不足 4 字节长度前缀 → 只输出此前完整的 NALU。
        assert_eq!(
            avcc_to_annexb(&[0, 0, 0, 3, 0xaa, 0xbb, 0xcc, 0, 0]),
            vec![0, 0, 0, 1, 0xaa, 0xbb, 0xcc]
        );
        // 不足一个前缀的碎片 → 空输出。
        assert_eq!(avcc_to_annexb(&[0, 0, 0]), Vec::<u8>::new());
    }

    #[test]
    fn pause_resume_commands_update_control_and_drop_pre_pause_frames() {
        let (ctx, crx) = channel::<Command>();
        ctx.send(Command::Pause { epoch: 4 }).unwrap();
        let mut state = ControlState {
            epoch: 3,
            ..Default::default()
        };
        take_commands(&crx, &mut state);
        assert!(state.paused);
        assert_eq!(state.epoch, 4);

        // 暂停期间解出的帧必须被丢弃，不能排进队列等恢复后播放。
        let (tx, rx) = sync_channel::<Stamped<u32>>(4);
        let stop = Arc::new(AtomicBool::new(false));
        assert!(send_frame(&tx, 1, 3, &stop, &crx, &mut state));
        assert!(rx.try_recv().is_err());

        ctx.send(Command::Resume { epoch: 5 }).unwrap();
        take_commands(&crx, &mut state);
        assert!(!state.paused);
        assert_eq!(state.epoch, 5);
        assert!(send_frame(&tx, 2, 5, &stop, &crx, &mut state));
        assert_eq!(rx.try_recv().unwrap().frame, 2);
    }

    #[test]
    fn seek_preserves_pause_but_reset_clears_it() {
        let (tx, rx) = channel::<Command>();
        tx.send(Command::Pause { epoch: 1 }).unwrap();
        tx.send(Command::Seek {
            media_us: 123,
            epoch: 2,
        })
        .unwrap();
        let mut state = ControlState::default();
        take_commands(&rx, &mut state);
        assert!(state.paused);
        assert_eq!(state.seek_us, Some(123));
        assert_eq!(state.epoch, 2);
        tx.send(Command::Reset { epoch: 3 }).unwrap();
        take_commands(&rx, &mut state);
        assert!(!state.paused);
        assert_eq!(state.epoch, 3);
    }

    #[test]
    fn send_all_frames_emits_flush_tail_with_current_epoch() {
        let (tx, rx) = sync_channel::<Stamped<u32>>(8);
        let stop = Arc::new(AtomicBool::new(false));
        let (_ctx, crx) = channel::<Command>();
        let mut control = ControlState {
            epoch: 9,
            ..Default::default()
        };
        assert!(send_all_frames(
            vec![10, 11, 12],
            &tx,
            9,
            &stop,
            &crx,
            &mut control
        ));
        let got: Vec<_> = (0..3).map(|_| rx.try_recv().unwrap()).collect();
        assert_eq!(
            got,
            vec![
                Stamped {
                    epoch: 9,
                    frame: 10
                },
                Stamped {
                    epoch: 9,
                    frame: 11
                },
                Stamped {
                    epoch: 9,
                    frame: 12
                },
            ]
        );
        assert!(rx.try_recv().is_err());
    }

    #[cfg(feature = "audio")]
    #[test]
    fn audio_flush_tail_frames_get_padded_monotonic_timestamps() {
        use zephyra_video::AudioSampleFormat;

        let frame = zephyra_video::AudioFrame::from_planar(
            AudioSampleFormat::PlanarF32,
            1,
            48_000,
            vec![vec![0u8; 8]],
            2,
            0,
            100,
        )
        .unwrap();
        assert_eq!(restamp_audio_tail(&frame, 5_000, 0).timestamp(), 5_000);
        assert_eq!(restamp_audio_tail(&frame, 5_000, 1).timestamp(), 5_100);
        let already_later = zephyra_video::AudioFrame::from_planar(
            AudioSampleFormat::PlanarF32,
            1,
            48_000,
            vec![vec![0u8; 8]],
            2,
            9_000,
            100,
        )
        .unwrap();
        assert_eq!(
            restamp_audio_tail(&already_later, 5_000, 2).timestamp(),
            9_000
        );
    }

    #[cfg(feature = "audio")]
    #[test]
    fn last_packet_end_us_ignores_other_tracks_and_uses_duration() {
        let packets = vec![packet(1, 100), packet(2, 999), {
            let mut p = packet(1, 250);
            p.duration_us = 50;
            p
        }];
        assert_eq!(last_packet_end_us(&packets, 1), 300);
        assert_eq!(last_packet_end_us(&packets, 7), 0);
    }

    #[cfg(all(feature = "audio", feature = "aac"))]
    #[test]
    fn f32_planes_from_converts_s16_s32_and_f64_buffers() {
        use symphonia::core::audio::{AsAudioBufferRef, AudioBuffer, Signal, SignalSpec};
        let channels = symphonia::core::audio::Channels::FRONT_LEFT
            | symphonia::core::audio::Channels::FRONT_RIGHT;
        let spec = SignalSpec::new(48_000, channels);

        let mut s16 = AudioBuffer::<i16>::new(2, spec);
        s16.fill(|planes, i| {
            planes.planes()[0][i] = i16::MAX;
            planes.planes()[1][i] = i16::MIN;
            Ok(())
        })
        .unwrap();
        let (n, got_spec, planes) = f32_planes_from(&s16.as_audio_buffer_ref()).unwrap();
        assert_eq!(n, 2);
        assert_eq!(got_spec, spec);
        assert_eq!(planes.len(), 2);
        let left = f32::from_le_bytes(planes[0][..4].try_into().unwrap());
        let right = f32::from_le_bytes(planes[1][..4].try_into().unwrap());
        // symphonia 的 i16→f32 除以 32768，满量程是 0.99997 而不是精确 1.0。
        assert!((left - 1.0).abs() < 1e-4, "{left}");
        assert!((right + 1.0).abs() < 1e-4, "{right}");

        let mut s32 = AudioBuffer::<i32>::new(1, spec);
        s32.fill(|planes, _| {
            planes.planes()[0][0] = i32::MAX;
            Ok(())
        })
        .unwrap();
        let (_, _, planes) = f32_planes_from(&s32.as_audio_buffer_ref()).unwrap();
        let left = f32::from_le_bytes(planes[0][..4].try_into().unwrap());
        assert!((left - 1.0).abs() < 1e-5, "{left}");

        let mut f64buf = AudioBuffer::<f64>::new(1, spec);
        f64buf
            .fill(|planes, _| {
                planes.planes()[0][0] = 0.5;
                Ok(())
            })
            .unwrap();
        let (_, _, planes) = f32_planes_from(&f64buf.as_audio_buffer_ref()).unwrap();
        assert_eq!(f32::from_le_bytes(planes[0][..4].try_into().unwrap()), 0.5);
    }

    #[cfg(all(feature = "audio", feature = "aac"))]
    #[test]
    fn aac_channel_mask_follows_declared_channel_count() {
        assert_eq!(aac_channel_mask(1).count(), 1);
        assert_eq!(aac_channel_mask(2).count(), 2);
        assert_eq!(aac_channel_mask(3).count(), 3);
        assert_eq!(aac_channel_mask(6).count(), 6);
        assert_ne!(aac_channel_mask(1), aac_channel_mask(2));
        // 非法值回退到立体声，而不是凭空造出 0 声道配置。
        assert_eq!(aac_channel_mask(0), Layout::Stereo.into_channels());
    }
}
