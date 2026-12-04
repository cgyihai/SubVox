// SPDX-License-Identifier: GPL-3.0-or-later
//! PGS 段结构：PCS / WDS / PDS / ODS / ENDS。
//!
//! 每个 PGS 段以 13 字节固定头部开始：
//! - `PG`（2 字节魔数）
//! - PTS（4 字节，大端 u32，90kHz tick）
//! - DTS（4 字节，大端 u32，90kHz tick）
//! - 段类型（1 字节：0x14=PDS, 0x15=ODS, 0x16=PCS, 0x17=WDS, 0x80=END）
//! - 段长度（2 字节，大端 u16，负载字节数）
//!
//! 后接段负载。

/// PGS 魔数 "PG"。
pub const PGS_MAGIC: [u8; 2] = *b"PG";
/// PGS 头部固定长度（13 字节）。
pub const PGS_HEADER_LEN: usize = 13;

/// 段类型枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SegmentType {
    Pds = 0x14,
    Ods = 0x15,
    Pcs = 0x16,
    Wds = 0x17,
    End = 0x80,
}

impl SegmentType {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0x14 => Some(Self::Pds),
            0x15 => Some(Self::Ods),
            0x16 => Some(Self::Pcs),
            0x17 => Some(Self::Wds),
            0x80 => Some(Self::End),
            _ => None,
        }
    }
}

/// PCS 合成状态。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CompositionState {
    /// 普通更新（Palette Update 或对象重定义）。
    Normal = 0x00,
    /// Acquisition：在当前 Epoch 中刷新对象（不重置对象缓冲）。
    /// 用于同一 Epoch 内的对象/调色板更新，比 EpochStart 更省码率。
    Acquisition = 0x40,
    /// Epoch Start：开始新的 Epoch，清屏并重置对象缓冲。
    EpochStart = 0x80,
}

/// 调色板条目（YCrCbA，PGS 内部存储顺序）。
///
/// 注意：PGS 规范实际使用 YCrCb 顺序（Cr 在 Cb 前），
/// 这是历史原因。每条目 5 字节：`[ID, Y, Cr, Cb, A]`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PaletteEntry {
    pub y: u8,
    pub cr: u8,
    pub cb: u8,
    pub alpha: u8,
}

impl PaletteEntry {
    pub fn new(y: u8, cr: u8, cb: u8, alpha: u8) -> Self {
        Self { y, cr, cb, alpha }
    }
}

/// 一个 PGS 段的完整字节序列（含头部）。
///
/// 段被设计为可序列化、不可变。所有段类型统一存储为 `Segment`，
/// 通过 `segment_type` 区分。
#[derive(Debug, Clone)]
pub struct Segment {
    /// PTS（90kHz tick）。
    pub pts_ticks: u32,
    /// DTS（90kHz tick）。
    pub dts_ticks: u32,
    /// 段类型。
    pub segment_type: SegmentType,
    /// 段负载（不含 13 字节头部）。
    pub payload: Vec<u8>,
}

