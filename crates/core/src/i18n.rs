//! 离线预解密只读扁平译文索引 (`KZTX0001`) 与双语实时热切模块
//!
//! 索引二进制格式：
//! - `0..8`: Magic `"KZTX0001"`
//! - `8..12`: `u32 entry_count` (LE)
//! - `12..16`: `u32 reserved` (0)
//! - `16..16+entry_count*20`: 有序索引表（按 `u64 fnv1a_hash` 升序排列），每项 20B：
//!   `(u64 fnv1a_hash, u32 key_off, u16 key_len, u32 val_off, u16 val_len)`
//!   其中 `key_off` 与 `val_off` 为相对字符串池起点的字节偏移
//! - 后续：UTF-8 字符串池

use std::fs::File;
use std::io;
use std::path::Path;

use memmap2::Mmap;
use serde::{Deserialize, Serialize};

/// 扁平译文索引魔数
pub const KZTX_MAGIC: &[u8; 8] = b"KZTX0001";
/// FNV-1a 64-bit 偏移基数
pub const FNV1A_64_OFFSET: u64 = 0xcbf29ce484222325;
/// FNV-1a 64-bit 质数
pub const FNV1A_64_PRIME: u64 = 0x00000100000001b3;

/// 支持的双语模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Language {
    Zh,
    Jp,
}

impl Default for Language {
    fn default() -> Self {
        Language::Zh
    }
}

/// 标准 FNV-1a 64-bit 哈希（UTF-8 原始字节）
#[inline]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h = FNV1A_64_OFFSET;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV1A_64_PRIME);
    }
    h
}

/// 还原 `kzn_sc.dll` TextOutA Hook：`★(U+2605)` 替换为 `♪(U+266A)`
pub fn normalize_glyph_symbols(text: &str) -> String {
    if text.contains('\u{2605}') {
        text.replace('\u{2605}', "\u{266A}")
    } else {
        text.to_string()
    }
}

