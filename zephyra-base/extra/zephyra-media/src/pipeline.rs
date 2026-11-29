//! 播放管线：demux → 解码线程 → 帧队列 → A/V 同步。
//!
//! 全部按 feature 选择编译：不开 `video` / `audio` 时本模块不编译。
//! demux 由 symphonia 完成（纯 Rust / MPL-2.0），裸码流交给 zephyra-video。

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::clock::PresentationClock;
use crate::error::{MediaError, Result};
#[cfg(feature = "audio")]
use crate::output::{bits_volume, volume_bits, AudioSink, OutputSampleFormat, VolumeHandle};
use crate::VideoFrameSource;

/// 轨道信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaTrackInfo {
    pub id: u32,
    pub codec: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub duration_us: Option<i64>,
    /// 容器里的编解码器配置（MP4 的 avcC），用于 AVCC → Annex-B 转换。
    pub extra_data: Option<Vec<u8>>,
}

/// 播放选项。
#[derive(Debug, Clone)]
pub struct PlayerOptions {
    pub video: bool,
    pub audio: bool,
    /// 预加载共享库并报告失败（dynamic feature）。
    pub check_libraries: bool,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        Self {
            video: true,
            audio: true,
            check_libraries: true,
        }
    }
}

/// 解码线程向主线程上报的加载报告。
#[cfg(feature = "dynamic")]
pub type LibraryReport = zephyra_video::DynamicLoadReport;

/// 解码队列的**硬上限**。旧代码用无界 `mpsc::channel()`，解码线程把整段
/// 视频全部解出来堆在队列里，2 小时片子必然 OOM。`sync_channel` 让队列满时
/// 解码线程阻塞，消费者取走一帧才继续解下一帧（背压）。
pub(crate) const VIDEO_QUEUE_CAPACITY: usize = 8;
pub(crate) const AUDIO_QUEUE_CAPACITY: usize = 32;

/// 一帧带「代数」标记。seek/reset 后代数 +1，旧代次的帧即使还排在队列里
/// 也必须被丢掉，否则会把跳转前的画面/声音放出来（A/V 不同步）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stamped<T> {
    pub(crate) epoch: u64,
    pub(crate) frame: T,
}

pub(crate) enum Command {
    /// `media_us` = 目标媒体时间；`epoch` = 跳转后的新帧代数。
    Seek {
        media_us: i64,
        epoch: u64,
    },
    Reset {
        epoch: u64,
    },
    /// 暂停解码：线程停止消耗码流，暂停瞬间解出的帧按新代数丢弃。
    Pause {
        epoch: u64,
    },
    /// 恢复解码：换用新的帧代数，队列里旧代次的帧一律不响。
    Resume {
        epoch: u64,
    },
}

/// 取走当前代次的一帧；途中遇到的所有旧帧都丢弃。
fn try_recv_current<T>(rx: &Receiver<Stamped<T>>, epoch: u64) -> Option<T> {
    loop {
        match rx.try_recv() {
            Ok(msg) => {
                if msg.epoch == epoch {
                    return Some(msg.frame);
                }
            }
            Err(_) => return None,
        }
    }
}

/// 推进帧代数。seek/reset/pause/resume 时调用，返回新代数。
fn next_epoch(epoch: &AtomicU64) -> u64 {
    epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
}

/// 时钟锁失败（中毒）时只记数，**不能**推进代数或广播命令：
/// 否则时钟没跳，解码线程却换了时间点，画面/声音直接错位。
fn apply_clock_seek(
    clock: &Arc<Mutex<PresentationClock>>,
    media_us: i64,
    failures: &AtomicU32,
) -> bool {
    match clock.lock() {
        Ok(mut c) => {
            c.seek(media_us);
            true
        }
        Err(_) => {
            failures.fetch_add(1, Ordering::Relaxed);
            false
        }
    }
}

