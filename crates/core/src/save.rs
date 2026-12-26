//! `KIZUNAR.SAV` 30 槽单文件存档 100% 二进制兼容编解码器、
//! `SAVE.TMP -> sync_all() -> rename` 原子写盘器、`UserSetup` 10 字节与 JSON 扩展设置、
//! 以及 160×120 PNG 侧车缩略图管理器。
//!
//! 二进制结构（100% 反汇编与 `补丁\全CG存档\KIZUNAR.SAV` 逐位实证）：
//! - 头 `0x00..0x77` (120B): `u32 offset[30]`（空槽为 0，非零槽连续紧密排列）
//! - 槽 `0..26`（27 进度槽，3 页 × 9 槽）：
//!   - `SYSTEMTIME` (16B: 8 × `u16` LE)
//!   - `[可选 0xE128 = 57,640B: 40B BITMAPINFOHEADER + 160×120×3 Bottom-Up BGR 缩略图]`
//!   - `title[160]`（SJIS，补 0）
//!   - `reserved[20]`（全 0）
//!   - `local_flags`: `u32 count` + `ceil(count/8)`B LSB-first 位图
//!   - `local_vars`: `u32 count` + `count * 4`B `i32` LE
//!   - `tail_reserved[48]`（全 0）
//! - 槽 `27`（全局 Flags，默认 72B）：`u32 count(512)` + `ceil(count/8)`B LSB-first 位图 + `u32 0`
//! - 槽 `28`（全局 Vars，默认 2,120B）：`u32 count(528)` + `count * 4`B `i32` LE + `u32 0`
//! - 槽 `29`（已读位图）：`u32 comp_len` + Bit-RLE 流（`bit7`=位值，`bit6..5`=长度位数 `00:5b/01:13b/10:21b/11:29b`）

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::i18n::Language;
use crate::layout::{decode_sjis, encode_sjis};

pub const SAV_SLOT_COUNT: usize = 30;
pub const PROGRESS_SLOT_COUNT: usize = 27;
pub const SLOT_GLOBAL_FLAGS: usize = 27;
pub const SLOT_GLOBAL_VARS: usize = 28;
pub const SLOT_READ_BITMAP: usize = 29;
pub const EMBEDDED_DIB_SIZE: usize = 0xE128; // 40 + 160 * 120 * 3

/// Win32 `SYSTEMTIME` 16 字节精确镜像
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinSystemTime {
    pub year: u16,
    pub month: u16,
    pub day_of_week: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub milliseconds: u16,
}

impl WinSystemTime {
    pub fn now_utc_approx() -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // 简洁准确的公历转换（避免引入额外时间 crate 依赖）
        let days = (secs / 86400) as i64;
        let rem = (secs % 86400) as u32;
        let (y, m, d) = civil_from_days(days);
        let dow = ((days + 4).rem_euclid(7)) as u16;
        Self {
            year: y as u16,
            month: m as u16,
            day_of_week: dow,
            day: d as u16,
            hour: (rem / 3600) as u16,
            minute: ((rem % 3600) / 60) as u16,
            second: (rem % 60) as u16,
            milliseconds: 0,
        }
    }

    pub fn from_bytes(b: &[u8]) -> io::Result<Self> {
        if b.len() < 16 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SYSTEMTIME 长度不足 16 字节",
            ));
        }
        Ok(Self {
            year: u16::from_le_bytes([b[0], b[1]]),
            month: u16::from_le_bytes([b[2], b[3]]),
            day_of_week: u16::from_le_bytes([b[4], b[5]]),
            day: u16::from_le_bytes([b[6], b[7]]),
            hour: u16::from_le_bytes([b[8], b[9]]),
            minute: u16::from_le_bytes([b[10], b[11]]),
            second: u16::from_le_bytes([b[12], b[13]]),
            milliseconds: u16::from_le_bytes([b[14], b[15]]),
        })
    }

    pub fn to_bytes(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..2].copy_from_slice(&self.year.to_le_bytes());
        out[2..4].copy_from_slice(&self.month.to_le_bytes());
        out[4..6].copy_from_slice(&self.day_of_week.to_le_bytes());
        out[6..8].copy_from_slice(&self.day.to_le_bytes());
        out[8..10].copy_from_slice(&self.hour.to_le_bytes());
        out[10..12].copy_from_slice(&self.minute.to_le_bytes());
        out[12..14].copy_from_slice(&self.second.to_le_bytes());
        out[14..16].copy_from_slice(&self.milliseconds.to_le_bytes());
        out
    }

    pub fn format_display(&self) -> String {
        format!(
            "{:04}/{:02}/{:02} {:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute
        )
    }
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

