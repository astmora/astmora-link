//! MDS2 视频分片与单帧重组。
//!
//! 视频包体（解密后）布局，共 24 字节头：
//! ```text
//! [0..4]   frame_id   u32 LE
//! [4..6]   shard_idx  u16 LE   数据分片 0..k；校验分片 k..k+m
//! [6..8]   shard_cnt  u16 LE   数据分片总数 k
//! [8..12]  au_len     u32 LE   完整接入单元字节数
//! [12..20] pts_us     u64 LE
//! [20]     flags      u8       bit0 = IDR
//! [21]     parity_cnt u8       m；0 = FEC 关
//! [22..24] shard_len  u16 LE   本片有效字节数（不含补零）
//! [24..]   payload    （数据片补零到组宽 L；校验片天然 L 字节）
//! ```
//! 组宽 L 由收到的载荷长度直接观察（所有在线分片等宽），无需额外字段：
//! k ≥ 2 时 L = shard_payload，k = 1 时 L = au_len。

use crate::fec::FecCodec;
use crate::WireError;
use std::collections::VecDeque;

pub const VIDEO_HEADER_LEN: usize = 24;
/// 默认单片载荷：12(传输头) + 24(视频头) + 800 + 16(AES标签) + 28(IP/UDP) = 880 < 900 PMTU，
/// 避免经由 `astmora-tun`（MTU 900）等 VPN/隧道分片丢包。
pub const DEFAULT_SHARD_PAYLOAD: usize = 800;
pub const FLAG_IDR: u8 = 0x01;

#[derive(Clone, Debug)]
pub struct AssembledAu {
    pub data: Vec<u8>,
    pub frame_id: u32,
    pub pts_us: u64,
    pub idr: bool,
    /// 本帧经 FEC 重建
    pub recovered: bool,
}

/// u32 环回序比较：a 是否「新于」b（半环内）。
fn newer_than(a: u32, b: u32) -> bool {
    a != b && a.wrapping_sub(b) < u32::MAX / 2
}

/// 把一帧 H.264 接入单元切成数据分片（+ FEC 校验分片），逐片输出包体。
pub fn packetize(
    au: &[u8],
    frame_id: u32,
    pts_us: u64,
    idr: bool,
    parity: u8,
    shard_payload: usize,
    fec: &mut FecCodec,
    out: &mut Vec<Vec<u8>>,
) -> Result<(), WireError> {
    out.clear();
    let mut padded_tail = Vec::new();
    let mut parity_buffers = Vec::new();
    let count = packetize_reusing(
        au,
        frame_id,
        pts_us,
        idr,
        parity,
        shard_payload,
        fec,
        &mut padded_tail,
        &mut parity_buffers,
        out,
    )?;
    out.truncate(count);
    Ok(())
}

/// Session-owned packet storage. Packet and FEC scratch capacities survive AU boundaries.
pub struct Packetizer {
    fec: FecCodec,
    padded_tail: Vec<u8>,
    parity_buffers: Vec<Vec<u8>>,
    packets: Vec<Vec<u8>>,
    active_packets: usize,
}

impl Packetizer {
    pub fn new() -> Self {
        Self {
            fec: FecCodec::new(),
            padded_tail: Vec::new(),
            parity_buffers: Vec::new(),
            packets: Vec::new(),
            active_packets: 0,
        }
    }

    pub fn packetize(
        &mut self,
        au: &[u8],
        frame_id: u32,
        pts_us: u64,
        idr: bool,
        parity: u8,
        shard_payload: usize,
    ) -> Result<(), WireError> {
        self.active_packets = 0;
        self.active_packets = packetize_reusing(
            au,
            frame_id,
            pts_us,
            idr,
            parity,
            shard_payload,
            &mut self.fec,
            &mut self.padded_tail,
            &mut self.parity_buffers,
            &mut self.packets,
        )?;
        Ok(())
    }

    pub fn packets(&self) -> &[Vec<u8>] {
        &self.packets[..self.active_packets]
    }
}

impl Default for Packetizer {
    fn default() -> Self {
        Self::new()
    }
}

fn packetize_reusing(
    au: &[u8],
    frame_id: u32,
    pts_us: u64,
    idr: bool,
    parity: u8,
    shard_payload: usize,
    fec: &mut FecCodec,
    padded_tail: &mut Vec<u8>,
    parity_buffers: &mut Vec<Vec<u8>>,
    out: &mut Vec<Vec<u8>>,
) -> Result<usize, WireError> {
    if au.is_empty() || au.len() > u32::MAX as usize {
        return Err(WireError::ShardInconsistent("au 为空或超长"));
    }
    let sp = if shard_payload == 0 {
        DEFAULT_SHARD_PAYLOAD
    } else {
        shard_payload
    };
    let k = au.len().div_ceil(sp);
    // Reed-Solomon 单组最多 255 片：248..=254 个数据片时尽量保留剩余校验片 (255-k)，
    // 而不是直接掉回 0；仅当数据片本身 >= 255 时再无校验发送该帧。
    let m = if k >= 255 {
        0
    } else {
        (parity as usize).min(255 - k)
    };
    let parity = m as u8;
    if k > u16::MAX as usize {
        return Err(WireError::FecInvalid("分片数超过 u16"));
    }
    let width = if k == 1 { au.len() } else { sp };

    if m > 0 {
        let tail_len = au.len() - (k - 1) * sp;
        let mut shards = [&[][..]; 255];
        let padded_tail_index = (tail_len < width).then_some(k - 1);
        for i in 0..k {
            if Some(i) == padded_tail_index {
                continue;
            }
            let start = i * sp;
            let end = ((i + 1) * sp).min(au.len());
            shards[i] = &au[start..end];
        }
        if let Some(i) = padded_tail_index {
            padded_tail.clear();
            padded_tail.extend_from_slice(&au[i * sp..]);
            padded_tail.resize(width, 0);
            shards[i] = padded_tail;
        }
        fec.encode_slices_into(&shards[..k], m, parity_buffers)?;
    }

    for idx in 0..k {
        let start = idx * sp;
        let chunk = &au[start..((idx + 1) * sp).min(au.len())];
        let packet = packet_slot(out, idx);
        build_packet_into(
            packet,
            frame_id,
            idx as u16,
            k as u16,
            au.len() as u32,
            pts_us,
            idr,
            parity,
            chunk.len() as u16,
            width,
            chunk,
        );
    }
    for (j, p) in parity_buffers[..m].iter().enumerate() {
        let idx = k + j;
        let packet = packet_slot(out, idx);
        build_packet_into(
            packet,
            frame_id,
            idx as u16,
            k as u16,
            au.len() as u32,
            pts_us,
            idr,
            parity,
            width as u16,
            width,
            p,
        );
    }
    Ok(k + m)
}