impl Segment {
    /// 将段序列化为字节流（含 13 字节头部）。
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(PGS_HEADER_LEN + self.payload.len());
        bytes.extend_from_slice(&PGS_MAGIC);
        bytes.extend_from_slice(&self.pts_ticks.to_be_bytes());
        bytes.extend_from_slice(&self.dts_ticks.to_be_bytes());
        bytes.push(self.segment_type as u8);
        let length = self.payload.len() as u16;
        bytes.extend_from_slice(&length.to_be_bytes());
        bytes.extend_from_slice(&self.payload);
        bytes
    }

    /// 段字节长度（含 13 字节头部，不分配）。
    pub fn byte_size(&self) -> usize {
        PGS_HEADER_LEN + self.payload.len()
    }

    /// 构造一个空段（仅头部 + 空负载）。
    fn new(seg_type: SegmentType, pts: u32, dts: u32, payload: Vec<u8>) -> Self {
        Self {
            pts_ticks: pts,
            dts_ticks: dts,
            segment_type: seg_type,
            payload,
        }
    }

    /// 构造 PCS 段。
    ///
    /// CompositionObject 支持可选裁剪参数（8 字节或 13 字节），
    /// 负载长度按实际 cobject 序列化长度计算。
    pub fn pcs(
        width: u16,
        height: u16,
        fps_byte: u8,
        composition_number: u16,
        state: CompositionState,
        pal_flag: bool,
        pal_id: u8,
        cobjects: &[CompositionObject],
        pts: u32,
        dts: u32,
    ) -> Self {
        // 预估容量：11 字节基础 + 每个 cobject 最多 13 字节
        let mut payload = Vec::with_capacity(11 + cobjects.len() * 13);
        payload.extend_from_slice(&width.to_be_bytes());
        payload.extend_from_slice(&height.to_be_bytes());
        payload.push(fps_byte);
        payload.extend_from_slice(&composition_number.to_be_bytes());
        payload.push(state as u8);
        payload.push(if pal_flag { 0x80 } else { 0x00 });
        payload.push(pal_id);
        payload.push(cobjects.len() as u8);
        for co in cobjects {
            payload.extend_from_slice(&co.to_bytes());
        }
        Self::new(SegmentType::Pcs, pts, dts, payload)
    }

    /// 构造一个空的"清屏" PCS（无对象，Normal 状态）。
    #[allow(dead_code)]
    pub fn pcs_clear(
        width: u16,
        height: u16,
        fps_byte: u8,
        composition_number: u16,
        pts: u32,
        dts: u32,
    ) -> Self {
        Self::pcs(
            width,
            height,
            fps_byte,
            composition_number,
            CompositionState::Normal,
            false,
            0,
            &[],
            pts,
            dts,
        )
    }

    /// 构造 WDS 段。
    pub fn wds(windows: &[WindowDefinition], pts: u32, dts: u32) -> Self {
        let mut payload = Vec::with_capacity(1 + windows.len() * 9);
        payload.push(windows.len() as u8);
        for w in windows {
            payload.extend_from_slice(&w.to_bytes());
        }
        Self::new(SegmentType::Wds, pts, dts, payload)
    }

    /// 构造 PDS 段。
    ///
    /// `pal_id` 为调色板 ID（0..=7），`pal_version` 为版本号。
    /// `entries` 为 (index, entry) 列表，按 index 升序排列。
    pub fn pds(
        pal_id: u8,
        pal_version: u8,
        entries: &[(u8, PaletteEntry)],
        pts: u32,
        dts: u32,
    ) -> Self {
        let mut payload = Vec::with_capacity(2 + entries.len() * 5);
        payload.push(pal_id);
        payload.push(pal_version);
        for (idx, e) in entries {
            payload.push(*idx);
            payload.push(e.y);
            payload.push(e.cr);
            payload.push(e.cb);
            payload.push(e.alpha);
        }
        Self::new(SegmentType::Pds, pts, dts, payload)
    }

    /// 构造 ODS 段序列。
    ///
    /// 若 RLE 数据超过单段最大长度（0xFFE4），将自动拆分为多个 ODS。
    /// 返回的 `Vec<Segment>` 中：第一个 ODS 带 `SEQUENCE_FIRST`，
    /// 最后一个带 `SEQUENCE_LAST`，中间为 `0`。
    pub fn ods_sequence(
        object_id: u16,
        object_version: u8,
        width: u16,
        height: u16,
        rle_data: &[u8],
        pts: u32,
        dts: u32,
    ) -> Vec<Segment> {
        const MAX_FIRST: usize = 0xFFE4;
        const MAX_OTHERS: usize = 0xFFEB;

        let mut segments = Vec::new();
        if rle_data.len() <= MAX_FIRST {
            // 单段 ODS
            let mut payload = Vec::with_capacity(11 + rle_data.len());
            payload.extend_from_slice(&object_id.to_be_bytes());
            payload.push(object_version);
            payload.push(0x80 | 0x40); // SEQUENCE_FIRST | SEQUENCE_LAST
            // RLE 长度字段（3 字节大端，含 width+height 共 4 字节，故 rle_len = data_len + 4）
            let rle_len = (rle_data.len() + 4) as u32;
            // to_be_bytes() 返回 4 字节，取 [1..] 得到低 3 字节（24 位大端）
            payload.extend_from_slice(&rle_len.to_be_bytes()[1..]);
            payload.extend_from_slice(&width.to_be_bytes());
            payload.extend_from_slice(&height.to_be_bytes());
            payload.extend_from_slice(rle_data);
            segments.push(Segment::new(SegmentType::Ods, pts, dts, payload));
        } else {
            // 多段 ODS：第一段
            let mut payload = Vec::with_capacity(11 + MAX_FIRST);
            payload.extend_from_slice(&object_id.to_be_bytes());
            payload.push(object_version);
            payload.push(0x80); // SEQUENCE_FIRST
            let total_rle_len = (rle_data.len() + 4) as u32;
            payload.extend_from_slice(&total_rle_len.to_be_bytes()[1..]);
            payload.extend_from_slice(&width.to_be_bytes());
            payload.extend_from_slice(&height.to_be_bytes());
            payload.extend_from_slice(&rle_data[..MAX_FIRST]);
            segments.push(Segment::new(SegmentType::Ods, pts, dts, payload));

            // 中间段和末尾段
            let mut offset = MAX_FIRST;
            while offset < rle_data.len() {
                let chunk_size = (rle_data.len() - offset).min(MAX_OTHERS);
                let is_last = offset + chunk_size >= rle_data.len();

                let mut payload = Vec::with_capacity(4 + chunk_size);
                payload.extend_from_slice(&object_id.to_be_bytes());
                payload.push(object_version);
                payload.push(if is_last { 0x40 } else { 0x00 }); // SEQUENCE_LAST 或 SEQUENCE_MIDDLE
                payload.extend_from_slice(&rle_data[offset..offset + chunk_size]);
                segments.push(Segment::new(SegmentType::Ods, pts, dts, payload));

                offset += chunk_size;
            }
        }
        segments
    }

    /// 构造 END 段。
    pub fn end(pts: u32, dts: u32) -> Self {
        Self::new(SegmentType::End, pts, dts, Vec::new())
    }
}