/// 普通进度槽（槽 `0..26`）数据
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressSlotData {
    pub timestamp: WinSystemTime,
    /// 可选内置 0xE128 字节 160×120 24bpp DIB 缩略图
    pub embedded_dib: Option<Vec<u8>>,
    /// 原始 160B 标题缓冲（SJIS，便于逐字节无损往返）
    pub title_raw: [u8; 160],
    /// 局部 Flags 位图
    pub local_flags: Vec<bool>,
    /// 局部 Vars 数组
    pub local_vars: Vec<i32>,
    /// 尾部 48 字节保留区
    pub tail_reserved: [u8; 48],
}

impl ProgressSlotData {
    pub fn title_jp(&self) -> String {
        let end = self
            .title_raw
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.title_raw.len());
        decode_sjis(&self.title_raw[..end])
    }

    pub fn set_title_jp(&mut self, title: &str) {
        self.title_raw = [0u8; 160];
        let encoded = encode_sjis(title);
        let n = encoded.len().min(159);
        self.title_raw[..n].copy_from_slice(&encoded[..n]);
    }

    pub fn from_bytes(chunk: &[u8]) -> io::Result<Self> {
        if chunk.len() < 16 + 160 + 20 + 8 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "进度槽字节长度不足",
            ));
        }
        let timestamp = WinSystemTime::from_bytes(&chunk[0..16])?;
        let mut pos = 16usize;

        // 精准检测是否存在 0xE128 字节的内置 DIB 缩略图（BITMAPINFOHEADER: size=40, w=160, h=120）
        let embedded_dib = if chunk.len() >= pos + EMBEDDED_DIB_SIZE + 160 + 20 + 8 {
            let bi_sz = u32::from_le_bytes([
                chunk[pos],
                chunk[pos + 1],
                chunk[pos + 2],
                chunk[pos + 3],
            ]);
            let bi_w = i32::from_le_bytes([
                chunk[pos + 4],
                chunk[pos + 5],
                chunk[pos + 6],
                chunk[pos + 7],
            ]);
            let bi_h = i32::from_le_bytes([
                chunk[pos + 8],
                chunk[pos + 9],
                chunk[pos + 10],
                chunk[pos + 11],
            ]);
            let all_zero_dib = chunk[pos..pos + 40].iter().all(|&b| b == 0)
                && chunk.len() > pos + EMBEDDED_DIB_SIZE + 180;
            if (bi_sz == 40 && bi_w == 160 && bi_h.abs() == 120) || all_zero_dib {
                let dib = chunk[pos..pos + EMBEDDED_DIB_SIZE].to_vec();
                pos += EMBEDDED_DIB_SIZE;
                Some(dib)
            } else {
                None
            }
        } else {
            None
        };

        if pos + 180 > chunk.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "进度槽标题区越界",
            ));
        }
        let mut title_raw = [0u8; 160];
        title_raw.copy_from_slice(&chunk[pos..pos + 160]);
        pos += 160;
        pos += 20; // 20B 保留区

        let (local_flags, consumed_f) = decode_flag_block(&chunk[pos..])?;
        pos += consumed_f;
        let (local_vars, consumed_v) = decode_var_block(&chunk[pos..])?;
        pos += consumed_v;

        let mut tail_reserved = [0u8; 48];
        let rem = chunk.len().saturating_sub(pos).min(48);
        tail_reserved[..rem].copy_from_slice(&chunk[pos..pos + rem]);

        Ok(Self {
            timestamp,
            embedded_dib,
            title_raw,
            local_flags,
            local_vars,
            tail_reserved,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            16 + self.embedded_dib.as_ref().map(|d| d.len()).unwrap_or(0)
                + 160
                + 20
                + 4
                + (self.local_flags.len() + 7) / 8
                + 4
                + self.local_vars.len() * 4
                + 48,
        );
        out.extend_from_slice(&self.timestamp.to_bytes());
        if let Some(ref dib) = self.embedded_dib {
            out.extend_from_slice(dib);
        }
        out.extend_from_slice(&self.title_raw);
        out.extend_from_slice(&[0u8; 20]);
        encode_flag_block(&self.local_flags, &mut out);
        encode_var_block(&self.local_vars, &mut out);
        out.extend_from_slice(&self.tail_reserved);
        out
    }
}

