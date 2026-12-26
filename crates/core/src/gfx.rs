//! 图形解码器（4 大巨坑守卫）、22 张 R8 遮罩、ANI/CUR 光标、128 槽离屏 Surface 管理器、
//! 28 种主视口转场分类器与纯净 CPU 160×120 缩略图生成器。
//!
//! 严格遵守架构蓝图红线：
//! - 守卫 1：`TITLE.GG0` 末尾缺 1 像素 (4B) 流耗尽安全补零不 panic；
//! - 守卫 2：`has_alpha && alpha.max() == 0` 自动置全图 Alpha=255（修复 `ggd_sc` 5 张假 Alpha 全 0 图）；
//! - 守卫 3：`EV*.GG2` 全画布二值差分正常按 `(0,0)` 叠加；
//! - 守卫 4：`DATA/EFF01..17.BIN` 与 `SEF01..05.BIN` 8bpp BMP 走调色板查表转线性 `R8`（自动处理 `EFF14/17` 反向调色板）；
//! - 坐标系：严格左上角 `(0,0)` 原点，Y 轴向下，Blit 全面支持有符号负坐标裁剪；
//! - 缩略图：从主视口 Surface 的当前视口矩形直接 CPU 双线性下采样为 160×120 RGB/PNG，零 GPU 回读。

use std::io;

use serde::{Deserialize, Serialize};

use crate::lru::ByteSize;

/// 逻辑画布基准宽高
pub const STAGE_WIDTH: u32 = 640;
pub const STAGE_HEIGHT: u32 = 480;
/// 引擎最大离屏 Surface 槽位数量（`0..127`）
pub const MAX_SURFACES: usize = 128;

/// 统一 RGBA8 解码图像
#[derive(Debug, Clone)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    /// 是否源图带有效 Alpha 通道（`GGA00000` flags & 1 且未触发全 0 假 Alpha 修复前标记）
    pub has_alpha: bool,
    /// 若触发了「假 Alpha 全 0 修复」则为 true（方便审计测试）
    pub fixed_zero_alpha: bool,
    /// 若触发了「流耗尽少像素补零容错」（如 `TITLE.GG0`）则记录缺少的字节数
    pub short_bytes: usize,
    /// 像素缓冲（行优先 Top-Down，长度 `width * height * 4`，顺序 `[R, G, B, A]`）
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    /// 创建纯色 RGBA8 图像
    pub fn solid(width: u32, height: u32, r: u8, g: u8, b: u8, a: u8) -> Self {
        let count = (width as usize).saturating_mul(height as usize);
        let mut pixels = Vec::with_capacity(count * 4);
        for _ in 0..count {
            pixels.extend_from_slice(&[r, g, b, a]);
        }
        Self {
            width,
            height,
            has_alpha: a < 255,
            fixed_zero_alpha: false,
            short_bytes: 0,
            pixels,
        }
    }

    #[inline]
    pub fn pixel_at(&self, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.pixels[idx],
            self.pixels[idx + 1],
            self.pixels[idx + 2],
            self.pixels[idx + 3],
        ]
    }
}

impl ByteSize for RgbaImage {
    fn byte_size(&self) -> usize {
        self.pixels.len()
    }
}

/// 按魔数自动识别并解码 `~FULL` (`B9 AA B3 B3`) 或 `GGA00000` 图像，输出统一 RGBA8
pub fn decode_ggd_any(data: &[u8]) -> io::Result<RgbaImage> {
    if data.len() >= 8 && &data[0..4] == b"\xB9\xAA\xB3\xB3" {
        decode_full(data)
    } else if data.len() >= 48 && &data[0..8] == b"GGA00000" {
        decode_gga0(data)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "未知 GGD 图像魔数 (len={}): {:02X?}",
                data.len(),
                &data[..data.len().min(8)]
            ),
        ))
    }
}

/// 解码 `~FULL` (`B9 AA B3 B3`) 24bpp BGR 图像（严格按 `0x40AEE0 + 0x40B190`）
pub fn decode_full(data: &[u8]) -> io::Result<RgbaImage> {
    if data.len() < 8 || &data[0..4] != b"\xB9\xAA\xB3\xB3" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "无效的 ~FULL 魔数",
        ));
    }
    let w = u16::from_le_bytes([data[4], data[5]]) as usize;
    let h = u16::from_le_bytes([data[6], data[7]]) as usize;
    if w == 0 || h == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "~FULL 图像尺寸为 0",
        ));
    }

    let stride = (w * 3 + 3) & !3;
    let expected = stride * h;
    let mut out = vec![0u8; expected];
    let mut pos = 8usize;
    let n_in = data.len();
    let mut di = 0usize;

    while di < expected && pos < n_in {
        let cmd = data[pos];
        pos += 1;
        match cmd {
            0 => {
                if pos >= n_in {
                    break;
                }
                let cnt = data[pos] as usize;
                pos += 1;
                if cnt > 0 && di >= 3 {
                    let px = [out[di - 3], out[di - 2], out[di - 1]];
                    for _ in 0..cnt {
                        if di + 3 > expected {
                            break;
                        }
                        out[di] = px[0];
                        out[di + 1] = px[1];
                        out[di + 2] = px[2];
                        di += 3;
                    }
                }
            }
            1 => {
                if pos + 2 > n_in {
                    break;
                }
                let cnt = data[pos] as usize;
                let dist = data[pos + 1] as usize;
                pos += 2;
                let nbytes = (cnt * 3).min(expected.saturating_sub(di));
                if nbytes > 0 && di >= dist * 3 {
                    let mut src = di - dist * 3;
                    for _ in 0..nbytes {
                        out[di] = out[src];
                        di += 1;
                        src += 1;
                    }
                }
            }
            2 => {
                if pos + 3 > n_in {
                    break;
                }
                let cnt = data[pos] as usize;
                let dist = (data[pos + 1] as usize) | ((data[pos + 2] as usize) << 8);
                pos += 3;
                let nbytes = (cnt * 3).min(expected.saturating_sub(di));
                if nbytes > 0 && di >= dist * 3 {
                    let mut src = di - dist * 3;
                    for _ in 0..nbytes {
                        out[di] = out[src];
                        di += 1;
                        src += 1;
                    }
                }
            }
            3 => {
                if pos >= n_in {
                    break;
                }
                let dist = data[pos] as usize;
                pos += 1;
                if di + 3 <= expected && di >= dist * 3 {
                    let src = di - dist * 3;
                    out[di] = out[src];
                    out[di + 1] = out[src + 1];
                    out[di + 2] = out[src + 2];
                    di += 3;
                }
            }
            4 => {
                if pos + 2 > n_in {
                    break;
                }
                let dist = (data[pos] as usize) | ((data[pos + 1] as usize) << 8);
                pos += 2;
                if di + 3 <= expected && di >= dist * 3 {
                    let src = di - dist * 3;
                    out[di] = out[src];
                    out[di + 1] = out[src + 1];
                    out[di + 2] = out[src + 2];
                    di += 3;
                }
            }
            _ => {
                let cnt = (cmd - 4) as usize;
                let nbytes = (cnt * 3)
                    .min(expected.saturating_sub(di))
                    .min(n_in.saturating_sub(pos));
                out[di..di + nbytes].copy_from_slice(&data[pos..pos + nbytes]);
                pos += nbytes;
                di += nbytes;
            }
        }
    }

    let short_bytes = expected.saturating_sub(di);
    let mut pixels = vec![0u8; w * h * 4];
    for y in 0..h {
        let row_src = &out[y * stride..y * stride + w * 3];
        let row_dst = &mut pixels[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let s = x * 3;
            let d = x * 4;
            row_dst[d] = row_src[s + 2]; // R
            row_dst[d + 1] = row_src[s + 1]; // G
            row_dst[d + 2] = row_src[s]; // B
            row_dst[d + 3] = 255; // A
        }
    }

    Ok(RgbaImage {
        width: w as u32,
        height: h as u32,
        has_alpha: false,
        fixed_zero_alpha: false,
        short_bytes,
        pixels,
    })
}