/// PCS 中的 Composition Object 定义。
///
/// PGS 规范支持两种形式：
/// - **无裁剪参数**（8 字节）：object_id(2) + window_id(1) + flags(1) + h_pos(2) + v_pos(2)
/// - **有裁剪参数**（16 字节）：上述 8 字节 + crop_x(2) + crop_y(2) + crop_w(2) + crop_h(2)
///
/// 裁剪参数用于部分对象更新：当只重新编码对象的一部分时，ODS 中的对象尺寸
/// 保持原始尺寸，但通过裁剪参数指定实际需要刷新的区域。这样解码器可以只
/// 拷贝变化的部分，大幅降低码率。
#[derive(Debug, Clone, Copy)]
pub struct CompositionObject {
    pub object_id: u16,
    pub window_id: u8,
    /// 是否为强制显示（forced）。
    pub forced: bool,
    /// 对象水平位置（屏幕绝对坐标）。
    pub h_pos: u16,
    /// 对象垂直位置（屏幕绝对坐标）。
    pub v_pos: u16,
    /// 可选裁剪参数（None 表示无裁剪，对象整体更新）。
    pub crop: Option<CropParams>,
}

/// 对象裁剪参数。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CropParams {
    /// 裁剪区域在对象位图里的左上角与尺寸（PGS 的 object_cropping_horizontal_position /
    /// vertical_position / width / height）。不是"左上右下"四条边。
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl CropParams {
    #[allow(dead_code)]
    pub fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

impl CompositionObject {
    pub fn new(object_id: u16, window_id: u8, h_pos: u16, v_pos: u16, forced: bool) -> Self {
        Self {
            object_id,
            window_id,
            forced,
            h_pos,
            v_pos,
            crop: None,
        }
    }

    /// 构造带裁剪参数的 CompositionObject。
    #[allow(dead_code)]
    pub fn with_crop(
        object_id: u16,
        window_id: u8,
        h_pos: u16,
        v_pos: u16,
        forced: bool,
        crop: CropParams,
    ) -> Self {
        Self {
            object_id,
            window_id,
            forced,
            h_pos,
            v_pos,
            crop: Some(crop),
        }
    }

    /// 序列化。无裁剪参数为 8 字节，有裁剪参数为 16 字节。
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(if self.crop.is_some() { 16 } else { 8 });
        bytes.extend_from_slice(&self.object_id.to_be_bytes());
        bytes.push(self.window_id);
        // flags：bit7 = object_cropped_flag，bit6 = object_forced_on_flag，其余保留为 0。
        //
        // 裁剪位曾写成 0x02——那是保留位。libbluray 按
        // `crop_flag = bs_read(1); forced_on_flag = bs_read(1); skip(6)` 读，
        // 裁剪位在最高位。目前没有路径会产出带裁剪的对象，所以没有流受影响，
        // 但一旦启用，解码器会按 8 字节读一个其实有 16 字节的对象，把后面的
        // 全部合成对象读错位。
        let mut flags: u8 = if self.forced { 0x40 } else { 0x00 };
        if self.crop.is_some() {
            flags |= 0x80;
        }
        bytes.push(flags);
        bytes.extend_from_slice(&self.h_pos.to_be_bytes());
        bytes.extend_from_slice(&self.v_pos.to_be_bytes());
        if let Some(c) = &self.crop {
            bytes.extend_from_slice(&c.x.to_be_bytes());
            bytes.extend_from_slice(&c.y.to_be_bytes());
            bytes.extend_from_slice(&c.width.to_be_bytes());
            bytes.extend_from_slice(&c.height.to_be_bytes());
        }
        bytes
    }
}

