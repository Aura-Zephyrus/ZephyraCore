//! 指针事件词汇表与固定容量指针表。
//!
//! 设计约束（性能预算）：
//! - [`PointerEvent`] 为 **40 字节** `Copy` 值（x86_64 当前 Rust 布局，原为 32 字节，
//!   新增 `pressure` / `contact_width` / `contact_height` 三个 `f32`；`repr(Rust)`
//!   允许编译器重排字段，故实测增量小于 12 字节），按值传递零开销；
//! - 指针表为固定 8 槽数组：无 `HashMap`、无堆分配、无哈希计算，缓存友好；
//!   单次事件处理为 O(MAX_POINTERS) 线性扫描（≤8 次比较，分支可预测）。
//!
//! # 压力与接触几何（掌面拒绝）
//!
//! 触控 / 笔事件携带 `pressure`（0.0..=1.0）与接触区尺寸 `contact_width` /
//! `contact_height`（客户区物理像素）。两者的来源**不对称**，调用方必须区分：
//!
//! - `pressure`：Windows 的 `WM_POINTER` 路径能从 `GetPointerTouchInfo` /
//!   `GetPointerPenInfo` 拿到真实压力；winit 的 `Force::normalized()` 把它规整到
//!   0.0..=1.0。OS 没给（旧 `WM_TOUCH` 路径、鼠标）时用 [`DEFAULT_POINTER_PRESSURE`]。
//! - `contact_width` / `contact_height`：**winit 0.30 的 `Touch` 结构不暴露接触几何**
//!   （Windows 的 `POINTER_TOUCH_INFO::rcContact` 被 winit 丢弃），因此宿主一律填
//!   [`UNKNOWN_CONTACT_SIZE`]。掌面拒绝必须走「≥4 个接触点 + 跨度 < 300px」的
//!   多点 id 回退启发式，**不能**依赖接触面积。
//!
//! # 与官方触控指南的对应
//!
//! 指针事件取自 Windows 触控交互开发人员指南的「指针事件」一节：
//! **按下 / 抬起 / 移动 / 进入 / 退出 / 取消 / 捕获丢失 / 滚轮**。
//! 本模块覆盖「按下 / 抬起 / 移动 / 取消 / 捕获丢失」五类 —— 「进入 / 退出」
//! 在保留式 UI 里由命中测试的悬停变化表达，滚轮走另一条通道
//! （[`crate::input::router`] 之外的 scroll）。
//! 「捕获丢失」是终态而非布尔标记：它和「取消」都要回滚按下态，但路由层给出
//! **两条不同的事件**，且两者都绝不合成点击。
//!
//! 指南的两条硬要求落在本模块上：
//!
//! 1. **触控是双状态的**（没有悬停）—— 见 [`PointerSource::Touch`]。
//! 2. **取消必须区别于抬起** —— 见 [`PointerPhase::Cancel`]。

/// 指针来源（OS 层判定）。
///
/// # 触控没有悬停
///
/// 指南：「触控使用双状态模式：显示设备的触控表面要么处于触控状态（打开），
/// 要么处于非触控状态（关闭）。**没有可触发其他视觉反馈的悬停状态**。」
///
/// 而鼠标/笔是三状态（向上 / 向下 / 悬停）。所以「这个来源能不能产生悬停」
/// 不是样式问题而是**输入语义**问题 —— 触控按下时给的是**按下**反馈，
/// 不是悬停反馈。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerSource {
    /// 触摸屏。
    ///
    /// 没有悬停状态；也没有「右键」—— 右键由系统手势产生，不走这里。
    Touch,
    /// 笔 / 触笔。
    ///
    /// 三状态（悬停 + 按下），但**笔尖接触前**的悬停应当被应用忽略
    /// （笔尖落下时不应触发「悬停 ⇒ 点击」这类副作用）。
    Pen,
    /// 鼠标。
    Mouse,
}

impl PointerSource {
    /// 这个来源**能不能**产生悬停状态。
    ///
    /// 触控不能（双状态，见 [`PointerSource`] 的文档）。
    #[inline]
    pub fn can_hover(self) -> bool {
        !matches!(self, PointerSource::Touch)
    }
}