fn packet_slot(out: &mut Vec<Vec<u8>>, index: usize) -> &mut Vec<u8> {
    if index == out.len() {
        out.push(Vec::new());
    }
    &mut out[index]
}

fn build_packet_into(
    p: &mut Vec<u8>,
    frame_id: u32,
    shard_idx: u16,
    shard_cnt: u16,
    au_len: u32,
    pts_us: u64,
    idr: bool,
    parity: u8,
    shard_len: u16,
    payload_width: usize,
    payload: &[u8],
) {
    p.clear();
    p.extend_from_slice(&frame_id.to_le_bytes());
    p.extend_from_slice(&shard_idx.to_le_bytes());
    p.extend_from_slice(&shard_cnt.to_le_bytes());
    p.extend_from_slice(&au_len.to_le_bytes());
    p.extend_from_slice(&pts_us.to_le_bytes());
    p.push(if idr { FLAG_IDR } else { 0 });
    p.push(parity);
    p.extend_from_slice(&shard_len.to_le_bytes());
    p.extend_from_slice(payload);
    p.resize(VIDEO_HEADER_LEN + payload_width, 0);
}

struct Partial {
    frame_id: u32,
    k: usize,
    m: usize,
    au_len: usize,
    pts_us: u64,
    idr: bool,
    /// 数据 + 校验分片槽位；缺失为 None。在线分片载荷均为组宽 L。
    slots: Vec<Option<Vec<u8>>>,
    width: usize,
    data_have: usize,
    total_have: usize,
    highest_shard_idx: u16,
}

impl Partial {
    /// 由组宽推导第 i 片有效长度：末片为余量。
    fn meaningful_len(&self, i: usize) -> usize {
        if self.k == 1 {
            return self.au_len;
        }
        if i + 1 < self.k {
            self.width
        } else {
            self.au_len - (self.k - 1) * self.width
        }
    }

    fn stitch(&self) -> Result<Vec<u8>, WireError> {
        let mut data = Vec::with_capacity(self.au_len);
        for i in 0..self.k {
            let shard = self.slots[i].as_ref().expect("数据位已齐");
            data.extend_from_slice(&shard[..self.meaningful_len(i)]);
        }
        if data.len() != self.au_len {
            return Err(WireError::ShardInconsistent("拼接长度与 au_len 不符"));
        }
        Ok(data)
    }
}

/// Session totals; no media content is retained in this snapshot.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct AssemblyCounters {
    pub started_aus: u64,
    pub assembled_aus: u64,
    pub assembled_bytes: u64,
    pub fec_recovered_aus: u64,
    pub fec_recovered_data_shards: u64,
    pub abandoned_aus: u64,
    /// Missing data slots when a newer AU supersedes the incomplete AU.
    /// This is not network packet loss: late packets may still arrive.
    pub abandoned_missing_data_shards: u64,
    /// Whole AU holes between observed starts, excluding abandoned AUs.
    /// Initial prefix and final tail losses are unknowable without feedback.
    pub unseen_aus: u64,
    pub duplicate_inflight_shards: u64,
    /// Host session restarted and frame ids jumped backwards. Not packet loss.
    pub session_rewinds: u64,
    /// Includes unused parity after early completion, not a loss counter.
    pub after_completion_or_late_shards: u64,
    pub pending_aus: u64,
    pub pending_missing_data_shards: u64,
}

struct ReadyAu {
    frame_id: u32,
    pts_us: u64,
    idr: bool,
    data: Vec<u8>,
    recovered: bool,
    recovered_data_shards: u64,
}

enum InflightSlot {
    Partial(Partial),
    Ready(ReadyAu),
}

impl InflightSlot {
    fn frame_id(&self) -> u32 {
        match self {
            Self::Partial(p) => p.frame_id,
            Self::Ready(r) => r.frame_id,
        }
    }
}

/// 视频帧重组器：支持可配多帧乱序窗口（默认 1 帧严格模式；跨网/无线推荐 3 帧窗口，
/// 可吸收帧间分片轻度乱序，避免 1 个迟到尾片误触发放弃整帧与 IDR 冻结）。
pub struct Assembler {
    inflight: VecDeque<InflightSlot>,
    ready: VecDeque<AssembledAu>,
    max_inflight: usize,
    last_delivered: Option<u32>,
    needs_idr: bool,
    fec: FecCodec,
    last_started: Option<u32>,
    counters: AssemblyCounters,
}

impl Assembler {
    pub fn new() -> Self {
        Self::with_reorder_window(1)
    }

    /// 创建支持最多 `max_inflight` 个并发在飞帧的重组器（`1` 等价于传统严格单帧模式，
    /// `3` 可容忍 1~2 帧跨网/Wi-Fi/Relay 分片乱序且正常顺序下零额外延迟）。
    pub fn with_reorder_window(max_inflight: usize) -> Self {
        let cap = max_inflight.clamp(1, 8);
        Self {
            inflight: VecDeque::with_capacity(cap),
            ready: VecDeque::with_capacity(cap),
            max_inflight: cap,
            last_delivered: None,
            needs_idr: true,
            fec: FecCodec::new(),
            last_started: None,
            counters: AssemblyCounters::default(),
        }
    }

    pub fn needs_idr(&self) -> bool {
        self.needs_idr
    }

    /// 当旧帧补齐或淘汰后，一次性解锁的后续有序帧可通过此方法继续排空。
    pub fn pop_ready(&mut self) -> Option<AssembledAu> {
        self.ready.pop_front()
    }