/// WDS 中的窗口定义。
#[derive(Debug, Clone, Copy)]
pub struct WindowDefinition {
    pub window_id: u8,
    pub h_pos: u16,
    pub v_pos: u16,
    pub width: u16,
    pub height: u16,
}

impl WindowDefinition {
    pub fn new(window_id: u8, h_pos: u16, v_pos: u16, width: u16, height: u16) -> Self {
        Self {
            window_id,
            h_pos,
            v_pos,
            width,
            height,
        }
    }

    /// 序列化为 9 字节。
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(9);
        bytes.push(self.window_id);
        bytes.extend_from_slice(&self.h_pos.to_be_bytes());
        bytes.extend_from_slice(&self.v_pos.to_be_bytes());
        bytes.extend_from_slice(&self.width.to_be_bytes());
        bytes.extend_from_slice(&self.height.to_be_bytes());
        bytes
    }
}

/// 一个 DisplaySet（DS）= 一个完整的显示单元，以 PCS 起始，以 END 结束。
///
/// 一个 DS 包含：
/// - 1 个 PCS（必需，首个段）
/// - 0 或 1 个 WDS
/// - 0 或多个 PDS
/// - 0 或多个 ODS
/// - 1 个 END（必需，末尾段）
#[derive(Debug, Clone)]
pub struct DisplaySet {
    pub segments: Vec<Segment>,
}

impl DisplaySet {
    pub fn new(segments: Vec<Segment>) -> Self {
        Self { segments }
    }

    /// 序列化为字节流（所有段顺序连接）。
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for seg in &self.segments {
            bytes.extend_from_slice(&seg.to_bytes());
        }
        bytes
    }

    /// 该 DS 的 PTS（取 PCS 的 PTS）。
    pub fn pts_ticks(&self) -> u32 {
        self.segments.first().map(|s| s.pts_ticks).unwrap_or(0)
    }

    /// 该 DS 的 DTS（取 PCS 的 DTS）。
    pub fn dts_ticks(&self) -> u32 {
        self.segments.first().map(|s| s.dts_ticks).unwrap_or(0)
    }
}