/// 指针相位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerPhase {
    Down,
    Move,
    Up,
    /// 交互被**异常取消**。
    ///
    /// # 为什么必须有它
    ///
    /// 指南把「指针取消」列为指针事件之一：「在**异常失去**触控交互时发生」。
    /// Windows 11 默认把三指 / 四指手势交给系统（窗口切换、虚拟桌面…）——
    /// 那时应用收到的是**取消**，不是抬起。
    ///
    /// ⚠️ **取消不是抬起**。若把它当抬起处理：手指还没抬起、系统就接管了
    /// 手势 ⇒ 应用以为用户松手了 ⇒ **误提交一次点击**（按下的按钮被点掉）。
    ///
    /// 正确的语义是「**这一下不算数**」：清掉按下态、**不**产出点击。
    Cancel,
    /// 指针捕获**丢失**（A06，Win32 `WM_POINTERCAPTURECHANGED` 的核心对应）。
    ///
    /// # 与 `Cancel` 的区别
    ///
    /// `Cancel` 是「交互被系统**异常抢走**」（三指/四指系统手势）；
    /// `CaptureLost` 是「窗口**不再收到**这根指针的后续事件」（捕获被别的窗口/
    /// 系统接管）。两者都要做**按下态回滚**，且都**绝不**合成点击，但它们是
    /// **两条不同的路由事件**：
    ///
    /// - `Cancel` → `RoutedEvent::Release { released: None }`
    /// - `CaptureLost` → `RoutedEvent::CaptureLost { pressed }`
    ///
    /// 宿主若要区分「系统抢走手势」与「捕获丢失」（例如前者给系统动画、后者
    /// 回滚拖拽预览），可以分别监听。MCP 的 `touch cancel` 是 **A19**（只映射到
    /// `Cancel`），**不是**本变体 —— 别用桥的取消命令声称验证了捕获丢失。
    CaptureLost,
}

/// 鼠标、或 OS 没有报告压力时使用的默认压力（量程中点）。
///
/// 注意：这是**哨兵值**而非「用户真的用了半力」。调用方不应把它当成真实压力
/// 去做笔宽映射（笔宽可用移动距离 / 速度替代）。
pub const DEFAULT_POINTER_PRESSURE: f32 = 0.5;

/// 接触几何未知时填的值（像素）。
///
/// winit 0.30 的 `Touch` 不带接触宽高，因此 Windows 宿主恒填此值。值为 0 表示
/// 「OS 未提供」，掌面拒绝须改用多点 id 回退启发式。
pub const UNKNOWN_CONTACT_SIZE: f32 = 0.0;

/// 单个指针事件（`Copy`，按值传递零开销；x86_64 当前布局 40 字节）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerEvent {
    /// 指针身份。同一根手指在按下→移动→抬起之间**不变**。
    ///
    /// ⚠️ 触控的 id **允许多点并存**（每根手指一个）—— 这正是多点触控的
    /// 基础。鼠标恒为 0。
    pub id: u64,
    pub x: f32,
    pub y: f32,
    pub phase: PointerPhase,
    pub source: PointerSource,
    /// 事件发生时刻（**单调**毫秒）。
    ///
    /// # 为什么指针事件要带时刻
    ///
    /// 静态手势（轻点 / 双击 / 长按）是**计时**的 —— 指南把它们列进 Windows
    /// 的标准手势集（Tap / DoubleTap / Holding）。计时判据必须有一个**统一**
    /// 的时钟：宿主各有各的时钟（`Instant` / `GetTickCount`），而识别器住在
    /// 核心里、不认识宿主。把时刻放进事件里，识别器就不必知道宿主是谁。
    ///
    /// 单调时钟的另一个理由：系统时间被改（对时、时区切换）不该让手势判据
    /// 突然失效。
    pub time_ms: u64,
    /// 归一化压力，范围 0.0..=1.0。
    ///
    /// 触控 / 笔来自 OS 的真实压力；鼠标与 OS 未报告压力时为
    /// [`DEFAULT_POINTER_PRESSURE`]。
    pub pressure: f32,
    /// 接触区宽度（客户区物理像素）。
    ///
    /// winit 0.30 不提供接触几何 ⇒ 恒为 [`UNKNOWN_CONTACT_SIZE`]。
    pub contact_width: f32,
    /// 接触区高度（客户区物理像素）。
    ///
    /// winit 0.30 不提供接触几何 ⇒ 恒为 [`UNKNOWN_CONTACT_SIZE`]。
    pub contact_height: f32,
}

/// 同时跟踪的指针上限。触控设备实际 ≤10 点；手势消费 ≤2 点。
pub const MAX_POINTERS: usize = 8;