/// 解码 `GGA00000` 32bpp BGRA/BGRX 图像（严格按 `0x40B650 + 0x40B8E0`，内置守卫 1 & 守卫 2）
pub fn decode_gga0(data: &[u8]) -> io::Result<RgbaImage> {
    if data.len() < 48 || &data[0..8] != b"GGA00000" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "无效的 GGA00000 魔数或头部不足 48B",
        ));
    }
    let w = i16::from_le_bytes([data[8], data[9]]);
    let h = i16::from_le_bytes([data[10], data[11]]);
    if w <= 0 || h <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("GGA00000 尺寸非法: {}x{}", w, h),
        ));
    }
    let w = w as usize;
    let h = h as usize;
    let flags = data[15];
    let px_off = u32::from_le_bytes([data[16], data[17], data[18], data[19]]) as usize;
    let px_sz = u32::from_le_bytes([data[20], data[21], data[22], data[23]]) as usize;
    let end_in = px_off.saturating_add(px_sz).min(data.len());
    if px_off > data.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "GGA00000 像素流偏移越界",
        ));
    }

    let expected = w * h * 4;
    let mut out = vec![0u8; expected];
    let mut pos = px_off;
    let mut di = 0usize;
    let row_bytes = w * 4;

    // 守卫 1：流耗尽自动退出，剩余字节保持 0 填充，绝不因 `TITLE.GG0` 少 1 像素 (4B) panic！
    while pos < end_in && di < expected {
        let cmd = data[pos];
        pos += 1;
        if cmd >= 12 {
            let nbytes = ((cmd - 11) as usize * 4)
                .min(expected.saturating_sub(di))
                .min(end_in.saturating_sub(pos));
            out[di..di + nbytes].copy_from_slice(&data[pos..pos + nbytes]);
            pos += nbytes;
            di += nbytes;
        } else {
            match cmd {
                0 => {
                    if pos >= end_in {
                        break;
                    }
                    let cnt = data[pos] as usize;
                    pos += 1;
                    if cnt > 0 && di >= 4 {
                        let px = [out[di - 4], out[di - 3], out[di - 2], out[di - 1]];
                        for _ in 0..cnt {
                            if di + 4 > expected {
                                break;
                            }
                            out[di..di + 4].copy_from_slice(&px);
                            di += 4;
                        }
                    }
                }
                1 => {
                    if pos + 2 > end_in {
                        break;
                    }
                    let cnt = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
                    pos += 2;
                    if cnt > 0 && di >= 4 {
                        let px = [out[di - 4], out[di - 3], out[di - 2], out[di - 1]];
                        for _ in 0..cnt {
                            if di + 4 > expected {
                                break;
                            }
                            out[di..di + 4].copy_from_slice(&px);
                            di += 4;
                        }
                    }
                }
                2 => {
                    if pos >= end_in {
                        break;
                    }
                    let dist = (data[pos] as usize) << 2;
                    pos += 1;
                    if di >= dist && di + 4 <= expected {
                        let src = di - dist;
                        let px = [out[src], out[src + 1], out[src + 2], out[src + 3]];
                        out[di..di + 4].copy_from_slice(&px);
                        di += 4;
                    }
                }
                3 => {
                    if pos + 2 > end_in {
                        break;
                    }
                    let dist = (u16::from_le_bytes([data[pos], data[pos + 1]]) as usize) << 2;
                    pos += 2;
                    if di >= dist && di + 4 <= expected {
                        let src = di - dist;
                        let px = [out[src], out[src + 1], out[src + 2], out[src + 3]];
                        out[di..di + 4].copy_from_slice(&px);
                        di += 4;
                    }
                }
                4 => {
                    if pos + 2 > end_in {
                        break;
                    }
                    let dist = (data[pos] as usize) << 2;
                    let cnt = data[pos + 1] as usize;
                    pos += 2;
                    copy_lz4(&mut out, &mut di, dist, cnt * 4, expected);
                }
                5 => {
                    if pos + 3 > end_in {
                        break;
                    }
                    let dist = (data[pos] as usize) << 2;
                    let cnt = u16::from_le_bytes([data[pos + 1], data[pos + 2]]) as usize;
                    pos += 3;
                    copy_lz4(&mut out, &mut di, dist, cnt * 4, expected);
                }
                6 => {
                    if pos + 3 > end_in {
                        break;
                    }
                    let dist = (u16::from_le_bytes([data[pos], data[pos + 1]]) as usize) << 2;
                    let cnt = data[pos + 2] as usize;
                    pos += 3;
                    copy_lz4(&mut out, &mut di, dist, cnt * 4, expected);
                }
                7 => {
                    if pos + 4 > end_in {
                        break;
                    }
                    let dist = (u16::from_le_bytes([data[pos], data[pos + 1]]) as usize) << 2;
                    let cnt = u16::from_le_bytes([data[pos + 2], data[pos + 3]]) as usize;
                    pos += 4;
                    copy_lz4(&mut out, &mut di, dist, cnt * 4, expected);
                }
                8 => {
                    if di >= 4 && di + 4 <= expected {
                        let px = [out[di - 4], out[di - 3], out[di - 2], out[di - 1]];
                        out[di..di + 4].copy_from_slice(&px);
                        di += 4;
                    }
                }
                9 => {
                    if di >= row_bytes && di + 4 <= expected {
                        let src = di - row_bytes;
                        let px = [out[src], out[src + 1], out[src + 2], out[src + 3]];
                        out[di..di + 4].copy_from_slice(&px);
                        di += 4;
                    }
                }
                10 => {
                    if di >= row_bytes + 4 && di + 4 <= expected {
                        let src = di - row_bytes - 4;
                        let px = [out[src], out[src + 1], out[src + 2], out[src + 3]];
                        out[di..di + 4].copy_from_slice(&px);
                        di += 4;
                    }
                }
                11 => {
                    if di + 4 >= row_bytes && di + 4 <= expected {
                        let src = di + 4 - row_bytes;
                        if src + 4 <= di {
                            let px = [out[src], out[src + 1], out[src + 2], out[src + 3]];
                            out[di..di + 4].copy_from_slice(&px);
                            di += 4;
                        }
                    }
                }
                _ => unreachable!(),
            }
        }
    }

    let short_bytes = expected.saturating_sub(di);
    let has_alpha_flag = (flags & 1) != 0;

    // BGRA -> RGBA 并检测「假 Alpha 全 0」巨坑（守卫 2）
    let mut alpha_max = 0u8;
    for px in out.chunks_exact_mut(4) {
        let b = px[0];
        let r = px[2];
        px[0] = r;
        px[2] = b;
        if has_alpha_flag {
            if px[3] > alpha_max {
                alpha_max = px[3];
            }
        } else {
            px[3] = 255;
        }
    }

    let mut fixed_zero_alpha = false;
    if has_alpha_flag && alpha_max == 0 {
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
        fixed_zero_alpha = true;
    }

    Ok(RgbaImage {
        width: w as u32,
        height: h as u32,
        has_alpha: has_alpha_flag && !fixed_zero_alpha,
        fixed_zero_alpha,
        short_bytes,
        pixels: out,
    })
}