/// 一个 Epoch = 一系列连续的 DisplaySet，以 EpochStart 状态的 PCS 开始。
///
/// 一个 Epoch 内可含多个 DisplaySet：首个 DS 为 EpochStart，后续 DS 可为
/// Normal（复用）、Acquisition（对象刷新）或 Palette Update（调色板更新）。
#[derive(Debug, Clone)]
pub struct Epoch {
    pub display_sets: Vec<DisplaySet>,
}

impl Epoch {
    pub fn new(display_sets: Vec<DisplaySet>) -> Self {
        Self { display_sets }
    }

    /// 序列化为字节流（所有 DS 顺序连接）。
    #[allow(dead_code)]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for ds in &self.display_sets {
            bytes.extend_from_slice(&ds.to_bytes());
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_segment_to_bytes_roundtrip() {
        let seg = Segment::end(0x12345678, 0x12345670);
        let bytes = seg.to_bytes();
        assert_eq!(bytes.len(), PGS_HEADER_LEN);
        assert_eq!(&bytes[0..2], &PGS_MAGIC);
        assert_eq!(
            u32::from_be_bytes(bytes[2..6].try_into().unwrap()),
            0x12345678
        );
        assert_eq!(
            u32::from_be_bytes(bytes[6..10].try_into().unwrap()),
            0x12345670
        );
        assert_eq!(bytes[10], SegmentType::End as u8);
        assert_eq!(u16::from_be_bytes(bytes[11..13].try_into().unwrap()), 0);
    }

    #[test]
    fn test_pcs_segment() {
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let seg = Segment::pcs(
            1920,
            1080,
            0x20,
            1,
            CompositionState::EpochStart,
            false,
            0,
            &[co],
            1000,
            900,
        );
        let bytes = seg.to_bytes();
        assert_eq!(bytes[10], SegmentType::Pcs as u8);
        // 负载长度 = 11 (PCS 基础) + 8 (单个 cobject，无裁剪)
        let len = u16::from_be_bytes(bytes[11..13].try_into().unwrap());
        assert_eq!(len as usize, 11 + 8);
    }

    #[test]
    fn test_composition_object_no_crop() {
        let co = CompositionObject::new(5, 2, 300, 400, true);
        let bytes = co.to_bytes();
        // 无裁剪：8 字节
        assert_eq!(bytes.len(), 8);
        // object_id (2 字节 BE)
        assert_eq!(u16::from_be_bytes([bytes[0], bytes[1]]), 5);
        // window_id
        assert_eq!(bytes[2], 2);
        // flags = forced (0x40)
        assert_eq!(bytes[3], 0x40);
        // h_pos
        assert_eq!(u16::from_be_bytes([bytes[4], bytes[5]]), 300);
        // v_pos
        assert_eq!(u16::from_be_bytes([bytes[6], bytes[7]]), 400);
    }

    #[test]
    fn test_composition_object_with_crop() {
        let crop = CropParams::new(10, 20, 100, 200);
        let co = CompositionObject::with_crop(5, 2, 300, 400, true, crop);
        let bytes = co.to_bytes();
        // 有裁剪：16 字节（8 基础 + 8 裁剪参数）
        assert_eq!(bytes.len(), 16);
        // flags = cropped (0x80，最高位) | forced (0x40) = 0xC0。
        // 早先这里断言的是 0x42——测试把错误的位锁死了，所以一直没被发现
        assert_eq!(bytes[3], 0xC0);
        // 裁剪 x 在偏移 8
        assert_eq!(u16::from_be_bytes([bytes[8], bytes[9]]), 10);
        // 裁剪 y 在偏移 10
        assert_eq!(u16::from_be_bytes([bytes[10], bytes[11]]), 20);
        // 裁剪宽在偏移 12
        assert_eq!(u16::from_be_bytes([bytes[12], bytes[13]]), 100);
        // 裁剪高在偏移 14
        assert_eq!(u16::from_be_bytes([bytes[14], bytes[15]]), 200);
    }