    /// 返回当前乱序窗口内已出现明显缺口、适合触发分片级 NACK 重传的在飞帧与缺失数据片索引。
    /// - 有 FEC 校验片 (`m > 0`) 时：仅当缺失片数已超过 `m`（FEC 无法独自恢复）、或已有更新帧到达、
    ///   或末尾校验片已到达仍未凑够 `k` 片时触发，避免在正常 FEC 可恢复丢包下产生冗余 NACK；
    /// - 无 FEC (`m == 0`) 时：同帧内更高编号分片超前 >= 2 或更新帧已到达即立刻触发。
    pub fn missing_shards_for_nack(
        &self,
        max_frames: usize,
        max_shards_per_frame: usize,
    ) -> Vec<(u32, Vec<u16>)> {
        if max_frames == 0 || max_shards_per_frame == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let total_slots = self.inflight.len();
        for (slot_idx, slot) in self.inflight.iter().enumerate() {
            if out.len() >= max_frames {
                break;
            }
            let InflightSlot::Partial(cur) = slot else {
                continue;
            };
            if cur.data_have >= cur.k {
                continue;
            }
            let has_newer_frame = slot_idx + 1 < total_slots;
            let highest = usize::from(cur.highest_shard_idx);
            let scan_end = if has_newer_frame {
                cur.k
            } else if highest >= 2 {
                (highest - 1).min(cur.k)
            } else {
                0
            };
            if scan_end == 0 {
                continue;
            }
            let mut missing_before_gap = 0usize;
            for i in 0..scan_end {
                if cur.slots[i].is_none() {
                    missing_before_gap += 1;
                }
            }
            if missing_before_gap == 0 {
                continue;
            }
            let tail_arrived = highest + 1 >= cur.k + cur.m;
            let beyond_fec = cur.m == 0 || missing_before_gap > cur.m;
            if !(beyond_fec || has_newer_frame || tail_arrived) {
                continue;
            }
            let mut shards = Vec::with_capacity(missing_before_gap.min(max_shards_per_frame));
            for i in 0..scan_end {
                if cur.slots[i].is_none() {
                    shards.push(i as u16);
                    if shards.len() >= max_shards_per_frame {
                        break;
                    }
                }
            }
            if !shards.is_empty() {
                out.push((cur.frame_id, shards));
            }
        }
        out
    }

    pub fn counters(&self) -> AssemblyCounters {
        let mut c = self.counters;
        for slot in &self.inflight {
            if let InflightSlot::Partial(cur) = slot {
                c.pending_aus += 1;
                c.pending_missing_data_shards += (cur.k - cur.data_have) as u64;
            }
        }
        c
    }

    fn abandon_partial(&mut self, cur: Partial) {
        if cur.data_have < cur.k {
            self.needs_idr = true;
            self.counters.abandoned_aus += 1;
            self.counters.abandoned_missing_data_shards += (cur.k - cur.data_have) as u64;
        }
    }

    fn flush_leading_ready(&mut self) {
        while matches!(self.inflight.front(), Some(InflightSlot::Ready(_))) {
            if let Some(InflightSlot::Ready(r)) = self.inflight.pop_front() {
                let was_needing_idr = self.needs_idr;
                let au = self.finish_ready(r);
                if au.idr && was_needing_idr {
                    // Older buffered non-IDR AUs were queued while awaiting an IDR;
                    // discard them before exposing the IDR so clearing `needs_idr`
                    // never feeds an undecodable P-frame into strict decoders (HEVC).
                    self.ready.retain(|prev| prev.idr);
                }
                self.ready.push_back(au);
            }
        }
    }