#[inline]
fn copy_lz4(out: &mut [u8], di: &mut usize, dist: usize, raw_nbytes: usize, expected: usize) {
    let nbytes = raw_nbytes.min(expected.saturating_sub(*di));
    if nbytes == 0 || *di < dist {
        return;
    }
    let mut src = *di - dist;
    for _ in 0..nbytes {
        out[*di] = out[src];
        *di += 1;
        src += 1;
    }
}

/// 守卫 4：解码 `DATA/EFF01..17.BIN` / `SEF01..05.BIN` 8bpp BMP 转场遮罩为线性 `R8`（320×240）
///
/// 必须经由 BMP 调色板查表获取真实灰度，自动正确处理 `EFF14.BIN` / `EFF17.BIN` 的反向调色板（255→0）。
#[derive(Debug, Clone)]
pub struct MaskR8 {
    pub width: u32,
    pub height: u32,
    /// Top-Down 线性灰度值 `[0..=255]`，长度 `width * height`
    pub data: Vec<u8>,
    /// 记录调色板是否为倒序（用于测试审计验证 EFF14/EFF17）
    pub inverted_palette: bool,
}

pub fn decode_mask_bmp_r8(raw: &[u8]) -> io::Result<MaskR8> {
    if raw.len() < 54 || &raw[0..2] != b"BM" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "无效的 BMP 遮罩文件头",
        ));
    }
    let px_offset = u32::from_le_bytes([raw[10], raw[11], raw[12], raw[13]]) as usize;
    let dib_size = u32::from_le_bytes([raw[14], raw[15], raw[16], raw[17]]) as usize;
    let width = i32::from_le_bytes([raw[18], raw[19], raw[20], raw[21]]);
    let height_raw = i32::from_le_bytes([raw[22], raw[23], raw[24], raw[25]]);
    let bpp = u16::from_le_bytes([raw[28], raw[29]]);
    let colors_used = u32::from_le_bytes([raw[46], raw[47], raw[48], raw[49]]) as usize;

    if width <= 0 || height_raw == 0 || bpp != 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("非 8bpp BMP 遮罩: {}x{} bpp={}", width, height_raw, bpp),
        ));
    }

    let w = width as usize;
    let h = height_raw.unsigned_abs() as usize;
    let top_down = height_raw < 0;

    let pal_off = 14 + dib_size;
    let pal_cnt = if colors_used == 0 {
        256
    } else {
        colors_used.min(256)
    };
    if pal_off + pal_cnt * 4 > raw.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "BMP 调色板数据截断",
        ));
    }

    let mut lut = [0u8; 256];
    for i in 0..pal_cnt {
        let p = &raw[pal_off + i * 4..pal_off + i * 4 + 4];
        // BMP RGBQUAD 顺序 B, G, R, Reserved；取标准亮度
        let b = p[0] as u32;
        let g = p[1] as u32;
        let r = p[2] as u32;
        lut[i] = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
    }
    let inverted_palette = pal_cnt >= 2 && lut[0] > lut[pal_cnt - 1];

    let row_stride = (w + 3) & !3;
    if px_offset + row_stride * h > raw.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "BMP 像素区截断",
        ));
    }

    let mut data = vec![0u8; w * h];
    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let src_row = &raw[px_offset + src_y * row_stride..px_offset + src_y * row_stride + w];
        let dst_row = &mut data[y * w..(y + 1) * w];
        for x in 0..w {
            dst_row[x] = lut[src_row[x] as usize];
        }
    }

    Ok(MaskR8 {
        width: w as u32,
        height: h as u32,
        data,
        inverted_palette,
    })
}

/// 解析后的 `.CUR` 或 `.ANI` 光标单帧
#[derive(Debug, Clone)]
pub struct CursorFrame {
    pub hotspot_x: u16,
    pub hotspot_y: u16,
    pub image: RgbaImage,
}

/// 解析后的光标资源（静态 `.CUR` 或动画 `.ANI`）
#[derive(Debug, Clone)]
pub struct CursorAsset {
    /// 每帧时长（毫秒，默认 100ms，按 jiffy = 1/60s 换算）
    pub frame_durations_ms: Vec<u32>,
    pub frames: Vec<CursorFrame>,
}

/// 解析 `.CUR` 或 `.ANI`（RIFF ACON）光标资产
pub fn decode_cursor_or_ani(raw: &[u8]) -> io::Result<CursorAsset> {
    if raw.len() >= 12 && &raw[0..4] == b"RIFF" && &raw[8..12] == b"ACON" {
        decode_ani(raw)
    } else {
        let frame = decode_cur_single(raw)?;
        Ok(CursorAsset {
            frame_durations_ms: vec![100],
            frames: vec![frame],
        })
    }
}

fn decode_ani(raw: &[u8]) -> io::Result<CursorAsset> {
    let mut pos = 12usize;
    let mut default_jiffies = 6u32;
    let mut rates: Vec<u32> = Vec::new();
    let mut frames: Vec<CursorFrame> = Vec::new();

    while pos + 8 <= raw.len() {
        let tag = &raw[pos..pos + 4];
        let sz = u32::from_le_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]])
            as usize;
        pos += 8;
        let end = pos.saturating_add(sz).min(raw.len());
        let chunk = &raw[pos..end];

        if tag == b"anih" && chunk.len() >= 32 {
            let jif = u32::from_le_bytes([chunk[28], chunk[29], chunk[30], chunk[31]]);
            if jif > 0 {
                default_jiffies = jif;
            }
        } else if tag == b"rate" {
            for c in chunk.chunks_exact(4) {
                rates.push(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
            }
        } else if tag == b"LIST" && chunk.len() >= 4 && &chunk[0..4] == b"fram" {
            let mut fpos = 4usize;
            while fpos + 8 <= chunk.len() {
                let ftag = &chunk[fpos..fpos + 4];
                let fsz = u32::from_le_bytes([
                    chunk[fpos + 4],
                    chunk[fpos + 5],
                    chunk[fpos + 6],
                    chunk[fpos + 7],
                ]) as usize;
                fpos += 8;
                let fend = fpos.saturating_add(fsz).min(chunk.len());
                if ftag == b"icon" {
                    if let Ok(fr) = decode_cur_single(&chunk[fpos..fend]) {
                        frames.push(fr);
                    }
                }
                fpos = fend + (fsz & 1);
            }
        }

        pos = end + (sz & 1);
    }

    if frames.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ANI 光标中未解析出任何有效帧",
        ));
    }
    let durations = (0..frames.len())
        .map(|i| {
            let jif = rates.get(i).copied().unwrap_or(default_jiffies).max(1);
            ((jif as u64 * 1000) / 60).max(16) as u32
        })
        .collect();

    Ok(CursorAsset {
        frame_durations_ms: durations,
        frames,
    })
}