    #[test]
    fn test_pcs_with_cropped_object() {
        let crop = CropParams::new(0, 0, 50, 50);
        let co = CompositionObject::with_crop(0, 0, 100, 200, false, crop);
        let seg = Segment::pcs(
            1920,
            1080,
            0x20,
            1,
            CompositionState::Acquisition,
            false,
            0,
            &[co],
            1000,
            900,
        );
        let bytes = seg.to_bytes();
        // 负载长度 = 11 (PCS 基础) + 16 (单个 cobject，有裁剪)
        let len = u16::from_be_bytes(bytes[11..13].try_into().unwrap());
        assert_eq!(len as usize, 11 + 16);
    }

    #[test]
    fn test_ods_single_segment() {
        let rle = vec![5u8; 100];
        let segs = Segment::ods_sequence(0, 0, 1920, 1080, &rle, 1000, 900);
        assert_eq!(segs.len(), 1);
        // SEQUENCE_FIRST | SEQUENCE_LAST
        assert_eq!(segs[0].payload[3], 0x80 | 0x40);
    }

    #[test]
    fn test_ods_payload_structure() {
        // 验证 ODS 负载的字节布局：
        // [0:2] object_id | [2] version | [3] seq_flags
        // [4:7] rle_data_length (3 字节 BE) | [7:9] width | [9:11] height | [11:] rle_data
        let rle = vec![0xABu8; 100];
        let segs = Segment::ods_sequence(42, 7, 320, 240, &rle, 1000, 900);
        assert_eq!(segs.len(), 1);
        let p = &segs[0].payload;

        // object_id
        assert_eq!(u16::from_be_bytes([p[0], p[1]]), 42);
        // version
        assert_eq!(p[2], 7);
        // seq_flags = FIRST | LAST
        assert_eq!(p[3], 0xC0);

        // rle_data_length = rle.len() + 4 = 104
        let rle_len_field = ((p[4] as u32) << 16) | ((p[5] as u32) << 8) | (p[6] as u32);
        assert_eq!(rle_len_field, 104);

        // width
        assert_eq!(u16::from_be_bytes([p[7], p[8]]), 320);
        // height
        assert_eq!(u16::from_be_bytes([p[9], p[10]]), 240);

        // RLE 数据从偏移 11 开始
        assert_eq!(p.len(), 11 + 100);
        assert_eq!(p[11], 0xAB);
    }

    #[test]
    fn test_ods_multi_segment() {
        // 数据超过 MAX_FIRST，需要拆分
        let rle = vec![5u8; 0xFFE4 + 100];
        let segs = Segment::ods_sequence(0, 0, 1920, 1080, &rle, 1000, 900);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].payload[3], 0x80); // SEQUENCE_FIRST
        assert_eq!(segs[1].payload[3], 0x40); // SEQUENCE_LAST
    }

    #[test]
    fn test_ods_multi_segment_structure() {
        // 验证多段 ODS 首段的字节布局
        let rle = vec![5u8; 0xFFE4 + 100];
        let segs = Segment::ods_sequence(10, 3, 400, 300, &rle, 1000, 900);
        assert_eq!(segs.len(), 2);
        let p = &segs[0].payload;

        // object_id
        assert_eq!(u16::from_be_bytes([p[0], p[1]]), 10);
        // version
        assert_eq!(p[2], 3);
        // seq_flags = FIRST
        assert_eq!(p[3], 0x80);

        // rle_data_length = total_rle_len + 4
        let total_rle_len = (rle.len() + 4) as u32;
        let rle_len_field = ((p[4] as u32) << 16) | ((p[5] as u32) << 8) | (p[6] as u32);
        assert_eq!(rle_len_field, total_rle_len);

        // width
        assert_eq!(u16::from_be_bytes([p[7], p[8]]), 400);
        // height
        assert_eq!(u16::from_be_bytes([p[9], p[10]]), 300);
    }
}