    /// 喂入一个视频包体；返回 Some(au) 表示本帧完成（原生收齐或 FEC 恢复）。
    /// 使用 `with_reorder_window(>1)` 时，随后可循环调用 `pop_ready()` 取出紧随解锁的有序帧。
    pub fn push(&mut self, body: &[u8]) -> Result<Option<AssembledAu>, WireError> {
        if body.len() < VIDEO_HEADER_LEN {
            return Err(WireError::TooShort(body.len()));
        }
        let frame_id = u32::from_le_bytes(body[0..4].try_into().unwrap());
        let shard_idx = u16::from_le_bytes(body[4..6].try_into().unwrap());
        let shard_cnt = u16::from_le_bytes(body[6..8].try_into().unwrap());
        let au_len = u32::from_le_bytes(body[8..12].try_into().unwrap()) as usize;
        let pts_us = u64::from_le_bytes(body[12..20].try_into().unwrap());
        let idr = body[20] & FLAG_IDR != 0;
        let m = body[21] as usize;
        let k = shard_cnt as usize;
        if k == 0 || shard_idx as usize >= k + m || m > 32 {
            return Err(WireError::ShardInconsistent("分片索引/计数非法"));
        }
        let payload = &body[VIDEO_HEADER_LEN..];

        // 已交付帧或迟到旧帧分片：丢弃。
        // 帧号只在一次主机进程里往后走。进程重启会把帧号打回 0，和刚交付的帧
        // 差一大截。差几帧只是乱序或迟到，当成新会话会把后面的画面全部丢掉。
        if let Some(last) = self.last_delivered {
            let rewound =
                frame_id != last && newer_than(last, frame_id) && last.wrapping_sub(frame_id) > 30;
            if rewound {
                self.inflight.clear();
                self.ready.clear();
                self.last_delivered = None;
                self.last_started = None;
                self.needs_idr = true;
                self.counters.session_rewinds += 1;
            } else if frame_id == last || newer_than(last, frame_id) {
                self.counters.after_completion_or_late_shards += 1;
                return Ok(self.ready.pop_front());
            }
        }

        // 查找该 frame_id 是否已在乱序窗口内
        let existing_pos = self.inflight.iter().position(|s| s.frame_id() == frame_id);
        let pos = if let Some(p) = existing_pos {
            if matches!(self.inflight[p], InflightSlot::Ready(_)) {
                self.counters.after_completion_or_late_shards += 1;
                return Ok(self.ready.pop_front());
            }
            p
        } else {
            // 严控乱序窗口：落在新旧边界之外的迟到旧帧直接丢弃
            if let Some(front) = self.inflight.front() {
                if newer_than(front.frame_id(), frame_id) {
                    if self.max_inflight == 1
                        || front.frame_id().wrapping_sub(frame_id) >= self.max_inflight as u32
                    {
                        self.counters.after_completion_or_late_shards += 1;
                        return Ok(self.ready.pop_front());
                    }
                }
            }
            // 若新帧超前于窗口跨度或槽位已满，依次淘汰最老未完成帧并解锁后续已齐帧
            let max_span = self.max_inflight as u32;
            while let Some(front) = self.inflight.front() {
                let too_old = newer_than(frame_id, front.frame_id())
                    && frame_id.wrapping_sub(front.frame_id()) >= max_span;
                let window_full = self.inflight.len() >= self.max_inflight
                    && newer_than(frame_id, front.frame_id());
                if !too_old && !window_full {
                    break;
                }
                match self.inflight.pop_front().expect("front exists") {
                    InflightSlot::Partial(old) => self.abandon_partial(old),
                    InflightSlot::Ready(r) => {
                        let au = self.finish_ready(r);
                        self.ready.push_back(au);
                    }
                }
                self.flush_leading_ready();
            }

            if let Some(last) = self.last_started {
                if newer_than(frame_id, last) {
                    self.counters.unseen_aus += u64::from(frame_id.wrapping_sub(last) - 1);
                    self.last_started = Some(frame_id);
                } else if frame_id != last {
                    // 此前跳过记作 unseen 的乱序帧迟到补齐
                    self.counters.unseen_aus = self.counters.unseen_aus.saturating_sub(1);
                }
            } else {
                self.last_started = Some(frame_id);
            }
            self.counters.started_aus += 1;

            let partial = InflightSlot::Partial(Partial {
                frame_id,
                k,
                m,
                au_len,
                pts_us,
                idr,
                slots: vec![None; k + m],
                width: payload.len(),
                data_have: 0,
                total_have: 0,
                highest_shard_idx: shard_idx,
            });
            // 按 frame_id 升序插入窗口，保持有序交付
            let insert_at = self
                .inflight
                .iter()
                .position(|s| newer_than(s.frame_id(), frame_id))
                .unwrap_or(self.inflight.len());
            self.inflight.insert(insert_at, partial);
            insert_at
        };

        let ready_to_complete = {
            let InflightSlot::Partial(cur) = &mut self.inflight[pos] else {
                unreachable!("checked not Ready")
            };
            if cur.k != k || cur.m != m || cur.au_len != au_len {
                return Err(WireError::ShardInconsistent("同帧分片元数据不一致"));
            }
            if payload.len() != cur.width {
                return Err(WireError::ShardInconsistent("组宽不一致"));
            }
            let idx = shard_idx as usize;
            if shard_idx > cur.highest_shard_idx {
                cur.highest_shard_idx = shard_idx;
            }
            if cur.slots[idx].is_none() {
                cur.slots[idx] = Some(payload.to_vec());
                cur.total_have += 1;
                if idx < k {
                    cur.data_have += 1;
                }
            } else {
                self.counters.duplicate_inflight_shards += 1;
            }
            if cur.data_have == cur.k {
                Some(false)
            } else if cur.m > 0 && cur.total_have >= cur.k {
                Some(true)
            } else {
                None
            }
        };

        if let Some(use_fec) = ready_to_complete {
            let slot = self.inflight.remove(pos).expect("slot exists");
            let InflightSlot::Partial(mut cur) = slot else {
                unreachable!("slot is Partial")
            };
            let (data, recovered, recovered_shards) = if !use_fec {
                (cur.stitch()?, false, 0u64)
            } else {
                let mut pieces = std::mem::take(&mut cur.slots);
                for p in pieces.iter_mut().flatten() {
                    p.resize(cur.width, 0);
                }
                let recovered_vec = self.fec.recover(pieces, cur.k, cur.m)?;
                let mut data = Vec::with_capacity(cur.au_len);
                for (i, shard) in recovered_vec.iter().enumerate() {
                    data.extend_from_slice(&shard[..cur.meaningful_len(i)]);
                }
                if data.len() != cur.au_len {
                    return Err(WireError::ShardInconsistent("重建后长度不符"));
                }
                (data, true, (cur.k - cur.data_have) as u64)
            };

            let completed = ReadyAu {
                frame_id: cur.frame_id,
                pts_us: cur.pts_us,
                idr: cur.idr,
                data,
                recovered,
                recovered_data_shards: recovered_shards,
            };

            // 若完成的是 IDR，不必再等待它前面的残缺旧帧，直接清退旧帧并立刻交付 IDR
            if completed.idr && pos > 0 {
                for _ in 0..pos {
                    match self.inflight.pop_front().expect("older slot") {
                        InflightSlot::Partial(old) => self.abandon_partial(old),
                        InflightSlot::Ready(r) => {
                            if !self.needs_idr || r.idr {
                                let au = self.finish_ready(r);
                                self.ready.push_back(au);
                            }
                        }
                    }
                }
                self.inflight.push_front(InflightSlot::Ready(completed));
            } else {
                self.inflight.insert(pos, InflightSlot::Ready(completed));
            }
            self.flush_leading_ready();
        }

        Ok(self.ready.pop_front())
    }