// ─────────── 指针元数据 sidecar ───────────
//
// 热路径的 [`PointerEvent`] 必须保持 40 字节（模块头的性能预算），因此
// 「这根指针是不是主指针 / 属于第几个输入帧 / 见过多少历史 / 是否低置信度」
// 这类**不参与手势判据热路径**的信息放进按 `pointer_id` 索引的 sidecar。

/// `PointerMeta.flags` 位：这个 id 来自触摸（掌面启发式只统计触摸接触点）。
pub const POINTER_META_FLAG_TOUCH: u8 = 1 << 0;
/// `PointerMeta.flags` 位：低置信度接触（掌面拒绝命中后由 sidecar 置位）。
pub const POINTER_META_FLAG_LOW_CONFIDENCE: u8 = 1 << 1;

/// 掌面拒绝的活跃接触点下限（C07）：少于这个数不做启发式。
pub const PALM_MIN_CONTACTS: usize = 4;
/// 掌面拒绝的包围跨度上限（物理 px）：跨度小于它才算「掌面」而不是多指操作。
///
/// 指南的回退判据正是「≥4 个接触点 + 跨度 < 300px」。跨度取包围盒宽/高的较大
/// 值 —— 手指摊开贴住屏幕时宽高都会很小，而真正的多指操作（例如两指缩放）
/// 触点是分开的。
pub const PALM_SPAN_PX: f32 = 300.0;

/// 单个指针的**元数据**（不进 40 字节的 [`PointerEvent`]）。
///
/// 由 [`PointerMetaStore`] 在 Down 时登记、Move 时累计历史、Up/Cancel/
/// CaptureLost 时注销。`InputRouter` 通过 `pointer_meta(id)` / `pointer_metas()`
/// 暴露它，供宿主填入应用面 `InputState`（该字段由 fx / 可观测性所有者接线，
/// 本组只提供核心侧数据源，详见 `frame_id` 说明）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PointerMeta {
    /// 与 [`PointerEvent::id`] 相同的指针身份。
    pub pointer_id: u64,
    /// 当前**主**接触：最先按下且仍未抬起的那一根。它抬起后按 `frame_id`
    /// 最早者递补。
    pub is_primary: bool,
    /// 输入帧序号（Down 时分配，从 1 递增）。同一根手指的
    /// Down→Move→Up 共用同一个值；原生 `WM_POINTER` 路径下同一 OS 帧的多个
    /// 接触点将来可共享它，当前核心按 Down 逐个分配。
    pub frame_id: u64,
    /// 这根指针累计收到的事件数（Down 记 1，之后每个 Move/Up/Cancel/
    /// CaptureLost 加 1）。用于诊断「历史是否足够」，不参与手势阈值。
    pub history_count: u32,
    /// [`POINTER_META_FLAG_TOUCH`] / [`POINTER_META_FLAG_LOW_CONFIDENCE`] 等标志位。
    pub flags: u8,
}

impl PointerMeta {
    /// 是否来自触摸。
    #[inline]
    pub fn is_touch(&self) -> bool {
        self.flags & POINTER_META_FLAG_TOUCH != 0
    }

    /// 是否被掌面启发式判为低置信度。
    #[inline]
    pub fn is_low_confidence(&self) -> bool {
        self.flags & POINTER_META_FLAG_LOW_CONFIDENCE != 0
    }

    /// 置位/清除低置信度标志。
    #[inline]
    pub fn set_low_confidence(&mut self, low: bool) {
        if low {
            self.flags |= POINTER_META_FLAG_LOW_CONFIDENCE;
        } else {
            self.flags &= !POINTER_META_FLAG_LOW_CONFIDENCE;
        }
    }
}

#[derive(Clone, Copy)]
struct Slot {
    id: u64,
    x: f32,
    y: f32,
}

/// 固定容量指针表：以 O(n)（n ≤ 8）数组扫描替代 `HashMap`，
/// 热路径零哈希、零分配、零 rehash。
#[derive(Clone)]
pub(crate) struct PointerTable {
    slots: [Option<Slot>; MAX_POINTERS],
    count: u8,
}

impl PointerTable {
    pub(crate) fn new() -> Self {
        Self {
            slots: [None; MAX_POINTERS],
            count: 0,
        }
    }