fn decode_cur_single(raw: &[u8]) -> io::Result<CursorFrame> {
    if raw.len() < 22 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "CUR 头部不足"));
    }
    let count = u16::from_le_bytes([raw[4], raw[5]]);
    if count == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "CUR 帧数为 0"));
    }
    let w_byte = raw[6];
    let h_byte = raw[7];
    let hotspot_x = u16::from_le_bytes([raw[10], raw[11]]);
    let hotspot_y = u16::from_le_bytes([raw[12], raw[13]]);
    let img_sz = u32::from_le_bytes([raw[14], raw[15], raw[16], raw[17]]) as usize;
    let img_off = u32::from_le_bytes([raw[18], raw[19], raw[20], raw[21]]) as usize;
    if img_off + 40 > raw.len() || img_off + img_sz > raw.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "CUR DIB 数据越界",
        ));
    }
    let dib = &raw[img_off..img_off + img_sz];
    let hdr_sz = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
    let w = if w_byte == 0 {
        i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]).max(1) as usize
    } else {
        w_byte as usize
    };
    let h = if h_byte == 0 {
        (i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]).unsigned_abs() as usize / 2).max(1)
    } else {
        h_byte as usize
    };
    let bpp = u16::from_le_bytes([dib[14], dib[15]]);
    let mut pixels = vec![0u8; w * h * 4];

    match bpp {
        1 | 4 | 8 => {
            let pal_cnt = 1usize << bpp;
            let pal_off = hdr_sz;
            let xor_off = pal_off + pal_cnt * 4;
            let xor_stride = ((w * bpp as usize + 31) / 32) * 4;
            let and_off = xor_off + xor_stride * h;
            let and_stride = ((w + 31) / 32) * 4;

            for y in 0..h {
                let src_y = h - 1 - y;
                for x in 0..w {
                    let idx = match bpp {
                        8 => dib.get(xor_off + src_y * xor_stride + x).copied().unwrap_or(0) as usize,
                        4 => {
                            let byte = dib
                                .get(xor_off + src_y * xor_stride + x / 2)
                                .copied()
                                .unwrap_or(0);
                            (if x % 2 == 0 { byte >> 4 } else { byte & 0x0F }) as usize
                        }
                        1 => {
                            let byte = dib
                                .get(xor_off + src_y * xor_stride + x / 8)
                                .copied()
                                .unwrap_or(0);
                            ((byte >> (7 - (x & 7))) & 1) as usize
                        }
                        _ => 0,
                    };
                    let p_off = pal_off + idx * 4;
                    let (b, g, r) = if p_off + 3 <= dib.len() {
                        (dib[p_off], dib[p_off + 1], dib[p_off + 2])
                    } else {
                        (0, 0, 0)
                    };
                    let and_bit = dib
                        .get(and_off + src_y * and_stride + x / 8)
                        .map(|&byte| (byte >> (7 - (x & 7))) & 1)
                        .unwrap_or(0);
                    let dst = (y * w + x) * 4;
                    pixels[dst] = r;
                    pixels[dst + 1] = g;
                    pixels[dst + 2] = b;
                    pixels[dst + 3] = if and_bit == 0 { 255 } else { 0 };
                }
            }
        }
        24 | 32 => {
            let bytes_per_px = (bpp / 8) as usize;
            let xor_stride = ((w * bytes_per_px) + 3) & !3;
            let xor_off = hdr_sz;
            let and_off = xor_off + xor_stride * h;
            let and_stride = ((w + 31) / 32) * 4;
            for y in 0..h {
                let src_y = h - 1 - y;
                for x in 0..w {
                    let s = xor_off + src_y * xor_stride + x * bytes_per_px;
                    let d = (y * w + x) * 4;
                    if s + bytes_per_px <= dib.len() {
                        pixels[d] = dib[s + 2];
                        pixels[d + 1] = dib[s + 1];
                        pixels[d + 2] = dib[s];
                        pixels[d + 3] = if bytes_per_px == 4 {
                            dib[s + 3]
                        } else {
                            let and_bit = dib
                                .get(and_off + src_y * and_stride + x / 8)
                                .map(|&byte| (byte >> (7 - (x & 7))) & 1)
                                .unwrap_or(0);
                            if and_bit == 0 { 255 } else { 0 }
                        };
                    }
                }
            }
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("不支持的 CUR bpp={}", bpp),
            ));
        }
    }

    Ok(CursorFrame {
        hotspot_x,
        hotspot_y,
        image: RgbaImage {
            width: w as u32,
            height: h as u32,
            has_alpha: true,
            fixed_zero_alpha: false,
            short_bytes: 0,
            pixels,
        },
    })
}

/// 离屏 Blit 合成模式（对应 `Op 0x57 mode 0/1/20/21`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlitMode {
    /// `mode = 0`: 按源图像 Alpha 通道 / 掩码混合 Blit（含半透明立绘、二值差分 CG 叠层）
    AlphaMask,
    /// `mode = 1`: 不透明直接像素拷贝（含负坐标裁剪）
    OpaqueCopy,
    /// `mode = 20`: 全局不透明度 `alpha(0..255)` 混合
    GlobalAlpha(u8),
    /// `mode = 21`: 源 Alpha 掩码 × 全局不透明度 `alpha(0..255)` 混合
    MaskedGlobalAlpha(u8),
}

/// 转场渲染执行管线分类（遵守师父红线：常规走 GLES3 Shader，不规则/块反馈走 Rust CPU 插帧）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionBackend {
    /// Godot GLES3 Shader 零拷贝执行
    GodotShader,
    /// Rust CPU 逐帧计算过渡帧上传（单帧 640×480 RGBA8 仅 1.2MB）
    RustCpuFrame,
}

/// 28 种主视口转场分类（100% 对照 `0x40DF5F..0x40E348` 跳转表与 `0x55`/`0x60`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionKind {
    /// `mode 2`: 垂直方向展开/擦除
    VerticalWipe,
    /// `mode 3 / 4`: 水平滑入/擦除（`dir: 1=左->右, 0=右->左`）
    HorizontalWipe { left_to_right: bool },
    /// `mode 5 / 6`: 垂直滑入/擦除（`dir: 1=上->下, 0=下->上`）
    VerticalSlide { top_to_bottom: bool },
    /// `mode 7 / 8`: 水平卷轴推入
    HorizontalPush { left_to_right: bool },
    /// `mode 9 / 10`: 垂直卷轴推入
    VerticalPush { top_to_bottom: bool },
    /// `mode 11 / 13`: 水平百叶窗（`rev` 反转方向）
    HorizontalBlinds { reverse: bool },
    /// `mode 12 / 14`: 垂直百叶窗（`rev` 反转方向）
    VerticalBlinds { reverse: bool },
    /// `mode 15 / 16`: 块状马赛克/百叶擦除（带 2 额外步进参数 `p1, p2`）
    MosaicBlocks { reverse: bool, step_x: i32, step_y: i32 },
    /// `mode 17 / 18`: 对角线/栅格擦除（带 2 额外参数 `p1, p2`）
    GridShutter { reverse: bool, step_x: i32, step_y: i32 },
    /// `mode 19`: 交叉淡入淡出（全游戏最高频：1,065 次！）
    CrossFade,
    /// `mode 24 / 25 / 26 / 27`: 4 方向矩形扩散/收缩擦除（`dir = 0..3`）
    DirectionalIris { direction: u8 },
    /// `mode 28 / 29`: 复杂交错条纹/波纹/分块反馈转场（12 参数，带 4 额外控制量）
    WaveInterlace {
        reverse: bool,
        param1: i32,
        param2: i32,
        param3: i32,
        param4: i32,
    },
    /// `Op 0x55`: 纯色淡入/淡出/闪屏
    FadeToColor { r: u8, g: u8, b: u8 },
    /// `Op 0x60`: 灰度 R8 遮罩图擦除
    MaskWipe {
        direction: i32,
        invert: bool,
        step: i32,
    },
}