/// 完整 `KIZUNAR.SAV` 30 槽单文件内存模型
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KizunaSaveFile {
    /// 槽 `0..26` 普通进度槽
    pub progress_slots: Vec<Option<ProgressSlotData>>,
    /// 槽 `27` 全局 Flags（默认 512 bits）
    pub global_flags: Vec<bool>,
    pub has_global_flags: bool,
    pub global_flags_tail: u32,
    /// 槽 `28` 全局 Vars（默认 528 i32）
    pub global_vars: Vec<i32>,
    pub has_global_vars: bool,
    pub global_vars_tail: u32,
    /// 槽 `29` 已读位图（默认 30,008 bits，Bit-RLE 压缩）
    pub read_bitmap: Vec<bool>,
    pub has_read_bitmap: bool,
}

impl Default for KizunaSaveFile {
    fn default() -> Self {
        Self::new_empty()
    }
}

impl KizunaSaveFile {
    pub fn new_empty() -> Self {
        Self {
            progress_slots: vec![None; PROGRESS_SLOT_COUNT],
            global_flags: vec![false; 512],
            has_global_flags: false,
            global_flags_tail: 0,
            global_vars: vec![0i32; 528],
            has_global_vars: false,
            global_vars_tail: 0,
            read_bitmap: vec![false; 30_008],
            has_read_bitmap: false,
        }
    }