/// 构造 `isf_sc.bin` / `i18n_zh.idx` 的上下文键：`<utf8>//<lowercase_hex(32_trailing_bytes)>`
pub fn make_context_key(jp_utf8: &str, trailing_bytes: &[u8]) -> String {
    let take_len = trailing_bytes.len().min(32);
    let mut out = String::with_capacity(jp_utf8.len() + 2 + take_len * 2);
    out.push_str(jp_utf8);
    out.push_str("//");
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in &trailing_bytes[..take_len] {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

enum BackingStore {
    Mmap(Mmap),
    Owned(Vec<u8>),
}

impl BackingStore {
    fn as_slice(&self) -> &[u8] {
        match self {
            BackingStore::Mmap(m) => m,
            BackingStore::Owned(v) => v,
        }
    }
}

/// 只读扁平译文索引（零启动解析开销，二分查表 + 精确键字节比对 0 碰撞）
pub struct I18nIndex {
    store: BackingStore,
    entry_count: usize,
    pool_offset: usize,
}

impl I18nIndex {
    /// 从磁盘文件以 memmap2 只读加载 `i18n_zh.idx`
    pub fn open<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let file = File::open(path.as_ref())?;
        let mmap = unsafe { Mmap::map(&file)? };
        Self::from_store(BackingStore::Mmap(mmap))
    }

    /// 从内存字节加载（主要用于单元测试与内存构建验证）
    pub fn from_bytes(bytes: Vec<u8>) -> io::Result<Self> {
        Self::from_store(BackingStore::Owned(bytes))
    }

    /// 将 `(key, val)` 列表构建为标准 `KZTX0001` 字节流（供单测与工具共享格式）
    pub fn build_bytes(pairs: &[(&str, &str)]) -> Vec<u8> {
        let mut records: Vec<(u64, &str, &str)> = pairs
            .iter()
            .map(|&(k, v)| (fnv1a_64(k.as_bytes()), k, v))
            .collect();
        records.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));

        let entry_count = records.len();
        let mut pool = Vec::new();
        let mut index = Vec::with_capacity(entry_count * 20);
        for (h, k, v) in records {
            let kb = k.as_bytes();
            let vb = v.as_bytes();
            let k_off = pool.len() as u32;
            pool.extend_from_slice(kb);
            let v_off = pool.len() as u32;
            pool.extend_from_slice(vb);

            index.extend_from_slice(&h.to_le_bytes());
            index.extend_from_slice(&k_off.to_le_bytes());
            index.extend_from_slice(&(kb.len() as u16).to_le_bytes());
            index.extend_from_slice(&v_off.to_le_bytes());
            index.extend_from_slice(&(vb.len() as u16).to_le_bytes());
        }

        let mut out = Vec::with_capacity(16 + index.len() + pool.len());
        out.extend_from_slice(KZTX_MAGIC);
        out.extend_from_slice(&(entry_count as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&index);
        out.extend_from_slice(&pool);
        out
    }

    fn from_store(store: BackingStore) -> io::Result<Self> {
        let data = store.as_slice();
        if data.len() < 16 || &data[0..8] != KZTX_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "无效的 KZTX0001 译文索引文件头",
            ));
        }
        let entry_count = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
        let pool_offset = 16usize
            .checked_add(entry_count.checked_mul(20).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "KZTX 索引表长度溢出")
            })?)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "KZTX 字符串池偏移溢出"))?;
        if pool_offset > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "KZTX 索引表超出文件长度",
            ));
        }
        Ok(Self {
            store,
            entry_count,
            pool_offset,
        })
    }

    pub fn len(&self) -> usize {
        self.entry_count
    }

    pub fn is_empty(&self) -> bool {
        self.entry_count == 0
    }

    #[inline]
    fn read_entry(&self, idx: usize) -> (u64, usize, usize, usize, usize) {
        let data = self.store.as_slice();
        let off = 16 + idx * 20;
        let hash = u64::from_le_bytes([
            data[off],
            data[off + 1],
            data[off + 2],
            data[off + 3],
            data[off + 4],
            data[off + 5],
            data[off + 6],
            data[off + 7],
        ]);
        let key_off =
            u32::from_le_bytes([data[off + 8], data[off + 9], data[off + 10], data[off + 11]])
                as usize;
        let key_len = u16::from_le_bytes([data[off + 12], data[off + 13]]) as usize;
        let val_off = u32::from_le_bytes([
            data[off + 14],
            data[off + 15],
            data[off + 16],
            data[off + 17],
        ]) as usize;
        let val_len = u16::from_le_bytes([data[off + 18], data[off + 19]]) as usize;
        (hash, key_off, key_len, val_off, val_len)
    }

    /// 精确键查询：先对 FNV-1a 64 哈希做 lower_bound 二分，再线性比对所有同哈希桶的精确键字节（0 碰撞）
    pub fn lookup_exact(&self, key: &str) -> Option<&str> {
        if self.entry_count == 0 {
            return None;
        }
        let target_bytes = key.as_bytes();
        let target_hash = fnv1a_64(target_bytes);

        let mut lo = 0usize;
        let mut hi = self.entry_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let (h, _, _, _, _) = self.read_entry(mid);
            if h < target_hash {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }

        let data = self.store.as_slice();
        let mut idx = lo;
        while idx < self.entry_count {
            let (h, k_off, k_len, v_off, v_len) = self.read_entry(idx);
            if h != target_hash {
                break;
            }
            let ks = self.pool_offset.saturating_add(k_off);
            let ke = ks.saturating_add(k_len);
            if ke <= data.len() && &data[ks..ke] == target_bytes {
                let vs = self.pool_offset.saturating_add(v_off);
                let ve = vs.saturating_add(v_len);
                if ve <= data.len() {
                    return std::str::from_utf8(&data[vs..ve]).ok();
                }
            }
            idx += 1;
        }
        None
    }

    /// 翻译正文：优先查上下文键 `utf8//hex32`，未命中回退纯 `utf8` 键；日文模式直接返回原文
    pub fn translate_with_context<'a>(
        &'a self,
        lang: Language,
        jp_utf8: &'a str,
        trailing_bytes: Option<&[u8]>,
    ) -> String {
        if lang == Language::Jp {
            return normalize_glyph_symbols(jp_utf8);
        }
        if let Some(trail) = trailing_bytes {
            let ctx_key = make_context_key(jp_utf8, trail);
            if let Some(zh) = self.lookup_exact(&ctx_key) {
                return normalize_glyph_symbols(zh);
            }
        }
        if let Some(zh) = self.lookup_exact(jp_utf8) {
            return normalize_glyph_symbols(zh);
        }
        normalize_glyph_symbols(jp_utf8)
    }

    /// 翻译普通字符串（选项、角色名、存档标题、动态配置页标题等）
    pub fn translate_plain(&self, lang: Language, jp_utf8: &str) -> String {
        self.translate_with_context(lang, jp_utf8, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_kztx_build_and_lookup() {
        let bytes = I18nIndex::build_bytes(&[
            ("春花", "春花"),
            ("木村一郎だ//0000", "我是木村一郎"),
            ("★テスト", "★测试"),
        ]);
        let idx = I18nIndex::from_bytes(bytes).unwrap();
        assert_eq!(idx.len(), 3);
        assert_eq!(
            idx.translate_with_context(Language::Zh, "木村一郎だ", Some(&[0x00, 0x00])),
            "我是木村一郎"
        );
        assert_eq!(
            idx.translate_with_context(Language::Jp, "木村一郎だ", Some(&[0x00, 0x00])),
            "木村一郎だ"
        );
        // ★ 必须自动转换为 ♪
        assert_eq!(idx.translate_plain(Language::Zh, "★テスト"), "♪测试");
    }
}