/// 强类型主视口转场指令（供 Godot 哑终端 Shader 或 Rust 插帧器消费）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransitionCommand {
    pub raw_mode: u8,
    pub kind: TransitionKind,
    pub backend: TransitionBackend,
    pub src_surface: usize,
    pub src_rect: [i32; 4], // [x, y, w, h]
    pub dst_pos: [i32; 2],  // [dst_x, dst_y]
    pub duration_ms: u32,
    pub mask_name: Option<String>,
}

/// 根据 `0x40DF5F..0x40E348` 跳转表精确分类 `Op 0x57` 的全部 28 种主视口转场模式
pub fn classify_op57_transition(
    mode: u8,
    src_surf: usize,
    src_rect: [i32; 4],
    duration_ms: u32,
    dst_pos: [i32; 2],
    extra: &[i32],
) -> TransitionCommand {
    let p0 = extra.first().copied().unwrap_or(1);
    let p1 = extra.get(1).copied().unwrap_or(1);
    let p2 = extra.get(2).copied().unwrap_or(0);
    let p3 = extra.get(3).copied().unwrap_or(0);

    let (kind, backend) = match mode {
        2 => (TransitionKind::VerticalWipe, TransitionBackend::GodotShader),
        3 => (
            TransitionKind::HorizontalWipe {
                left_to_right: true,
            },
            TransitionBackend::GodotShader,
        ),
        4 => (
            TransitionKind::HorizontalWipe {
                left_to_right: false,
            },
            TransitionBackend::GodotShader,
        ),
        5 => (
            TransitionKind::VerticalSlide {
                top_to_bottom: true,
            },
            TransitionBackend::GodotShader,
        ),
        6 => (
            TransitionKind::VerticalSlide {
                top_to_bottom: false,
            },
            TransitionBackend::GodotShader,
        ),
        7 => (
            TransitionKind::HorizontalPush {
                left_to_right: true,
            },
            TransitionBackend::GodotShader,
        ),
        8 => (
            TransitionKind::HorizontalPush {
                left_to_right: false,
            },
            TransitionBackend::GodotShader,
        ),
        9 => (
            TransitionKind::VerticalPush {
                top_to_bottom: true,
            },
            TransitionBackend::GodotShader,
        ),
        10 => (
            TransitionKind::VerticalPush {
                top_to_bottom: false,
            },
            TransitionBackend::GodotShader,
        ),
        11 => (
            TransitionKind::HorizontalBlinds { reverse: false },
            TransitionBackend::GodotShader,
        ),
        12 => (
            TransitionKind::VerticalBlinds { reverse: false },
            TransitionBackend::GodotShader,
        ),
        13 => (
            TransitionKind::HorizontalBlinds { reverse: true },
            TransitionBackend::GodotShader,
        ),
        14 => (
            TransitionKind::VerticalBlinds { reverse: true },
            TransitionBackend::GodotShader,
        ),
        15 => (
            TransitionKind::MosaicBlocks {
                reverse: true,
                step_x: p0,
                step_y: p1,
            },
            TransitionBackend::RustCpuFrame,
        ),
        16 => (
            TransitionKind::MosaicBlocks {
                reverse: false,
                step_x: p0,
                step_y: p1,
            },
            TransitionBackend::RustCpuFrame,
        ),
        17 => (
            TransitionKind::GridShutter {
                reverse: true,
                step_x: p0,
                step_y: p1,
            },
            TransitionBackend::RustCpuFrame,
        ),
        18 => (
            TransitionKind::GridShutter {
                reverse: false,
                step_x: p0,
                step_y: p1,
            },
            TransitionBackend::RustCpuFrame,
        ),
        19 => (TransitionKind::CrossFade, TransitionBackend::GodotShader),
        24..=27 => (
            TransitionKind::DirectionalIris {
                direction: mode - 24,
            },
            TransitionBackend::GodotShader,
        ),
        28 => (
            TransitionKind::WaveInterlace {
                reverse: true,
                param1: p0,
                param2: p1,
                param3: p2,
                param4: p3,
            },
            TransitionBackend::RustCpuFrame,
        ),
        29 => (
            TransitionKind::WaveInterlace {
                reverse: false,
                param1: p0,
                param2: p1,
                param3: p2,
                param4: p3,
            },
            TransitionBackend::RustCpuFrame,
        ),
        _ => (TransitionKind::CrossFade, TransitionBackend::GodotShader),
    };

    TransitionCommand {
        raw_mode: mode,
        kind,
        backend,
        src_surface: src_surf,
        src_rect,
        dst_pos,
        duration_ms,
        mask_name: None,
    }
}

/// 单个离屏 Surface（32bpp RGBA8）
#[derive(Debug, Clone)]
pub struct Surface {
    pub width: u32,
    pub height: u32,
    /// 记录最后一次直接加载的图像名（用于语言热切精准重绘受影响 UI Surface）
    pub last_loaded_image: Option<String>,
    /// 源图原始是否有 Alpha（用于 `mode=0/21` 掩码 Blit 判定）
    pub has_alpha: bool,
    /// 内容修改代数（每次写入递增，用于大画布 Shader 卷屏精准判定是否需重传纹理）
    pub generation: u64,
    pub pixels: Vec<u8>,
}

impl Surface {
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize) * (height as usize) * 4;
        let mut pixels = vec![0u8; len];
        // 默认不透明纯黑（RGBA = 0,0,0,255）
        for px in pixels.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Self {
            width,
            height,
            last_loaded_image: None,
            has_alpha: false,
            generation: 1,
            pixels,
        }
    }

    pub fn fill_rgb(&mut self, r: u8, g: u8, b: u8) {
        for px in self.pixels.chunks_exact_mut(4) {
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = 255;
        }
        self.last_loaded_image = None;
        self.has_alpha = false;
        self.generation = self.generation.wrapping_add(1);
    }
}

/// 128 槽离屏 Surface 管理器（`START.ISF` 实际创建 `0..13`，含 `640×960`/`960×680`/`1280×480` 大画布）
pub struct SurfaceManager {
    slots: Vec<Option<Surface>>,
    /// 当前绑定的主视口 Surface 编号（默认 0，由 `Op 0x51` 设置）
    display_surface: usize,
    /// 主视口在 `display_surface` 上的左上角视口偏移（支持大画布卷屏）
    viewport_x: i32,
    viewport_y: i32,
    /// 主视口内容脏标记（用于驱动 Godot 预分配 `ImageTexture.update()`）
    display_dirty: bool,
}

impl Default for SurfaceManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SurfaceManager {
    pub fn new() -> Self {
        Self {
            slots: vec![None; MAX_SURFACES],
            display_surface: 0,
            viewport_x: 0,
            viewport_y: 0,
            display_dirty: true,
        }
    }