    /// 从磁盘读取 `KIZUNAR.SAV`
    pub fn load<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let raw = fs::read(path.as_ref())?;
        Self::from_bytes(&raw)
    }

    /// 100% 二进制兼容解析 `KIZUNAR.SAV` 字节流
    pub fn from_bytes(raw: &[u8]) -> io::Result<Self> {
        if raw.len() < 120 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("KIZUNAR.SAV 文件小于 120B 头部: {}", raw.len()),
            ));
        }

        let mut offsets = [0usize; SAV_SLOT_COUNT];
        for i in 0..SAV_SLOT_COUNT {
            offsets[i] = u32::from_le_bytes([
                raw[i * 4],
                raw[i * 4 + 1],
                raw[i * 4 + 2],
                raw[i * 4 + 3],
            ]) as usize;
        }

        // 与 0x42701A 反汇编完全一致：从后往前求每个槽的精确块长
        let mut next_off = raw.len();
        let mut sizes = [0usize; SAV_SLOT_COUNT];
        for i in (0..SAV_SLOT_COUNT).rev() {
            let o = offsets[i];
            if o != 0 {
                if o > next_off {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("KIZUNAR.SAV 槽 {} 偏移乱序: {} > {}", i, o, next_off),
                    ));
                }
                sizes[i] = next_off - o;
                next_off = o;
            }
        }

        let mut sav = Self::new_empty();
        for i in 0..PROGRESS_SLOT_COUNT {
            if offsets[i] != 0 && sizes[i] > 0 {
                let chunk = &raw[offsets[i]..offsets[i] + sizes[i]];
                sav.progress_slots[i] = Some(ProgressSlotData::from_bytes(chunk)?);
            }
        }

        if offsets[SLOT_GLOBAL_FLAGS] != 0 && sizes[SLOT_GLOBAL_FLAGS] >= 8 {
            let chunk = &raw[offsets[SLOT_GLOBAL_FLAGS]
                ..offsets[SLOT_GLOBAL_FLAGS] + sizes[SLOT_GLOBAL_FLAGS]];
            let (flags, used) = decode_flag_block(chunk)?;
            sav.global_flags = flags;
            sav.has_global_flags = true;
            if used + 4 <= chunk.len() {
                sav.global_flags_tail = u32::from_le_bytes([
                    chunk[used],
                    chunk[used + 1],
                    chunk[used + 2],
                    chunk[used + 3],
                ]);
            }
        }

        if offsets[SLOT_GLOBAL_VARS] != 0 && sizes[SLOT_GLOBAL_VARS] >= 8 {
            let chunk = &raw[offsets[SLOT_GLOBAL_VARS]
                ..offsets[SLOT_GLOBAL_VARS] + sizes[SLOT_GLOBAL_VARS]];
            let (vars, used) = decode_var_block(chunk)?;
            sav.global_vars = vars;
            sav.has_global_vars = true;
            if used + 4 <= chunk.len() {
                sav.global_vars_tail = u32::from_le_bytes([
                    chunk[used],
                    chunk[used + 1],
                    chunk[used + 2],
                    chunk[used + 3],
                ]);
            }
        }

        if offsets[SLOT_READ_BITMAP] != 0 && sizes[SLOT_READ_BITMAP] >= 4 {
            let chunk = &raw[offsets[SLOT_READ_BITMAP]
                ..offsets[SLOT_READ_BITMAP] + sizes[SLOT_READ_BITMAP]];
            sav.read_bitmap = decode_bit_rle_chunk(chunk)?;
            sav.has_read_bitmap = true;
        }

        Ok(sav)
    }

    /// 100% 二进制兼容序列化为 `KIZUNAR.SAV` 字节流
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut offsets = [0u32; SAV_SLOT_COUNT];
        let mut body = Vec::new();
        let header_size = 120usize;

        for i in 0..PROGRESS_SLOT_COUNT {
            if let Some(ref slot) = self.progress_slots[i] {
                offsets[i] = (header_size + body.len()) as u32;
                body.extend_from_slice(&slot.to_bytes());
            }
        }

        if self.has_global_flags {
            offsets[SLOT_GLOBAL_FLAGS] = (header_size + body.len()) as u32;
            encode_flag_block(&self.global_flags, &mut body);
            body.extend_from_slice(&self.global_flags_tail.to_le_bytes());
        }

        if self.has_global_vars {
            offsets[SLOT_GLOBAL_VARS] = (header_size + body.len()) as u32;
            encode_var_block(&self.global_vars, &mut body);
            body.extend_from_slice(&self.global_vars_tail.to_le_bytes());
        }

        if self.has_read_bitmap {
            offsets[SLOT_READ_BITMAP] = (header_size + body.len()) as u32;
            encode_bit_rle_chunk(&self.read_bitmap, &mut body);
        }

        let mut out = Vec::with_capacity(header_size + body.len());
        for off in offsets {
            out.extend_from_slice(&off.to_le_bytes());
        }
        out.extend_from_slice(&body);
        out
    }

    /// 严格遵守原子落盘红线：`SAVE.TMP -> write_all -> sync_all() -> rename(KIZUNAR.SAV)`
    pub fn save_atomic<P: AsRef<Path>>(&self, sav_path: P) -> io::Result<()> {
        let bytes = self.to_bytes();
        atomic_write_via_save_tmp(sav_path.as_ref(), &bytes)
    }

    /// 确保全局 Flags 槽容量至少为 `count` 并标记有效
    pub fn ensure_global_flags(&mut self, count: usize) {
        if self.global_flags.len() < count {
            self.global_flags.resize(count, false);
        }
        self.has_global_flags = true;
    }

    /// 确保全局 Vars 槽容量至少为 `count` 并标记有效
    pub fn ensure_global_vars(&mut self, count: usize) {
        if self.global_vars.len() < count {
            self.global_vars.resize(count, 0);
        }
        self.has_global_vars = true;
    }

    /// 确保已读位图容量按 8 位向上对齐并标记有效
    pub fn ensure_read_bitmap(&mut self, bit_count: usize) {
        let aligned = (bit_count + 7) & !7;
        if self.read_bitmap.len() < aligned {
            self.read_bitmap.resize(aligned, false);
        }
        self.has_read_bitmap = true;
    }

    /// 统计全 CG 解锁数（`sav[61..=322]`，共 262 张 CG）
    pub fn unlocked_cg_count(&self) -> usize {
        (61..=322)
            .filter(|&i| self.global_flags.get(i).copied().unwrap_or(false))
            .count()
    }

    /// 统计 H 回想解锁数（`sav[10..=20]`，共 11 个）
    pub fn unlocked_recollection_count(&self) -> usize {
        (10..=20)
            .filter(|&i| self.global_flags.get(i).copied().unwrap_or(false))
            .count()
    }
}