fn apply_clock_reset(clock: &Arc<Mutex<PresentationClock>>, failures: &AtomicU32) -> bool {
    match clock.lock() {
        Ok(mut c) => {
            c.reset();
            true
        }
        Err(_) => {
            failures.fetch_add(1, Ordering::Relaxed);
            false
        }
    }
}

/// 把队列里现有的帧全部丢掉（pause/resume 时清理暂停前留下的 PCM）。
fn drain_stale<T>(rx: &Receiver<Stamped<T>>) {
    while rx.try_recv().is_ok() {}
}

/// 清掉尚未显示、但属于旧代次的视频帧（锁失败也计数，不能静默吞掉）。
fn clear_pending_video(pending: &Mutex<Option<VideoFrameSource>>, failures: &AtomicU32) {
    match pending.lock() {
        Ok(mut p) => *p = None,
        Err(_) => {
            failures.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// 媒体播放器。
///
/// `open()` 只做探测与初始化；真正的解码在后台线程进行，主线程通过
/// `poll_video_frame()` / `poll_audio_frame()` 取帧。
pub struct MediaPlayer {
    video_rx: Option<Receiver<Stamped<VideoFrameSource>>>,
    audio_rx: Option<Receiver<Stamped<crate::audio_frames::AudioFrame>>>,
    /// 每个解码线程一个 sender：Stop 必须广播给全部线程，不能共享一个接收端。
    cmd_tx: Vec<Sender<Command>>,
    /// 当前帧代数；seek/reset 时 +1，旧代次的排队帧一律丢弃。
    epoch: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    clock: Arc<Mutex<PresentationClock>>,
    /// 尚未到显示时间的帧；保留它而不是丢弃，否则视频会大量丢帧。
    pending_video: Mutex<Option<VideoFrameSource>>,
    /// 锁竞争失败计数（失败可见性：旧代码 `lock().ok()?` 静默吞掉中毒/竞争）。
    lock_failures: AtomicU32,
    tracks: Vec<MediaTrackInfo>,
    #[cfg(feature = "dynamic")]
    library_report: LibraryReport,
    // 音频输出与音量控制：全部用 atomic / 共享句柄，因此这些 API 都是 `&self`，
    // 宿主可以把播放器放在闭包里每帧调用，不必抢一个可变借用。
    #[cfg(feature = "audio")]
    audio_sink: Option<AudioSink>,
    #[cfg(feature = "audio")]
    volume_handle: Option<VolumeHandle>,
    #[cfg(feature = "audio")]
    output_format: OutputSampleFormat,
    #[cfg(feature = "audio")]
    volume: AtomicU32,
    #[cfg(feature = "audio")]
    muted: AtomicBool,
    /// 暂停时 `pump_audio` 不再排空音频队列（旧代码只暂停了时钟，声音继续流）。
    #[cfg(feature = "audio")]
    audio_paused: AtomicBool,
}

impl MediaPlayer {
    /// 打开媒体文件。
    pub fn open(path: impl AsRef<Path>, options: PlayerOptions) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Err(MediaError::Io(format!("{} does not exist", path.display())));
        }

        #[cfg(feature = "dynamic")]
        let library_report = if options.check_libraries {
            zephyra_video::load_all()
        } else {
            zephyra_video::current_report()
        };
        // 缺库不阻止打开：主程序可通过 library_report() 看到具体失败并自行决定；
        // 真正用到的解码器会在 initialize() 时返回对应错误。

        let (tracks, packets) = crate::demux::probe(path)?;
        if tracks.is_empty() {
            return Err(MediaError::NoStream("playable"));
        }

        let clock = Arc::new(Mutex::new(PresentationClock::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let epoch = Arc::new(AtomicU64::new(0));
        let mut cmd_tx: Vec<Sender<Command>> = Vec::new();
        let mut threads = Vec::new();
        #[allow(unused_mut)]
        let mut video_rx = None;
        #[allow(unused_mut)]
        let mut audio_rx = None;

        #[cfg(feature = "video")]
        if options.video {
            let (tx, rx) = mpsc::sync_channel(VIDEO_QUEUE_CAPACITY);
            let (ctx, crx) = mpsc::channel();
            cmd_tx.push(ctx);
            video_rx = Some(rx);
            let packets = packets.clone();
            let tracks = tracks.clone();
            let stop = Arc::clone(&stop);
            threads.push(std::thread::spawn(move || {
                crate::decode_thread::video_loop(packets, tracks, tx, stop, crx);
            }));
        }

        #[cfg(feature = "audio")]
        if options.audio {
            let (tx, rx) = mpsc::sync_channel(AUDIO_QUEUE_CAPACITY);
            let (ctx, crx) = mpsc::channel();
            cmd_tx.push(ctx);
            audio_rx = Some(rx);
            let packets = packets.clone();
            let tracks = tracks.clone();
            let stop = Arc::clone(&stop);
            threads.push(std::thread::spawn(move || {
                crate::decode_thread::audio_loop(packets, tracks, tx, stop, crx);
            }));
        }

        // 音频输出设备不需要在 open 时一定可用：拿不到就降级成「只解码不发声」，
        // 控制 API 仍然存在（写共享音量句柄时没有接收方，安静地无操作）。
        #[cfg(feature = "audio")]
        let mut audio_sink = None;
        #[cfg(feature = "audio")]
        let mut volume_handle = None;
        #[cfg(feature = "audio")]
        let mut output_format = OutputSampleFormat::I16;
        #[cfg(feature = "audio")]
        if options.audio {
            if let Some(track) = tracks
                .iter()
                .find(|t| t.sample_rate.is_some() && t.channels.is_some())
            {
                let sample_rate = track.sample_rate.unwrap();
                let channels = track.channels.unwrap();
                for fmt in [OutputSampleFormat::F32, OutputSampleFormat::I16] {
                    match AudioSink::open(sample_rate, channels, fmt) {
                        Ok(sink) => {
                            volume_handle = Some(sink.volume_handle());
                            audio_sink = Some(sink);
                            output_format = fmt;
                            break;
                        }
                        Err(e) => eprintln!("[zephyra-media] 音频设备不支持 {fmt:?}: {e}"),
                    }
                }
            }
        }

        Ok(Self {
            video_rx,
            audio_rx,
            cmd_tx,
            epoch,
            stop,
            threads,
            clock,
            pending_video: Mutex::new(None),
            lock_failures: AtomicU32::new(0),
            tracks,
            #[cfg(feature = "dynamic")]
            library_report,
            #[cfg(feature = "audio")]
            audio_sink,
            #[cfg(feature = "audio")]
            volume_handle,
            #[cfg(feature = "audio")]
            output_format,
            #[cfg(feature = "audio")]
            volume: AtomicU32::new(volume_bits(1.0)),
            #[cfg(feature = "audio")]
            muted: AtomicBool::new(false),
            #[cfg(feature = "audio")]
            audio_paused: AtomicBool::new(false),
        })
    }

    pub fn tracks(&self) -> &[MediaTrackInfo] {
        &self.tracks
    }

    pub fn clock(&self) -> &Arc<Mutex<PresentationClock>> {
        &self.clock
    }

    /// 累计的锁竞争 / 中毒失败次数（诊断使用）。
    pub fn lock_failures(&self) -> u32 {
        self.lock_failures.load(Ordering::Relaxed)
    }

    #[cfg(feature = "dynamic")]
    pub fn library_report(&self) -> &LibraryReport {
        &self.library_report
    }

    pub fn poll_video_frame(&self) -> Option<VideoFrameSource> {
        let rx = self.video_rx.as_ref()?;
        try_recv_current(rx, self.epoch.load(Ordering::Acquire))
    }

    pub fn poll_audio_frame(&self) -> Option<crate::audio_frames::AudioFrame> {
        let rx = self.audio_rx.as_ref()?;
        try_recv_current(rx, self.epoch.load(Ordering::Acquire))
    }

    /// 按时钟取当前应显示的视频帧。
    ///
    /// 未到显示时间的帧会留在 `pending_video` 里，下次调用再判断；不再丢弃，
    /// 避免按 PTS 播放时几乎每帧都被误丢。
    pub fn present_video_frame(&self) -> Option<VideoFrameSource> {
        let mut pending = match self.pending_video.try_lock() {
            Ok(g) => g,
            Err(_) => {
                self.lock_failures.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };
        let frame = match pending.take() {
            Some(f) => f,
            None => self.poll_video_frame()?,
        };
        let delta = {
            let c = match self.clock.try_lock() {
                Ok(g) => g,
                Err(_) => {
                    self.lock_failures.fetch_add(1, Ordering::Relaxed);
                    // 帧已从 pending 取出，放回以免丢失。
                    *pending = Some(frame);
                    return None;
                }
            };
            c.delta_us(frame.timestamp())
        };
        if delta > 0 {
            *pending = Some(frame);
            return None;
        }
        Some(frame)
    }

    /// 跳到 `media_us`。三件事必须一起做，缺一就是 A/V 不同步：
    /// 1. 时钟跳转（`PresentationClock::seek` 保留暂停状态）；
    /// 2. 帧代数 +1 并清掉 `pending_video` —— 跳转前排队的旧帧不能再显示；
    /// 3. 给每个解码线程下达 Seek，让它重置解码器并从目标时间重新解。
    pub fn seek(&self, media_us: i64) {
        if !apply_clock_seek(&self.clock, media_us, &self.lock_failures) {
            return;
        }
        clear_pending_video(&self.pending_video, &self.lock_failures);
        #[cfg(feature = "audio")]
        if let Some(sink) = &self.audio_sink {
            sink.clear();
        }
        let epoch = next_epoch(&self.epoch);
        for tx in &self.cmd_tx {
            let _ = tx.send(Command::Seek { media_us, epoch });
        }
    }

    pub fn pause(&self) {
        if let Ok(mut c) = self.clock.lock() {
            c.pause();
        } else {
            self.lock_failures.fetch_add(1, Ordering::Relaxed);
        }
        // 只停时钟不够：pump_audio 仍会把队列里的 PCM 一路送进设备。
        #[cfg(feature = "audio")]
        self.audio_paused.store(true, Ordering::Release);
        clear_pending_video(&self.pending_video, &self.lock_failures);
        // 换代数 + 清空队列 + 通知解码线程停止，三者缺一都会漏出暂停前的声音。
        let epoch = next_epoch(&self.epoch);
        #[cfg(feature = "audio")]
        if let Some(rx) = &self.audio_rx {
            drain_stale(rx);
        }
        #[cfg(feature = "audio")]
        if let Some(sink) = &self.audio_sink {
            sink.clear();
        }
        for tx in &self.cmd_tx {
            let _ = tx.send(Command::Pause { epoch });
        }
    }

    pub fn resume(&self) {
        if let Ok(mut c) = self.clock.lock() {
            c.resume();
        } else {
            self.lock_failures.fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(feature = "audio")]
        self.audio_paused.store(false, Ordering::Release);
        clear_pending_video(&self.pending_video, &self.lock_failures);
        // 再换一次代数：暂停期间解出、或暂停瞬间没来得及清掉的旧帧都不会播出。
        let epoch = next_epoch(&self.epoch);
        #[cfg(feature = "audio")]
        if let Some(rx) = &self.audio_rx {
            drain_stale(rx);
        }
        for tx in &self.cmd_tx {
            let _ = tx.send(Command::Resume { epoch });
        }
    }

    /// 回到起点。旧代码只给解码线程发命令，时钟和 pending_video 都没动，
    /// 于是跳转后第一帧仍按旧 PTS 等待 → 长时间黑屏 / A/V 错位。
    pub fn reset(&self) {
        if !apply_clock_reset(&self.clock, &self.lock_failures) {
            return;
        }
        clear_pending_video(&self.pending_video, &self.lock_failures);
        #[cfg(feature = "audio")]
        if let Some(sink) = &self.audio_sink {
            sink.clear();
        }
        #[cfg(feature = "audio")]
        self.audio_paused.store(false, Ordering::Release);
        let epoch = next_epoch(&self.epoch);
        #[cfg(feature = "audio")]
        if let Some(rx) = &self.audio_rx {
            drain_stale(rx);
        }
        for tx in &self.cmd_tx {
            let _ = tx.send(Command::Reset { epoch });
        }
    }

    /// 当前播放位置（微秒）。播放器控件的时间/进度条读它。
    pub fn position_us(&self) -> i64 {
        self.clock.lock().map(|c| c.now_us()).unwrap_or(0)
    }

    /// 容器里最长的轨道时长（微秒）；`0` = 未知。
    pub fn duration_us(&self) -> i64 {
        self.tracks
            .iter()
            .filter_map(|t| t.duration_us)
            .max()
            .unwrap_or(0)
    }

    pub fn set_rate(&self, rate: f64) {
        if let Ok(mut c) = self.clock.lock() {
            c.set_rate(rate);
        }
    }

    pub fn rate(&self) -> f64 {
        self.clock.lock().map(|c| c.rate()).unwrap_or(1.0)
    }

    /// 音量（0..1）。写共享句柄，设备回调立刻按新值缩放，不需要重建流。
    #[cfg(feature = "audio")]
    pub fn set_volume(&self, volume: f32) {
        self.volume.store(volume_bits(volume), Ordering::Relaxed);
        self.apply_volume();
    }

    #[cfg(feature = "audio")]
    pub fn volume(&self) -> f32 {
        bits_volume(self.volume.load(Ordering::Relaxed))
    }

    #[cfg(feature = "audio")]
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
        self.apply_volume();
    }

    #[cfg(feature = "audio")]
    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    #[cfg(feature = "audio")]
    fn apply_volume(&self) {
        if let Some(handle) = &self.volume_handle {
            let effective = if self.muted() { 0.0 } else { self.volume() };
            handle.store(volume_bits(effective), Ordering::Relaxed);
        }
    }

    /// 把解码好的 PCM 帧送进音频设备。宿主每帧调一次。
    #[cfg(feature = "audio")]
    pub fn pump_audio(&self) {
        let Some(sink) = &self.audio_sink else {
            return;
        };
        if self.audio_paused.load(Ordering::Acquire) {
            return;
        }
        while let Some(frame) = self.poll_audio_frame() {
            let bytes = crate::audio_output::interleave(&frame, self.output_format);
            if bytes.is_empty() {
                continue;
            }
            // 环形缓冲满时 write_all 返回 Err(已写入数)。不能再往外排空：
            // 剩下的帧留着下一帧再送，比静默丢掉整段 PCM 好。
            if let Err(written) = sink.write_all(&bytes) {
                eprintln!(
                    "[zephyra-media] 音频环形缓冲满：本帧丢弃 {} / {} 字节，暂停排空待设备追上",
                    bytes.len() - written,
                    bytes.len()
                );
                break;
            }
        }
    }

    /// 是否真的有音频输出设备（没有也能播画面，只是静音）。
    #[cfg(feature = "audio")]
    pub fn has_audio_output(&self) -> bool {
        self.audio_sink.is_some()
    }
}

impl Drop for MediaPlayer {
    fn drop(&mut self) {
        // 原子标志广播给所有线程；不再往共享 channel 发一条会被某个线程独吞的 Stop。
        self.stop.store(true, Ordering::Release);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

pub(crate) fn is_stop(stop: &Arc<AtomicBool>) -> bool {
    stop.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_epoch_frames_are_discarded_until_current_arrives() {
        let (tx, rx) = mpsc::sync_channel::<Stamped<u32>>(8);
        tx.send(Stamped {
            epoch: 1,
            frame: 10,
        })
        .unwrap();
        tx.send(Stamped {
            epoch: 2,
            frame: 20,
        })
        .unwrap();
        tx.send(Stamped {
            epoch: 3,
            frame: 30,
        })
        .unwrap();
        assert_eq!(try_recv_current(&rx, 3), Some(30));
        assert_eq!(try_recv_current(&rx, 3), None);
    }

    #[test]
    fn seek_and_reset_each_advance_the_frame_epoch() {
        let epoch = AtomicU64::new(0);
        assert_eq!(next_epoch(&epoch), 1);
        assert_eq!(next_epoch(&epoch), 2);
        assert_eq!(next_epoch(&epoch), 3);
    }

    #[test]
    fn seek_command_carries_target_and_epoch() {
        let (tx, rx) = mpsc::channel();
        tx.send(Command::Seek {
            media_us: 1_234,
            epoch: 7,
        })
        .unwrap();
        match rx.try_recv().unwrap() {
            Command::Seek { media_us, epoch } => {
                assert_eq!(media_us, 1_234);
                assert_eq!(epoch, 7);
            }
            Command::Reset { .. } | Command::Pause { .. } | Command::Resume { .. } => {
                panic!("wrong command kind")
            }
        }
        tx.send(Command::Reset { epoch: 8 }).unwrap();
        assert!(matches!(
            rx.try_recv().unwrap(),
            Command::Reset { epoch: 8 }
        ));
        tx.send(Command::Pause { epoch: 9 }).unwrap();
        assert!(matches!(
            rx.try_recv().unwrap(),
            Command::Pause { epoch: 9 }
        ));
        tx.send(Command::Resume { epoch: 10 }).unwrap();
        assert!(matches!(
            rx.try_recv().unwrap(),
            Command::Resume { epoch: 10 }
        ));
    }

    #[test]
    fn seek_preserves_paused_state_but_reset_clears_it() {
        // 播放器控制面的状态机：seek 保持暂停，reset 从头且解除暂停。
        let mut clock = PresentationClock::new();
        clock.pause();
        clock.seek(500_000);
        assert!(clock.is_paused());
        assert_eq!(clock.now_us(), 500_000);
        clock.reset();
        assert!(!clock.is_paused());
        assert!(clock.now_us() < 100_000);
    }

    #[test]
    fn poisoned_clock_seek_fails_without_advancing_epoch() {
        let clock = Arc::new(Mutex::new(PresentationClock::new()));
        let poison = Arc::clone(&clock);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = poison.lock().unwrap();
            panic!("poison the clock lock");
        }));
        assert!(clock.is_poisoned());

        let failures = AtomicU32::new(0);
        // 锁失败时 helper 返回 false，调用方据此提前 return：代数不推进、命令不广播，只计数。
        assert!(!apply_clock_seek(&clock, 500_000, &failures));
        assert_eq!(failures.load(Ordering::Relaxed), 1);
        assert!(!apply_clock_reset(&clock, &failures));
        assert_eq!(failures.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn pause_resume_drains_pre_pause_frames_and_rejects_stale_epoch() {
        // 模拟暂停→恢复：暂停前已排队的帧被 drain_stale 清掉；暂停期间产生的帧
        // 带着暂停时的代数，恢复后代数已变，try_recv_current 也不会把它们播出。
        let (tx, rx) = mpsc::sync_channel::<Stamped<u32>>(8);
        tx.send(Stamped {
            epoch: 7,
            frame: 11,
        })
        .unwrap();
        tx.send(Stamped {
            epoch: 7,
            frame: 12,
        })
        .unwrap();

        let epoch = AtomicU64::new(7);
        let pause_epoch = next_epoch(&epoch);
        drain_stale(&rx);
        assert!(rx.try_recv().is_err());

        let resume_epoch = next_epoch(&epoch);
        tx.send(Stamped {
            epoch: pause_epoch,
            frame: 13,
        })
        .unwrap();
        tx.send(Stamped {
            epoch: resume_epoch,
            frame: 14,
        })
        .unwrap();
        assert_eq!(try_recv_current(&rx, resume_epoch), Some(14));
        assert_eq!(try_recv_current(&rx, resume_epoch), None);
    }
}