    /// `Op 0x50`: 创建指定槽位离屏 Surface（默认填黑）
    pub fn create_surface(&mut self, id: usize, w: u32, h: u32) -> bool {
        if id >= MAX_SURFACES || w == 0 || h == 0 {
            return false;
        }
        let next_gen = self.slots[id]
            .as_ref()
            .map(|s| s.generation.wrapping_add(1))
            .unwrap_or(1);
        let mut surf = Surface::new(w, h);
        surf.generation = next_gen;
        self.slots[id] = Some(surf);
        if id == self.display_surface {
            self.display_dirty = true;
        }
        true
    }

    pub fn get(&self, id: usize) -> Option<&Surface> {
        self.slots.get(id).and_then(|s| s.as_ref())
    }

    pub fn get_mut(&mut self, id: usize) -> Option<&mut Surface> {
        self.slots.get_mut(id).and_then(|s| s.as_mut())
    }

    /// `Op 0x51`: 绑定主视口至指定 Surface 与视口左上角 `(vx, vy)`
    pub fn set_display_surface(&mut self, id: usize, vx: i32, vy: i32) {
        if id < MAX_SURFACES {
            self.display_surface = id;
            self.viewport_x = vx;
            self.viewport_y = vy;
            self.display_dirty = true;
        }
    }

    pub fn display_surface_id(&self) -> usize {
        self.display_surface
    }

    pub fn viewport_offset(&self) -> (i32, i32) {
        (self.viewport_x, self.viewport_y)
    }

    pub fn is_display_dirty(&self) -> bool {
        self.display_dirty
    }

    pub fn clear_display_dirty(&mut self) {
        self.display_dirty = false;
    }

    /// `Op 0x53`: 纯色填充指定 Surface
    pub fn fill_surface(&mut self, id: usize, r: u8, g: u8, b: u8) {
        if let Some(s) = self.get_mut(id) {
            s.fill_rgb(r, g, b);
            if id == self.display_surface {
                self.display_dirty = true;
            }
        }
    }

    /// `Op 0x56`: 将解码后的 RGBA8 图像贴入目标 Surface 左上角 `(0,0)`
    ///
    /// 遵循原引擎 `0x40D3A0` 语义：
    /// - 若目标槽尚未创建，按图像尺寸自动创建；
    /// - 若目标槽已存在且图像不大于目标槽，保留原大画布尺寸并将图像写入 `(0,0)`；
    /// - 若图像比目标槽更大，按图像尺寸扩容替换。
    pub fn load_ggd_to_surface(&mut self, id: usize, img: &RgbaImage, source_name: Option<&str>) {
        if id >= MAX_SURFACES {
            return;
        }
        let prev_gen = self.slots[id].as_ref().map(|s| s.generation).unwrap_or(0);
        let need_replace = match self.slots[id].as_ref() {
            None => true,
            Some(s) => img.width > s.width || img.height > s.height,
        };
        if need_replace {
            let mut surf = Surface::new(img.width, img.height);
            surf.generation = prev_gen;
            self.slots[id] = Some(surf);
        }
        if let Some(dst) = self.slots[id].as_mut() {
            let dst_w = dst.width as usize;
            let copy_w = (img.width as usize).min(dst_w);
            let copy_h = (img.height as usize).min(dst.height as usize);
            let src_w = img.width as usize;
            for y in 0..copy_h {
                let s_off = y * src_w * 4;
                let d_off = y * dst_w * 4;
                dst.pixels[d_off..d_off + copy_w * 4]
                    .copy_from_slice(&img.pixels[s_off..s_off + copy_w * 4]);
            }
            dst.has_alpha = img.has_alpha;
            dst.last_loaded_image = source_name.map(|s| s.to_string());
            dst.generation = dst.generation.wrapping_add(1);
            if id == self.display_surface {
                self.display_dirty = true;
            }
        }
    }