/// 原子写盘辅助：严格落盘同目录 `SAVE.TMP -> sync_all() -> rename`
pub fn atomic_write_via_save_tmp(target_path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = target_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp_path = parent.join("SAVE.TMP");
    {
        let mut f = File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    // Windows 下 std::fs::rename 在目标存在时底层调 MoveFileExW(REPLACE_EXISTING)
    fs::rename(&tmp_path, target_path)?;
    Ok(())
}

/// 解码 Flag 位块：`u32 count` + `ceil(count/8)`B LSB-first
fn decode_flag_block(data: &[u8]) -> io::Result<(Vec<bool>, usize)> {
    if data.len() < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Flag 块头部不足 4B",
        ));
    }
    let count = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let byte_len = (count + 7) / 8;
    if 4 + byte_len > data.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Flag 块越界: count={}, need={}, have={}", count, 4 + byte_len, data.len()),
        ));
    }
    let mut flags = vec![false; count];
    for (bi, slot) in flags.iter_mut().enumerate() {
        *slot = (data[4 + (bi >> 3)] & (1u8 << (bi & 7))) != 0;
    }
    Ok((flags, 4 + byte_len))
}

/// 编码 Flag 位块：`u32 count` + `ceil(count/8)`B LSB-first
fn encode_flag_block(flags: &[bool], out: &mut Vec<u8>) {
    out.extend_from_slice(&(flags.len() as u32).to_le_bytes());
    let byte_len = (flags.len() + 7) / 8;
    let start = out.len();
    out.resize(start + byte_len, 0);
    for (bi, &val) in flags.iter().enumerate() {
        if val {
            out[start + (bi >> 3)] |= 1u8 << (bi & 7);
        }
    }
}

/// 解码 Var 块：`u32 count` + `count * i32` LE
fn decode_var_block(data: &[u8]) -> io::Result<(Vec<i32>, usize)> {
    if data.len() < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Var 块头部不足 4B",
        ));
    }
    let count = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let byte_len = count.checked_mul(4).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "Var 块长度溢出")
    })?;
    if 4 + byte_len > data.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Var 块越界: count={}, have={}", count, data.len()),
        ));
    }
    let mut vars = Vec::with_capacity(count);
    for i in 0..count {
        let off = 4 + i * 4;
        vars.push(i32::from_le_bytes([
            data[off],
            data[off + 1],
            data[off + 2],
            data[off + 3],
        ]));
    }
    Ok((vars, 4 + byte_len))
}

/// 编码 Var 块：`u32 count` + `count * i32` LE
fn encode_var_block(vars: &[i32], out: &mut Vec<u8>) {
    out.extend_from_slice(&(vars.len() as u32).to_le_bytes());
    for &v in vars {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

/// 解码 Slot 29 Bit-RLE 已读位图（100% 对照 `0x424520`）
pub fn decode_bit_rle_chunk(chunk: &[u8]) -> io::Result<Vec<bool>> {
    if chunk.len() < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Bit-RLE 块不足 4B",
        ));
    }
    let comp_len = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize;
    if 4 + comp_len > chunk.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Bit-RLE comp_len={} 超出块长 {}", comp_len, chunk.len()),
        ));
    }
    let stream = &chunk[4..4 + comp_len];
    let mut pos = 0usize;
    let mut bits = Vec::new();
    while pos < stream.len() {
        let b0 = stream[pos];
        pos += 1;
        let bit_val = (b0 & 0x80) != 0;
        let mode = (b0 >> 5) & 0x03;
        let run: usize = match mode {
            0 => (b0 & 0x1F) as usize,
            1 => {
                if pos >= stream.len() {
                    break;
                }
                let b1 = stream[pos] as usize;
                pos += 1;
                (((b0 & 0x1F) as usize) << 8) | b1
            }
            2 => {
                if pos + 1 >= stream.len() {
                    break;
                }
                let b1 = stream[pos] as usize;
                let b2 = stream[pos + 1] as usize;
                pos += 2;
                (((b0 & 0x1F) as usize) << 16) | (b1 << 8) | b2
            }
            _ => {
                if pos + 2 >= stream.len() {
                    break;
                }
                let b1 = stream[pos] as usize;
                let b2 = stream[pos + 1] as usize;
                let b3 = stream[pos + 2] as usize;
                pos += 3;
                (((b0 & 0x1F) as usize) << 24) | (b1 << 16) | (b2 << 8) | b3
            }
        };
        bits.resize(bits.len().saturating_add(run), bit_val);
    }
    Ok(bits)
}