    /// 当前活跃指针数（维护的计数，O(1)）。
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.count as usize
    }

    /// Down：同 ID 原位覆盖（缺失 Up 的重复 Down），否则占用空槽；表满时忽略（防御兜底）。
    pub(crate) fn down(&mut self, id: u64, x: f32, y: f32) {
        // 先查同 ID（避免两遍扫描顺序导致同 ID 重复占槽）
        for slot in self.slots.iter_mut() {
            if let Some(s) = *slot {
                if s.id == id {
                    *slot = Some(Slot { id, x, y });
                    return;
                }
            }
        }
        for slot in self.slots.iter_mut() {
            if slot.is_none() {
                *slot = Some(Slot { id, x, y });
                self.count += 1;
                return;
            }
        }
    }

    /// Move：仅当指针已在表中才更新（未知 ID 的 Move 被忽略，与旧语义一致）。
    #[inline]
    pub(crate) fn move_pointer(&mut self, id: u64, x: f32, y: f32) -> bool {
        for slot in self.slots.iter_mut() {
            if let Some(s) = *slot {
                if s.id == id {
                    *slot = Some(Slot { id, x, y });
                    return true;
                }
            }
        }
        false
    }

    /// Up / Cancel：移除指针；返回该 ID 是否存在（不存在则调用方跳过手势通知）。
    pub(crate) fn up(&mut self, id: u64) -> bool {
        for slot in self.slots.iter_mut() {
            if let Some(s) = *slot {
                if s.id == id {
                    *slot = None;
                    self.count -= 1;
                    return true;
                }
            }
        }
        false
    }

    /// 按 ID 查询位置。
    #[inline]
    pub(crate) fn position_of(&self, id: u64) -> Option<(f32, f32)> {
        for s in self.slots.iter().flatten() {
            if s.id == id {
                return Some((s.x, s.y));
            }
        }
        None
    }

    /// 第 n 个活跃指针（槽位序，确定性）。n 越界 → `None`。
    #[inline]
    pub(crate) fn nth(&self, n: usize) -> Option<(u64, f32, f32)> {
        self.slots.iter().flatten().nth(n).map(|s| (s.id, s.x, s.y))
    }

    /// 全部活跃指针（槽位序，确定性）。
    #[inline]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u64, f32, f32)> + '_ {
        self.slots.iter().flatten().map(|s| (s.id, s.x, s.y))
    }
}

/// `PointerMeta` 的定长 sidecar，以 `pointer_id` 索引（无哈希、无堆分配）。
///
/// 与 [`PointerTable`] 同步维护，但**不复制任何热路径字段** —— `PointerEvent`
/// 因此保持 40 字节。
#[derive(Clone)]
pub(crate) struct PointerMetaStore {
    entries: [Option<PointerMeta>; MAX_POINTERS],
    next_frame_id: u64,
    /// 掌面启发式一旦命中就锁存，直到**所有接触点抬起后的下一次 Down** 才解除。
    ///
    /// 为什么不随接触点减少立即解除：第 4 根手指按下时命中掌面，随后 4 根手指
    /// 陆续抬起；若第 4 次 Up 时锁存已清掉，那一下就会合成一次点击 —— 正是
    /// 「手掌按在屏幕上却误触按钮」的故障。
    palm_latched: bool,
}