    /// 离屏 Blit（`Op 0x57 mode 0/1/20/21`），严格左上角 `(0,0)` 原点 + 有符号负坐标裁剪
    #[allow(clippy::too_many_arguments)]
    pub fn blit_offscreen(
        &mut self,
        src_id: usize,
        src_x: i32,
        src_y: i32,
        width: i32,
        height: i32,
        dst_id: usize,
        dst_x: i32,
        dst_y: i32,
        mode: BlitMode,
    ) {
        if src_id >= MAX_SURFACES || dst_id >= MAX_SURFACES || width <= 0 || height <= 0 {
            return;
        }
        let (src_w, src_h, src_has_alpha) = match self.slots[src_id].as_ref() {
            Some(s) => (s.width as i32, s.height as i32, s.has_alpha),
            None => return,
        };
        let (dst_w, dst_h) = match self.slots[dst_id].as_ref() {
            Some(s) => (s.width as i32, s.height as i32),
            None => return,
        };

        // 精确有符号负坐标裁剪（同时裁剪源矩形与目标矩形）
        let mut sx = src_x;
        let mut sy = src_y;
        let mut dx = dst_x;
        let mut dy = dst_y;
        let mut w = width;
        let mut h = height;

        if sx < 0 {
            let cut = -sx;
            sx = 0;
            dx += cut;
            w -= cut;
        }
        if sy < 0 {
            let cut = -sy;
            sy = 0;
            dy += cut;
            h -= cut;
        }
        if dx < 0 {
            let cut = -dx;
            dx = 0;
            sx += cut;
            w -= cut;
        }
        if dy < 0 {
            let cut = -dy;
            dy = 0;
            sy += cut;
            h -= cut;
        }
        if sx + w > src_w {
            w = src_w - sx;
        }
        if sy + h > src_h {
            h = src_h - sy;
        }
        if dx + w > dst_w {
            w = dst_w - dx;
        }
        if dy + h > dst_h {
            h = dst_h - dy;
        }
        if w <= 0 || h <= 0 {
            return;
        }

        // 支持同槽 Blit（极少见，通过行克隆安全避免借用冲突）
        let src_snapshot = if src_id == dst_id {
            Some(self.slots[src_id].as_ref().unwrap().pixels.clone())
        } else {
            None
        };

        let (src_pixels, dst_pixels): (&[u8], &mut [u8]) = if let Some(ref snap) = src_snapshot {
            (snap.as_slice(), self.slots[dst_id].as_mut().unwrap().pixels.as_mut_slice())
        } else {
            let (left, right) = self.slots.split_at_mut(src_id.max(dst_id));
            if src_id < dst_id {
                (
                    left[src_id].as_ref().unwrap().pixels.as_slice(),
                    right[0].as_mut().unwrap().pixels.as_mut_slice(),
                )
            } else {
                (
                    right[0].as_ref().unwrap().pixels.as_slice(),
                    left[dst_id].as_mut().unwrap().pixels.as_mut_slice(),
                )
            }
        };

        let sw = src_w as usize;
        let dw = dst_w as usize;
        let uw = w as usize;
        let uh = h as usize;
        let usx = sx as usize;
        let usy = sy as usize;
        let udx = dx as usize;
        let udy = dy as usize;

        for row in 0..uh {
            let s_row = (usy + row) * sw * 4 + usx * 4;
            let d_row = (udy + row) * dw * 4 + udx * 4;
            match mode {
                BlitMode::OpaqueCopy => {
                    for x in 0..uw {
                        let s = s_row + x * 4;
                        let d = d_row + x * 4;
                        dst_pixels[d] = src_pixels[s];
                        dst_pixels[d + 1] = src_pixels[s + 1];
                        dst_pixels[d + 2] = src_pixels[s + 2];
                        dst_pixels[d + 3] = 255;
                    }
                }
                BlitMode::AlphaMask => {
                    if !src_has_alpha {
                        // 无 Alpha 源图直接覆盖拷贝
                        for x in 0..uw {
                            let s = s_row + x * 4;
                            let d = d_row + x * 4;
                            dst_pixels[d] = src_pixels[s];
                            dst_pixels[d + 1] = src_pixels[s + 1];
                            dst_pixels[d + 2] = src_pixels[s + 2];
                            dst_pixels[d + 3] = 255;
                        }
                    } else {
                        for x in 0..uw {
                            let s = s_row + x * 4;
                            let a = src_pixels[s + 3] as u32;
                            if a == 0 {
                                continue;
                            }
                            let d = d_row + x * 4;
                            if a == 255 {
                                dst_pixels[d] = src_pixels[s];
                                dst_pixels[d + 1] = src_pixels[s + 1];
                                dst_pixels[d + 2] = src_pixels[s + 2];
                                dst_pixels[d + 3] = 255;
                            } else {
                                let inv = 255 - a;
                                dst_pixels[d] =
                                    ((src_pixels[s] as u32 * a + dst_pixels[d] as u32 * inv) / 255)
                                        as u8;
                                dst_pixels[d + 1] = ((src_pixels[s + 1] as u32 * a
                                    + dst_pixels[d + 1] as u32 * inv)
                                    / 255) as u8;
                                dst_pixels[d + 2] = ((src_pixels[s + 2] as u32 * a
                                    + dst_pixels[d + 2] as u32 * inv)
                                    / 255) as u8;
                                dst_pixels[d + 3] = 255;
                            }
                        }
                    }
                }
                BlitMode::GlobalAlpha(alpha) => {
                    let a = alpha as u32;
                    if a == 0 {
                        continue;
                    }
                    let inv = 255 - a;
                    for x in 0..uw {
                        let s = s_row + x * 4;
                        let d = d_row + x * 4;
                        dst_pixels[d] =
                            ((src_pixels[s] as u32 * a + dst_pixels[d] as u32 * inv) / 255) as u8;
                        dst_pixels[d + 1] = ((src_pixels[s + 1] as u32 * a
                            + dst_pixels[d + 1] as u32 * inv)
                            / 255) as u8;
                        dst_pixels[d + 2] = ((src_pixels[s + 2] as u32 * a
                            + dst_pixels[d + 2] as u32 * inv)
                            / 255) as u8;
                        dst_pixels[d + 3] = 255;
                    }
                }
                BlitMode::MaskedGlobalAlpha(global_a) => {
                    let ga = global_a as u32;
                    if ga == 0 {
                        continue;
                    }
                    for x in 0..uw {
                        let s = s_row + x * 4;
                        let sa = if src_has_alpha {
                            src_pixels[s + 3] as u32
                        } else {
                            255
                        };
                        let a = (sa * ga) / 255;
                        if a == 0 {
                            continue;
                        }
                        let d = d_row + x * 4;
                        let inv = 255 - a;
                        dst_pixels[d] =
                            ((src_pixels[s] as u32 * a + dst_pixels[d] as u32 * inv) / 255) as u8;
                        dst_pixels[d + 1] = ((src_pixels[s + 1] as u32 * a
                            + dst_pixels[d + 1] as u32 * inv)
                            / 255) as u8;
                        dst_pixels[d + 2] = ((src_pixels[s + 2] as u32 * a
                            + dst_pixels[d + 2] as u32 * inv)
                            / 255) as u8;
                        dst_pixels[d + 3] = 255;
                    }
                }
            }
        }

        if let Some(dst) = self.slots[dst_id].as_mut() {
            dst.generation = dst.generation.wrapping_add(1);
        }
        if dst_id == self.display_surface {
            self.display_dirty = true;
        }
    }

    /// 提取当前主视口 640×480 纯净帧快照（RGBA8，长度 640*480*4）
    pub fn snapshot_display_rgba640x480(&self) -> Vec<u8> {
        let mut out = vec![0u8; (STAGE_WIDTH * STAGE_HEIGHT * 4) as usize];
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
        let Some(surf) = self.get(self.display_surface) else {
            return out;
        };
        let sw = surf.width as i32;
        let sh = surf.height as i32;
        for y in 0..STAGE_HEIGHT as i32 {
            let sy = self.viewport_y + y;
            if sy < 0 || sy >= sh {
                continue;
            }
            for x in 0..STAGE_WIDTH as i32 {
                let sx = self.viewport_x + x;
                if sx < 0 || sx >= sw {
                    continue;
                }
                let s = ((sy as usize) * (surf.width as usize) + (sx as usize)) * 4;
                let d = ((y as usize) * (STAGE_WIDTH as usize) + (x as usize)) * 4;
                out[d] = surf.pixels[s];
                out[d + 1] = surf.pixels[s + 1];
                out[d + 2] = surf.pixels[s + 2];
                out[d + 3] = 255;
            }
        }
        out
    }

    /// 纯净主视口 CPU 双线性/盒式下采样为 160×120 RGB24（`640×480 -> 160×120` 精确 4×4 均值，零 GPU 回读！）
    pub fn capture_thumbnail_160x120_rgb(&self) -> Vec<u8> {
        let frame = self.snapshot_display_rgba640x480();
        let mut rgb = vec![0u8; 160 * 120 * 3];
        for ty in 0..120usize {
            for tx in 0..160usize {
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                for dy in 0..4usize {
                    let sy = ty * 4 + dy;
                    let row_off = sy * 640 * 4;
                    for dx in 0..4usize {
                        let sx = tx * 4 + dx;
                        let off = row_off + sx * 4;
                        sr += frame[off] as u32;
                        sg += frame[off + 1] as u32;
                        sb += frame[off + 2] as u32;
                    }
                }
                let d = (ty * 160 + tx) * 3;
                rgb[d] = (sr >> 4) as u8;
                rgb[d + 1] = (sg >> 4) as u8;
                rgb[d + 2] = (sb >> 4) as u8;
            }
        }
        rgb
    }

    /// 将纯净主视口 160×120 缩略图编码为标准 PNG 字节（供侧车缓存与 Godot 直显，零 GPU 同步）
    pub fn capture_thumbnail_160x120_png(&self) -> io::Result<Vec<u8>> {
        let rgb = self.capture_thumbnail_160x120_rgb();
        encode_rgb_to_png(&rgb, 160, 120)
    }