/// 编码 Slot 29 Bit-RLE 已读位图（100% 对照 `0x424520`）
pub fn encode_bit_rle_chunk(bits: &[bool], out: &mut Vec<u8>) {
    let mut encoded = Vec::new();
    let mut i = 0usize;
    while i < bits.len() {
        let val = bits[i];
        let mut run = 0usize;
        while i + run < bits.len() && bits[i + run] == val {
            run += 1;
        }
        let flag = if val { 0x80u8 } else { 0x00u8 };
        if run <= 0x1F {
            encoded.push(flag | (run as u8));
        } else if run <= 0x1FFF {
            encoded.push(flag | 0x20 | ((run >> 8) as u8));
            encoded.push((run & 0xFF) as u8);
        } else if run <= 0x1F_FFFF {
            encoded.push(flag | 0x40 | ((run >> 16) as u8));
            encoded.push(((run >> 8) & 0xFF) as u8);
            encoded.push((run & 0xFF) as u8);
        } else {
            encoded.push(flag | 0x60 | ((run >> 24) as u8));
            encoded.push(((run >> 16) & 0xFF) as u8);
            encoded.push(((run >> 8) & 0xFF) as u8);
            encoded.push((run & 0xFF) as u8);
        }
        i += run;
    }
    out.extend_from_slice(&(encoded.len() as u32).to_le_bytes());
    out.extend_from_slice(&encoded);
}

/// 原版 `UserSetup` 10 字节注册表/配置文件镜像 + 现代扩展持久化（语言、音量、7 角色语音开关等）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserSettings {
    /// 原版 10 字节 UserSetup 兼容字段
    pub raw_user_setup: [u8; 10],
    /// 当前语言（中文 / 日文）
    pub language: Language,
    /// BGM 音量 (0.0..=1.0)
    pub bgm_volume: f32,
    /// SE 音量 (0.0..=1.0)
    pub se_volume: f32,
    /// Voice 总音量 (0.0..=1.0)
    pub voice_volume: f32,
    /// 文字显示速度（字符/秒，0=瞬显）
    pub text_speed: f32,
    /// 自动模式翻页间隔（毫秒）
    pub auto_delay_ms: u32,
    /// 仅跳过已读文本
    pub skip_read_only: bool,
    /// 动态配置项键值（同步 `Op 0xE2/0xE3/0xE4`，含 7 角色语音开关与 OP 画质）
    pub dynamic_flags: BTreeMap<u16, bool>,
    pub dynamic_vars: BTreeMap<u16, i32>,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            raw_user_setup: [1, 1, 1, 1, 1, 1, 1, 1, 0, 0],
            language: Language::Zh,
            bgm_volume: 0.85,
            se_volume: 0.90,
            voice_volume: 1.0,
            text_speed: 45.0,
            auto_delay_ms: 1500,
            skip_read_only: true,
            dynamic_flags: BTreeMap::new(),
            dynamic_vars: BTreeMap::new(),
        }
    }
}

impl UserSettings {
    pub fn load_json<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let text = fs::read_to_string(path.as_ref())?;
        serde_json::from_str(&text)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
    }

    pub fn save_json_atomic<P: AsRef<Path>>(&self, path: P) -> io::Result<()> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        atomic_write_via_save_tmp(path.as_ref(), json.as_bytes())
    }
}

/// 160×120 PNG 侧车缩略图存储路径助手（`<save_dir>/thumbs/slot_00.png` .. `slot_26.png`）
pub fn sidecar_thumbnail_path<P: AsRef<Path>>(save_dir: P, slot_index: usize) -> PathBuf {
    save_dir
        .as_ref()
        .join("thumbs")
        .join(format!("slot_{:02}.png", slot_index))
}

/// 原子写入 160×120 PNG 侧车缩略图
pub fn save_sidecar_thumbnail_atomic<P: AsRef<Path>>(
    save_dir: P,
    slot_index: usize,
    png_bytes: &[u8],
) -> io::Result<PathBuf> {
    let path = sidecar_thumbnail_path(save_dir, slot_index);
    atomic_write_via_save_tmp(&path, png_bytes)?;
    Ok(path)
}

/// 读取 160×120 PNG 侧车缩略图
pub fn load_sidecar_thumbnail<P: AsRef<Path>>(
    save_dir: P,
    slot_index: usize,
) -> io::Result<Vec<u8>> {
    fs::read(sidecar_thumbnail_path(save_dir, slot_index))
}