impl PointerMetaStore {
    pub(crate) fn new() -> Self {
        Self {
            entries: [None; MAX_POINTERS],
            next_frame_id: 0,
            palm_latched: false,
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.entries.iter().filter(|e| e.is_some()).count()
    }

    /// 登记一次 Down。新的一轮（上一轮所有指针都已抬起）会清掉掌面锁存。
    /// 返回分配给这次 Down 的 `frame_id`。
    pub(crate) fn down(&mut self, id: u64, source: PointerSource) -> u64 {
        // 先取不可变快照：下面要拿 entries.iter_mut()，在可变借用存活期间
        // 再调 self.primary_id() 会触发 E0502。primary 在这几行之间不会变化。
        let existing_primary = self.primary_id();
        if self.len() == 0 {
            self.palm_latched = false;
        }
        // 同 id 的重复 Down（缺 Up 的外设行为）原位覆盖，不新增帧号之外的槽。
        if let Some(meta) = self
            .entries
            .iter_mut()
            .find_map(|e| e.as_mut().filter(|m| m.pointer_id == id))
        {
            self.next_frame_id += 1;
            meta.frame_id = self.next_frame_id;
            meta.history_count = 1;
            meta.is_primary = existing_primary.is_none_or(|p| p == id);
            if source == PointerSource::Touch {
                meta.flags |= POINTER_META_FLAG_TOUCH;
            }
            return meta.frame_id;
        }
        let is_primary = self.primary_id().is_none();
        self.next_frame_id += 1;
        let frame_id = self.next_frame_id;
        let flags = if source == PointerSource::Touch {
            POINTER_META_FLAG_TOUCH
        } else {
            0
        };
        let meta = PointerMeta {
            pointer_id: id,
            is_primary,
            frame_id,
            history_count: 1,
            flags,
        };
        // 找一个空槽（满表时忽略，与 PointerTable 的防御兜底一致）。
        if let Some(slot) = self.entries.iter_mut().find(|e| e.is_none()) {
            *slot = Some(meta);
        }
        frame_id
    }

    /// 累计一次事件历史。未知 id 忽略。
    #[inline]
    pub(crate) fn note_event(&mut self, id: u64) {
        if let Some(meta) = self
            .entries
            .iter_mut()
            .find_map(|e| e.as_mut().filter(|m| m.pointer_id == id))
        {
            meta.history_count = meta.history_count.saturating_add(1);
        }
    }

    /// 注销一个指针。主指针抬起时，`frame_id` 最早的剩余指针递补为主。
    pub(crate) fn remove(&mut self, id: u64) {
        let was_primary = self.get(id).map(|m| m.is_primary).unwrap_or(false);
        if let Some(slot) = self
            .entries
            .iter_mut()
            .find(|e| e.as_ref().is_some_and(|m| m.pointer_id == id))
        {
            *slot = None;
        }
        if was_primary {
            let successor = self
                .entries
                .iter()
                .filter_map(|e| *e)
                .min_by_key(|m| m.frame_id)
                .map(|m| m.pointer_id);
            if let Some(succ) = successor {
                if let Some(meta) = self
                    .entries
                    .iter_mut()
                    .find_map(|e| e.as_mut().filter(|m| m.pointer_id == succ))
                {
                    meta.is_primary = true;
                }
            }
        }
    }

    #[inline]
    pub(crate) fn get(&self, id: u64) -> Option<PointerMeta> {
        self.entries
            .iter()
            .filter_map(|e| *e)
            .find(|m| m.pointer_id == id)
    }

    #[inline]
    pub(crate) fn iter(&self) -> impl Iterator<Item = PointerMeta> + '_ {
        self.entries.iter().filter_map(|e| *e)
    }

    #[inline]
    pub(crate) fn primary_id(&self) -> Option<u64> {
        self.entries
            .iter()
            .filter_map(|e| *e)
            .find(|m| m.is_primary)
            .map(|m| m.pointer_id)
    }

    #[inline]
    pub(crate) fn palm_active(&self) -> bool {
        self.palm_latched
    }

    /// 当前活跃的**触摸**接触点数（掌面拒绝的计数来源）。
    #[inline]
    pub(crate) fn active_touch_count(&self) -> usize {
        self.entries
            .iter()
            .filter_map(|e| *e)
            .filter(|m| m.is_touch())
            .count()
    }

    /// 掌面启发式（C07）：活跃**触摸**接触点 ≥4 且包围跨度 <300px ⇒ 低置信度。
    ///
    /// 命中后锁存，并给所有活跃接触点置 `POINTER_META_FLAG_LOW_CONFIDENCE`；
    /// 调用方（recognizer / router）据此抑制 Tap / Click。返回当前是否低置信度。
    pub(crate) fn apply_palm(&mut self, table: &PointerTable) -> bool {
        if !self.palm_latched {
            let (mut n, mut min_x, mut min_y, mut max_x, mut max_y) =
                (0usize, f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for (id, x, y) in table.iter() {
                if !self.get(id).is_some_and(|m| m.is_touch()) {
                    continue;
                }
                n += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
            let span = (max_x - min_x).max(max_y - min_y);
            if n >= PALM_MIN_CONTACTS && span < PALM_SPAN_PX {
                self.palm_latched = true;
            }
        }
        let low = self.palm_latched;
        if low {
            // 只给仍在册的接触点置位；已抬起的 id 留着 low 位也无害（下次
            // Down 会原位重建），但这里顺手清掉，避免 sidecar 快照误导应用。
            for meta in self.entries.iter_mut().filter_map(|e| e.as_mut()) {
                meta.set_low_confidence(table.position_of(meta.pointer_id).is_some());
            }
        }
        low
    }

    /// 全量复位。
    pub(crate) fn clear(&mut self) {
        *self = Self::new();
    }
}

#[cfg(test)]
#[path = "../../tests/unit/pointer.rs"]
mod tests;