    /// 生成 160×120 缩略图供 `KIZUNAR.SAV` 进度槽内置的 24bpp DIB（40B BITMAPINFOHEADER + 57,600B Bottom-Up BGR）
    pub fn capture_thumbnail_160x120_dib(&self) -> Vec<u8> {
        let rgb = self.capture_thumbnail_160x120_rgb();
        let mut dib = Vec::with_capacity(0xE128);
        // 40B BITMAPINFOHEADER
        dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
        dib.extend_from_slice(&160i32.to_le_bytes()); // biWidth
        dib.extend_from_slice(&120i32.to_le_bytes()); // biHeight (positive = Bottom-Up)
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        dib.extend_from_slice(&24u16.to_le_bytes()); // biBitCount
        dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression (BI_RGB)
        dib.extend_from_slice(&(160u32 * 120 * 3).to_le_bytes()); // biSizeImage
        dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
        dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
        // Bottom-Up BGR (160*3=480 为 4 字节对齐，无额外行填充)
        for y in (0..120usize).rev() {
            let row = y * 160 * 3;
            for x in 0..160usize {
                let s = row + x * 3;
                dib.push(rgb[s + 2]); // B
                dib.push(rgb[s + 1]); // G
                dib.push(rgb[s]); // R
            }
        }
        debug_assert_eq!(dib.len(), 0xE128);
        dib
    }

    /// Rust CPU 插帧渲染器：为 `MosaicBlocks`/`GridShutter`/`WaveInterlace` 生成进度 `t ∈ [0.0, 1.0]` 的 640×480 RGBA8 过渡帧
    pub fn render_cpu_transition_frame(
        from_rgba: &[u8],
        to_rgba: &[u8],
        kind: TransitionKind,
        progress: f32,
    ) -> Vec<u8> {
        let t = progress.clamp(0.0, 1.0);
        let len = (STAGE_WIDTH * STAGE_HEIGHT * 4) as usize;
        if from_rgba.len() < len || to_rgba.len() < len {
            return to_rgba.to_vec();
        }
        let mut out = from_rgba[..len].to_vec();
        let w = STAGE_WIDTH as usize;
        let h = STAGE_HEIGHT as usize;

        match kind {
            TransitionKind::MosaicBlocks {
                reverse,
                step_x,
                step_y,
            } => {
                let bx = (step_x.unsigned_abs() as usize * 8).clamp(8, 64);
                let by = (step_y.unsigned_abs() as usize * 8).clamp(8, 64);
                let cols = (w + bx - 1) / bx;
                let rows = (h + by - 1) / by;
                for cy in 0..rows {
                    for cx in 0..cols {
                        let norm = (cx + cy) as f32 / (cols + rows).max(1) as f32;
                        let thresh = if reverse { 1.0 - norm } else { norm };
                        if t >= thresh {
                            for py in (cy * by)..((cy + 1) * by).min(h) {
                                let row_off = py * w * 4;
                                let x0 = cx * bx;
                                let x1 = ((cx + 1) * bx).min(w);
                                out[row_off + x0 * 4..row_off + x1 * 4]
                                    .copy_from_slice(&to_rgba[row_off + x0 * 4..row_off + x1 * 4]);
                            }
                        }
                    }
                }
            }
            TransitionKind::GridShutter {
                reverse,
                step_x,
                step_y,
            } => {
                let period = ((step_x.unsigned_abs() + step_y.unsigned_abs()) as usize * 4)
                    .clamp(8, 48);
                let cut = (t * period as f32) as usize;
                for y in 0..h {
                    let row_off = y * w * 4;
                    let phase = if reverse {
                        (period - 1) - (y % period)
                    } else {
                        y % period
                    };
                    if phase <= cut {
                        out[row_off..row_off + w * 4]
                            .copy_from_slice(&to_rgba[row_off..row_off + w * 4]);
                    }
                }
            }
            TransitionKind::WaveInterlace { reverse, param1, .. } => {
                let band = (param1.unsigned_abs() as usize).clamp(4, 64);
                let alpha = (t * 255.0) as u32;
                let inv = 255 - alpha;
                for y in 0..h {
                    let wave = ((y as f32 / band as f32) * std::f32::consts::TAU).sin();
                    let shift = ((1.0 - t) * wave * 24.0 * if reverse { -1.0 } else { 1.0 }) as i32;
                    let row_off = y * w * 4;
                    for x in 0..w {
                        let sx = (x as i32 + shift).clamp(0, (w - 1) as i32) as usize;
                        let d = row_off + x * 4;
                        let s = row_off + sx * 4;
                        out[d] =
                            ((to_rgba[s] as u32 * alpha + from_rgba[d] as u32 * inv) / 255) as u8;
                        out[d + 1] = ((to_rgba[s + 1] as u32 * alpha
                            + from_rgba[d + 1] as u32 * inv)
                            / 255) as u8;
                        out[d + 2] = ((to_rgba[s + 2] as u32 * alpha
                            + from_rgba[d + 2] as u32 * inv)
                            / 255) as u8;
                        out[d + 3] = 255;
                    }
                }
            }
            _ => {
                let alpha = (t * 255.0) as u32;
                let inv = 255 - alpha;
                for i in (0..len).step_by(4) {
                    out[i] =
                        ((to_rgba[i] as u32 * alpha + from_rgba[i] as u32 * inv) / 255) as u8;
                    out[i + 1] = ((to_rgba[i + 1] as u32 * alpha + from_rgba[i + 1] as u32 * inv)
                        / 255) as u8;
                    out[i + 2] = ((to_rgba[i + 2] as u32 * alpha + from_rgba[i + 2] as u32 * inv)
                        / 255) as u8;
                    out[i + 3] = 255;
                }
            }
        }
        out
    }

    /// 找出所有当前加载了受语言覆写影响的 UI 图像之 Surface 槽位列表（供双语热切立即重绘）
    pub fn surfaces_loaded_with_any<F>(&self, mut pred: F) -> Vec<(usize, String)>
    where
        F: FnMut(&str) -> bool,
    {
        let mut res = Vec::new();
        for (id, slot) in self.slots.iter().enumerate() {
            if let Some(s) = slot {
                if let Some(ref name) = s.last_loaded_image {
                    if pred(name) {
                        res.push((id, name.clone()));
                    }
                }
            }
        }
        res
    }
}

/// 纯 Rust PNG 编码器（RGB24 -> PNG 字节流）
pub fn encode_rgb_to_png(rgb: &[u8], width: u32, height: u32) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        writer
            .write_image_data(rgb)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
    }
    Ok(out)
}

/// 将原版 `KIZUNAR.SAV` 内嵌 160×120 24bpp DIB 缩略图实时转为 PNG 字节流（兼容直接导入 PC 原版存档）
pub fn decode_dib_160x120_to_png(dib: &[u8]) -> io::Result<Vec<u8>> {
    if dib.len() < 40 + 160 * 120 * 3 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "内嵌 DIB 缩略图长度不足",
        ));
    }
    let bi_sz = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]);
    let bi_w = i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]);
    let bi_h = i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]);
    if bi_sz != 40 || bi_w != 160 || bi_h.abs() != 120 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("非 160x120 DIB 缩略图头: sz={bi_sz}, w={bi_w}, h={bi_h}"),
        ));
    }
    let bottom_up = bi_h > 0;
    let src = &dib[40..40 + 160 * 120 * 3];
    let mut rgb = vec![0u8; 160 * 120 * 3];
    for y in 0..120usize {
        let src_y = if bottom_up { 119 - y } else { y };
        for x in 0..160usize {
            let si = (src_y * 160 + x) * 3;
            let di = (y * 160 + x) * 3;
            // BGR -> RGB
            rgb[di] = src[si + 2];
            rgb[di + 1] = src[si + 1];
            rgb[di + 2] = src[si];
        }
    }
    encode_rgb_to_png(&rgb, 160, 120)
}