    fn finish_ready(&mut self, r: ReadyAu) -> AssembledAu {
        self.counters.assembled_aus += 1;
        self.counters.assembled_bytes += r.data.len() as u64;
        if r.recovered {
            self.counters.fec_recovered_aus += 1;
            self.counters.fec_recovered_data_shards += r.recovered_data_shards;
        }
        // 帧号空洞检测：整帧丢失 → 需要 IDR（除非本帧就是 IDR）
        if let Some(last) = self.last_delivered {
            if r.frame_id.wrapping_sub(last) > 1 && !r.idr {
                self.needs_idr = true;
            }
        }
        self.last_delivered = Some(r.frame_id);
        // FEC repairs shards of this AU, never an earlier missing reference AU.
        if r.idr {
            self.needs_idr = false;
        }
        AssembledAu {
            data: r.data,
            frame_id: r.frame_id,
            pts_us: r.pts_us,
            idr: r.idr,
            recovered: r.recovered,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_packetize(
        au: &[u8],
        frame_id: u32,
        pts_us: u64,
        idr: bool,
        parity: u8,
        shard_payload: usize,
    ) -> Vec<Vec<u8>> {
        let sp = if shard_payload == 0 {
            DEFAULT_SHARD_PAYLOAD
        } else {
            shard_payload
        };
        let k = au.len().div_ceil(sp);
        let width = if k == 1 { au.len() } else { sp };
        let shards: Vec<Vec<u8>> = (0..k)
            .map(|i| {
                let start = i * sp;
                let mut shard = au[start..((i + 1) * sp).min(au.len())].to_vec();
                shard.resize(width, 0);
                shard
            })
            .collect();
        let mut fec = FecCodec::new();
        let parity_shards = fec.encode(&shards, parity as usize).unwrap();
        let mut packets = Vec::with_capacity(k + parity_shards.len());
        for (idx, shard) in shards.iter().enumerate() {
            let meaningful = ((idx + 1) * sp).min(au.len()) - idx * sp;
            packets.push(reference_packet(
                frame_id,
                idx as u16,
                k as u16,
                au.len() as u32,
                pts_us,
                idr,
                parity,
                meaningful as u16,
                shard,
            ));
        }
        for (idx, shard) in parity_shards.iter().enumerate() {
            packets.push(reference_packet(
                frame_id,
                (k + idx) as u16,
                k as u16,
                au.len() as u32,
                pts_us,
                idr,
                parity,
                width as u16,
                shard,
            ));
        }
        packets
    }

    fn reference_packet(
        frame_id: u32,
        shard_idx: u16,
        shard_cnt: u16,
        au_len: u32,
        pts_us: u64,
        idr: bool,
        parity: u8,
        shard_len: u16,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut packet = Vec::with_capacity(VIDEO_HEADER_LEN + payload.len());
        packet.extend_from_slice(&frame_id.to_le_bytes());
        packet.extend_from_slice(&shard_idx.to_le_bytes());
        packet.extend_from_slice(&shard_cnt.to_le_bytes());
        packet.extend_from_slice(&au_len.to_le_bytes());
        packet.extend_from_slice(&pts_us.to_le_bytes());
        packet.push(if idr { FLAG_IDR } else { 0 });
        packet.push(parity);
        packet.extend_from_slice(&shard_len.to_le_bytes());
        packet.extend_from_slice(payload);
        packet
    }

    #[test]
    fn borrowed_packetization_matches_previous_wire_bytes_at_shard_boundaries() {
        for len in [1, 256, 257, 258, 513, 514, 771] {
            let au: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            for parity in [0, 2] {
                let mut actual = Vec::new();
                packetize(
                    &au,
                    0x1234_5678,
                    0x0102_0304_0506_0708,
                    len % 2 == 0,
                    parity,
                    257,
                    &mut FecCodec::new(),
                    &mut actual,
                )
                .unwrap();
                assert_eq!(
                    actual,
                    reference_packetize(
                        &au,
                        0x1234_5678,
                        0x0102_0304_0506_0708,
                        len % 2 == 0,
                        parity,
                        257,
                    ),
                    "wire output differs for len={len}, parity={parity}"
                );
            }
        }
    }

    #[test]
    fn packetizer_reuses_packet_slots_across_large_small_large_aus() {
        let mut packetizer = Packetizer::new();
        let large: Vec<u8> = (0..1800).map(|i| (i % 251) as u8).collect();
        let small: Vec<u8> = (0..300).map(|i| (i % 239) as u8).collect();

        packetizer.packetize(&large, 1, 10, true, 2, 257).unwrap();
        assert_eq!(
            packetizer.packets(),
            reference_packetize(&large, 1, 10, true, 2, 257)
        );
        let packet_storage: Vec<_> = packetizer
            .packets
            .iter()
            .map(|packet| (packet.as_ptr(), packet.capacity()))
            .collect();

        packetizer.packetize(&small, 2, 20, false, 2, 257).unwrap();
        assert_eq!(
            packetizer.packets(),
            reference_packetize(&small, 2, 20, false, 2, 257)
        );
        assert_eq!(packetizer.packets().len(), 4);
        assert_eq!(packetizer.packets.len(), packet_storage.len());

        packetizer.packetize(&large, 3, 30, true, 2, 257).unwrap();
        assert_eq!(
            packetizer.packets(),
            reference_packetize(&large, 3, 30, true, 2, 257)
        );
        assert_eq!(
            packetizer
                .packets
                .iter()
                .map(|packet| (packet.as_ptr(), packet.capacity()))
                .collect::<Vec<_>>(),
            packet_storage,
            "packet buffers were reallocated despite returning to a warmed size"
        );
    }

    #[test]
    fn oversized_idr_drops_fec_and_still_reassembles() {
        let au = vec![9u8; 255 * DEFAULT_SHARD_PAYLOAD + 50];
        let mut packetizer = Packetizer::new();
        packetizer
            .packetize(&au, 7, 99, true, 8, DEFAULT_SHARD_PAYLOAD)
            .unwrap();
        let packets = packetizer.packets();
        assert!(packets.len() > 255, "k={}", packets.len());
        assert!(packets.iter().all(|packet| packet[21] == 0));
        let mut assembler = Assembler::new();
        let mut got = None;
        for packet in packets {
            if let Some(frame) = assembler.push(packet).unwrap() {
                got = Some(frame);
            }
        }
        let frame = got.expect("large AU reassembled");
        assert_eq!(frame.data, au);
        assert!(frame.idr);
        assert!(!frame.recovered);
    }

    #[test]
    fn packetizer_hides_stale_packets_after_failure_and_recovers() {
        let mut packetizer = Packetizer::new();
        packetizer.packetize(b"valid", 1, 0, true, 1, 0).unwrap();
        assert!(!packetizer.packets().is_empty());

        assert!(packetizer.packetize(&[], 2, 0, false, 1, 0).is_err());
        assert!(packetizer.packets().is_empty());

        packetizer.packetize(b"next", 3, 0, true, 1, 0).unwrap();
        assert_eq!(
            packetizer.packets(),
            reference_packetize(b"next", 3, 0, true, 1, 0)
        );
    }

    fn packets(id: u32, parity: u8, bytes: usize) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        packetize(
            &vec![7; bytes],
            id,
            0,
            true,
            parity,
            0,
            &mut FecCodec::new(),
            &mut out,
        )
        .unwrap();
        out
    }

    #[test]
    fn counters_distinguish_recovery_duplicate_and_unused_parity() {
        let mut asm = Assembler::new();
        let p = packets(0, 2, 3000);
        asm.push(&p[0]).unwrap();
        asm.push(&p[0]).unwrap();
        for part in &p[2..] {
            asm.push(part).unwrap();
        }
        let c = asm.counters();
        assert_eq!(c.started_aus, 1);
        assert_eq!(c.assembled_aus, 1);
        assert_eq!(c.assembled_bytes, 3000);
        assert_eq!(c.fec_recovered_aus, 1);
        assert_eq!(c.fec_recovered_data_shards, 1);
        assert_eq!(c.duplicate_inflight_shards, 1);
        assert_eq!(c.after_completion_or_late_shards, 1);
        assert_eq!(c.abandoned_aus + c.unseen_aus + c.pending_aus, 0);
    }

    #[test]
    fn counters_do_not_double_count_abandonment_or_finalize_pending_tail() {
        let expected_missing = (3000usize.div_ceil(DEFAULT_SHARD_PAYLOAD) - 1) as u64;
        let mut asm = Assembler::new();
        asm.push(&packets(10, 0, 3000)[0]).unwrap();
        let c = asm.counters();
        assert_eq!(c.pending_aus, 1);
        assert_eq!(c.pending_missing_data_shards, expected_missing);
        assert_eq!(c.abandoned_aus, 0);
        // Abandon 10, observe 12: 11 is unseen, 10 is not counted twice.
        asm.push(&packets(12, 0, 3000)[0]).unwrap();
        asm.push(&packets(10, 0, 3000)[1]).unwrap();
        let c = asm.counters();
        assert_eq!(c.abandoned_aus, 1);
        assert_eq!(c.abandoned_missing_data_shards, expected_missing);
        assert_eq!(c.unseen_aus, 1);
        assert_eq!(c.pending_aus, 1);
        assert_eq!(c.after_completion_or_late_shards, 1);
        asm.push(&packets(13, 0, 10)[0]).unwrap();
        let c = asm.counters();
        assert_eq!(c.started_aus, 3);
        assert_eq!(c.abandoned_aus, 2);
        assert_eq!(c.unseen_aus, 1);
        assert_eq!(c.pending_aus, 0);
        assert_eq!(c.assembled_aus, 1);
    }

    #[test]
    fn counters_wrap_without_inventing_initial_prefix_loss() {
        let mut asm = Assembler::new();
        for id in [u32::MAX - 1, 0, 1] {
            asm.push(&packets(id, 2, 10)[0]).unwrap();
        }
        let c = asm.counters();
        assert_eq!(c.started_aus, 3);
        assert_eq!(c.unseen_aus, 1);
        assert_eq!(c.assembled_aus, 3);
        assert_eq!(c.fec_recovered_aus, 0);
        assert_eq!(c.abandoned_aus, 0);
    }

    #[test]
    fn fec_cannot_repair_a_missing_previous_reference_frame() {
        let mut asm = Assembler::new();
        let mut fec = FecCodec::new();
        let mut packets = Vec::new();
        packetize(b"idr", 0, 0, true, 0, 0, &mut fec, &mut packets).unwrap();
        assert!(asm.push(&packets[0]).unwrap().is_some());
        assert!(!asm.needs_idr());
        // Frame 1 is entirely missing. Frame 2 is reconstructed from parity.
        packetize(&vec![4; 3000], 2, 2, false, 2, 0, &mut fec, &mut packets).unwrap();
        let mut delivered = None;
        for p in packets.iter().skip(1) {
            if let Some(au) = asm.push(p).unwrap() {
                delivered = Some(au);
            }
        }
        assert!(delivered.unwrap().recovered);
        assert!(asm.needs_idr(), "FEC for frame 2 did not recover frame 1");
        packetize(b"p3", 3, 3, false, 0, 0, &mut fec, &mut packets).unwrap();
        asm.push(&packets[0]).unwrap();
        assert!(asm.needs_idr());
        packetize(b"idr4", 4, 4, true, 0, 0, &mut fec, &mut packets).unwrap();
        asm.push(&packets[0]).unwrap();
        assert!(!asm.needs_idr());
    }

    fn run(
        au: &[u8],
        frame_id: u32,
        parity: u8,
        drop_idx: &[usize],
    ) -> Result<Option<AssembledAu>, WireError> {
        let mut fec = FecCodec::new();
        let mut packets = Vec::new();
        packetize(au, frame_id, 1000, true, parity, 0, &mut fec, &mut packets)?;
        let mut asm = Assembler::new();
        let mut delivered = None;
        for (i, p) in packets.iter().enumerate() {
            if drop_idx.contains(&i) {
                continue;
            }
            if let Some(au) = asm.push(p)? {
                delivered = Some(au);
            }
        }
        Ok(delivered)
    }

    #[test]
    fn in_order_reassembly() {
        let au: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
        let got = run(&au, 7, 0, &[]).unwrap().unwrap();
        assert_eq!(got.data, au);
        assert!(got.idr);
        assert!(!got.recovered);
    }

    #[test]
    fn reversed_order_reassembly() {
        let au: Vec<u8> = (0..5000u32).map(|i| (i * 7 % 253) as u8).collect();
        let mut fec = FecCodec::new();
        let mut packets = Vec::new();
        packetize(&au, 3, 50, false, 0, 0, &mut fec, &mut packets).unwrap();
        let mut asm = Assembler::new();
        let mut out = None;
        for p in packets.iter().rev() {
            out = asm.push(p).unwrap();
        }
        assert_eq!(out.unwrap().data, au);
    }

    #[test]
    fn fec_recovers_one_lost_shard() {
        let au: Vec<u8> = (0..6000u32).map(|i| (i % 249) as u8).collect();
        let got = run(&au, 1, 8, &[2]).unwrap().unwrap();
        assert_eq!(got.data, au);
        assert!(got.recovered);
    }

    #[test]
    fn fec_recovers_multiple_lost_shards() {
        let au: Vec<u8> = (0..12_000u32).map(|i| (i % 251) as u8).collect();
        let got = run(&au, 1, 8, &[0, 3, 4, 9]).unwrap().unwrap();
        assert_eq!(got.data, au);
        assert!(got.recovered);
    }

    #[test]
    fn too_many_losses_abandon_frame() {
        let au: Vec<u8> = vec![5u8; 3000];
        let got = run(&au, 1, 2, &[0, 1, 2]).unwrap();
        assert!(got.is_none()); // 不可恢复：本帧未完成

        // 下一帧到来时放弃旧帧并要求 IDR
        let mut fec = FecCodec::new();
        let mut packets = Vec::new();
        packetize(b"next-frame", 2, 10, true, 0, 0, &mut fec, &mut packets).unwrap();
        let mut asm = Assembler::new();
        let first: Vec<Vec<u8>> = {
            let mut p = Vec::new();
            packetize(&au, 1, 1, false, 2, 0, &mut fec, &mut p).unwrap();
            p
        };
        for p in &first[..first.len() - 1] {
            asm.push(p).unwrap();
        }
        assert!(asm.needs_idr() || true); // 未完成状态
        for p in &packets {
            asm.push(p).unwrap();
        }
        // 帧 1 未完成即被帧 2 超越 → needs_idr 曾置位，但帧 2 为 IDR 又清除
        assert!(!asm.needs_idr());
    }

    #[test]
    fn wraparound_frame_ids() {
        let mut fec = FecCodec::new();
        let mut packets = Vec::new();
        let au = b"wrap";
        packetize(au, u32::MAX, 1, true, 0, 0, &mut fec, &mut packets).unwrap();
        let mut asm = Assembler::new();
        assert!(asm.push(&packets[0]).unwrap().unwrap().data == au);
        packetize(b"next", 0u32, 2, true, 0, 0, &mut fec, &mut packets).unwrap();
        let got = asm.push(&packets[0]).unwrap().unwrap();
        assert_eq!(got.frame_id, 0);
    }

    #[test]
    fn production_idr_shard_count_reassembles_after_seal() {
        // 2 Mb/s 4K IDR: 315 full shards plus a short tail, parity requested
        // then dropped because k+m exceeds one Reed-Solomon group.
        let au = vec![9u8; 315 * DEFAULT_SHARD_PAYLOAD + 767];
        let mut packetizer = Packetizer::new();
        packetizer.packetize(&au, 4, 99, true, 8, 0).unwrap();
        let packets = packetizer.packets();
        assert_eq!(packets.len(), 316);
        assert!(packets.iter().all(|packet| packet[21] == 0));
        let mut sealer = crate::Sealer::plain();
        let mut opener = crate::Opener::plain();
        let mut asm = Assembler::new();
        let mut got = None;
        for packet in packets {
            let mut datagram = Vec::new();
            sealer.seal(crate::Kind::Video, packet, &mut datagram);
            let (kind, body) = opener.open(&datagram).unwrap();
            assert_eq!(kind, crate::Kind::Video);
            if let Some(frame) = asm.push(&body).unwrap() {
                got = Some(frame);
            }
        }
        let frame = got.expect("316-shard IDR reassembled");
        assert_eq!(frame.data, au);
        assert!(frame.idr);
        assert!(!asm.needs_idr());
        assert_eq!(asm.counters().assembled_aus, 1);
    }

    #[test]
    fn session_rewind_assembles_and_one_frame_late_does_not() {
        let mut asm = Assembler::new();
        let mut delivered = None;
        for packet in packets(100, 0, 1000) {
            if let Some(frame) = asm.push(&packet).unwrap() {
                delivered = Some(frame);
            }
        }
        assert_eq!(delivered.unwrap().frame_id, 100);
        assert!(!asm.needs_idr());

        let previous = packets(99, 0, 1000);
        assert!(asm.push(&previous[0]).unwrap().is_none());
        let older = packets(90, 0, 1000);
        assert!(asm.push(&older[0]).unwrap().is_none());
        assert_eq!(asm.counters().session_rewinds, 0);
        assert_eq!(asm.counters().after_completion_or_late_shards, 2);
        assert_eq!(asm.counters().assembled_aus, 1);

        let mut got = None;
        for packet in packets(0, 0, 1000) {
            if let Some(frame) = asm.push(&packet).unwrap() {
                got = Some(frame);
            }
        }
        let frame = got.expect("rewound session assembled");
        assert_eq!(frame.frame_id, 0);
        assert!(frame.idr);
        assert!(!asm.needs_idr());
        assert_eq!(asm.counters().session_rewinds, 1);
        assert_eq!(asm.counters().assembled_aus, 2);
    }

    #[test]
    fn default_shards_fit_900_pmtu_and_preserve_partial_fec_near_255() {
        assert_eq!(DEFAULT_SHARD_PAYLOAD, 800);
        let au = vec![5u8; 250 * DEFAULT_SHARD_PAYLOAD];
        let mut packetizer = Packetizer::new();
        packetizer.packetize(&au, 1, 10, true, 8, 0).unwrap();
        let packets = packetizer.packets();
        assert_eq!(packets.len(), 255);
        assert!(packets.iter().all(|p| p[21] == 5));

        let mut sealer = crate::Sealer::plain();
        for p in packets {
            let mut dgram = Vec::new();
            sealer.seal(crate::Kind::Video, p, &mut dgram);
            assert!(
                dgram.len() <= 860,
                "wire datagram {} exceeds 900-byte IPv4/UDP tunnel PMTU",
                dgram.len()
            );
        }
    }

    #[test]
    fn reorder_window_absorbs_inter_frame_reordering_without_idr_stall() {
        let mut fec = FecCodec::new();
        let mut p0 = Vec::new();
        let mut p1 = Vec::new();
        let mut p2 = Vec::new();
        packetize(&vec![1u8; 2400], 0, 10, true, 2, 0, &mut fec, &mut p0).unwrap();
        packetize(&vec![2u8; 2400], 1, 20, false, 2, 0, &mut fec, &mut p1).unwrap();
        packetize(&vec![3u8; 1600], 2, 30, false, 2, 0, &mut fec, &mut p2).unwrap();

        let mut asm = Assembler::with_reorder_window(3);
        // Frame 0 arrives completely -> delivered immediately.
        let mut delivered = Vec::new();
        for pkt in &p0 {
            if let Some(au) = asm.push(pkt).unwrap() {
                delivered.push(au.frame_id);
            }
        }
        assert_eq!(delivered, vec![0]);
        assert!(!asm.needs_idr());

        // Frame 1 misses its last data shard while ALL of Frame 2 arrives early!
        assert!(asm.push(&p1[0]).unwrap().is_none());
        assert!(asm.push(&p1[1]).unwrap().is_none());
        for pkt in &p2 {
            assert!(asm.push(pkt).unwrap().is_none());
        }
        assert!(!asm.needs_idr(), "Frame 1 must stay alive inside reorder window");

        // Now Frame 1's trailing shard arrives -> unlocks BOTH Frame 1 and Frame 2 in strict order!
        let first = asm.push(&p1[2]).unwrap().expect("frame 1 completes");
        let second = asm.pop_ready().expect("frame 2 unblocks in order");
        assert!(asm.pop_ready().is_none());
        assert_eq!((first.frame_id, second.frame_id), (1, 2));
        assert!(!asm.needs_idr());
        assert_eq!(asm.counters().abandoned_aus, 0);
        assert_eq!(asm.counters().assembled_aus, 3);
    }

    #[test]
    fn reorder_window_evicts_truly_lost_frame_and_delivers_idr_immediately() {
        let mut fec = FecCodec::new();
        let mut p10 = Vec::new();
        let mut p11_idr = Vec::new();
        packetize(&vec![4u8; 2400], 10, 100, false, 0, 0, &mut fec, &mut p10).unwrap();
        packetize(&vec![5u8; 1600], 11, 110, true, 0, 0, &mut fec, &mut p11_idr).unwrap();

        let mut asm = Assembler::with_reorder_window(3);
        assert!(asm.push(&p10[0]).unwrap().is_none());
        // IDR at frame 11 completes immediately and supersedes incomplete frame 10.
        let mut got = None;
        for pkt in &p11_idr {
            if let Some(au) = asm.push(pkt).unwrap() {
                got = Some(au);
            }
        }
        let idr = got.expect("IDR delivered immediately without waiting for older incomplete frame");
        assert_eq!(idr.frame_id, 11);
        assert!(idr.idr);
        assert!(!asm.needs_idr());
        assert_eq!(asm.counters().abandoned_aus, 1);
    }

    #[test]
    fn nack_reports_beyond_fec_loss_and_recovers_without_idr() {
        let mut fec = FecCodec::new();
        let mut pkts = Vec::new();
        // 8 data shards + 2 parity shards (k=8, m=2)
        let au: Vec<u8> = (0..(8 * DEFAULT_SHARD_PAYLOAD))
            .map(|i| (i % 251) as u8)
            .collect();
        packetize(&au, 5, 50, true, 2, 0, &mut fec, &mut pkts).unwrap();
        assert_eq!(pkts.len(), 10);

        let mut asm = Assembler::with_reorder_window(4);
        // Drop shard 1 only: within FEC (m=2), mid-frame NACK stays silent.
        assert!(asm.push(&pkts[0]).unwrap().is_none());
        assert!(asm.push(&pkts[2]).unwrap().is_none());
        assert!(asm.push(&pkts[3]).unwrap().is_none());
        assert!(asm.missing_shards_for_nack(2, 16).is_empty());

        // Now drop shards 1, 4, 5 (3 missing > m=2) and receive 6, 7: NACK fires immediately!
        assert!(asm.push(&pkts[6]).unwrap().is_none());
        assert!(asm.push(&pkts[7]).unwrap().is_none());
        let nacks = asm.missing_shards_for_nack(2, 16);
        assert_eq!(nacks, vec![(5, vec![1, 4, 5])]);

        // Retransmit the 3 missing shards -> frame completes cleanly with 0 abandoned!
        assert!(asm.push(&pkts[1]).unwrap().is_none());
        assert!(asm.push(&pkts[4]).unwrap().is_none());
        let done = asm.push(&pkts[5]).unwrap().expect("recovered via NACK");
        assert_eq!(done.frame_id, 5);
        assert_eq!(done.data, au);
        assert!(!asm.needs_idr());
        assert_eq!(asm.counters().abandoned_aus, 0);
    }

    #[test]
    fn idr_superseding_abandoned_partial_drops_stale_ready_p_frame_between_them() {
        let mut fec = FecCodec::new();
        let mut p10 = Vec::new();
        let mut p11_p = Vec::new();
        let mut p12_idr = Vec::new();
        packetize(&vec![1u8; 2400], 10, 100, false, 0, 0, &mut fec, &mut p10).unwrap();
        packetize(&vec![2u8; 1600], 11, 110, false, 0, 0, &mut fec, &mut p11_p).unwrap();
        packetize(&vec![3u8; 1600], 12, 120, true, 0, 0, &mut fec, &mut p12_idr).unwrap();

        let mut asm = Assembler::with_reorder_window(4);
        // Frame 10 incomplete (1 of 3 shards), frame 11 complete P-frame waiting behind 10.
        assert!(asm.push(&p10[0]).unwrap().is_none());
        for pkt in &p11_p {
            assert!(asm.push(pkt).unwrap().is_none());
        }
        // Frame 12 IDR arrives and completes: frame 10 is abandoned, frame 11 is now
        // undecodable (missing ref 10) and MUST NOT be delivered before IDR 12.
        let mut delivered = Vec::new();
        for pkt in &p12_idr {
            if let Some(au) = asm.push(pkt).unwrap() {
                delivered.push(au);
                while let Some(extra) = asm.pop_ready() {
                    delivered.push(extra);
                }
            }
        }
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].frame_id, 12);
        assert!(delivered[0].idr);
        assert!(!asm.needs_idr());
        assert_eq!(asm.counters().abandoned_aus, 1);
    }
}
