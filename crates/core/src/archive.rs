//! SM2MPX10 封包零拷贝解析器与双命名空间 VFS
//!
//! 严格遵守架构红线：
//! 1. 严禁物理合并 `GGD` 与 `GGD2`（`TSA01..06` 同名异图冲突），保留独立命名空间受 `Op 0xF0` 动态切换。
//! 2. 图像寻址严格遵循优先级：
//!    `语言覆写层 (patch/lang_zh 或 patch/lang_jp 或原盘 ggd_sc) -> 当前活跃图包命名空间 (GGD 或 GGD2) -> 另一图包/公共无修回退`
//!    注意：当 `GGD2` 活跃且语言覆写层不包含 `TSA01..06` 时，精准命中 `GGD2` 幼年立绘而绝不串台！
//! 3. 全部索引键名统一 ASCII 小写，兼容 iOS APFS 大小写敏感文件系统。

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use memmap2::Mmap;

use crate::i18n::Language;

/// SM2MPX10 封包魔数
pub const SM2_MAGIC: &[u8; 8] = b"SM2MPX10";

/// 封包内单个条目元信息
#[derive(Debug, Clone)]
pub struct ArchiveEntry {
    /// 原始文件名（去尾 NUL）
    pub raw_name: String,
    /// 小写归一化文件名（含扩展名）
    pub name_lower: String,
    /// 小写主文件名（不含扩展名，用于无扩展名脚本调用与 stem 覆写匹配）
    pub stem_lower: String,
    /// 文件内数据起点偏移
    pub offset: usize,
    /// 文件数据字节长度
    pub size: usize,
}

/// 单个 SM2MPX10 零拷贝内存映射封包
pub struct Sm2Archive {
    path: PathBuf,
    pack_name: String,
    mmap: Mmap,
    entries: Vec<ArchiveEntry>,
    by_name: HashMap<String, usize>,
    by_stem: HashMap<String, usize>,
}

impl Sm2Archive {
    /// 以只读 memmap2 方式打开并解析 SM2MPX10 封包
    pub fn open<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let path_buf = path.as_ref().to_path_buf();
        let file = File::open(&path_buf)?;
        // SAFETY: 原盘与 BYOA 封包严格只读，运行期不被并发截断修改
        let mmap = unsafe { Mmap::map(&file)? };
        if mmap.len() < 32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("SM2MPX10 文件头不足 32 字节: {}", path_buf.display()),
            ));
        }
        if &mmap[0..8] != SM2_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("非 SM2MPX10 魔数: {}", path_buf.display()),
            ));
        }

        let count = u32::from_le_bytes([mmap[8], mmap[9], mmap[10], mmap[11]]) as usize;
        let _data_start = u32::from_le_bytes([mmap[12], mmap[13], mmap[14], mmap[15]]) as usize;
        let pack_name = parse_fixed_ascii(&mmap[16..28]);
        let toc_off = u32::from_le_bytes([mmap[28], mmap[29], mmap[30], mmap[31]]) as usize;

        let toc_end = toc_off
            .checked_add(count.checked_mul(20).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "SM2MPX10 索引表溢出")
            })?)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "SM2MPX10 索引偏移溢出"))?;

        if toc_end > mmap.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "SM2MPX10 索引越界: toc_end={} > len={}",
                    toc_end,
                    mmap.len()
                ),
            ));
        }

        let mut entries = Vec::with_capacity(count);
        let mut by_name = HashMap::with_capacity(count);
        let mut by_stem = HashMap::with_capacity(count);

        for i in 0..count {
            let rec = &mmap[toc_off + i * 20..toc_off + (i + 1) * 20];
            let raw_name = parse_fixed_ascii(&rec[0..12]);
            let offset = u32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
            let size = u32::from_le_bytes([rec[16], rec[17], rec[18], rec[19]]) as usize;
            let end = offset.checked_add(size).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "SM2MPX10 条目偏移溢出")
            })?;
            if end > mmap.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "SM2MPX10 条目 {} 越界: {}+{} > {}",
                        raw_name,
                        offset,
                        size,
                        mmap.len()
                    ),
                ));
            }
            let name_lower = raw_name.to_ascii_lowercase();
            let stem_lower = extract_stem_lower(&name_lower);
            let idx = entries.len();
            by_name.insert(name_lower.clone(), idx);
            // 优先保留首次出现的 stem（原版封包按序查找行为）
            by_stem.entry(stem_lower.clone()).or_insert(idx);
            entries.push(ArchiveEntry {
                raw_name,
                name_lower,
                stem_lower,
                offset,
                size,
            });
        }

        Ok(Self {
            path: path_buf,
            pack_name,
            mmap,
            entries,
            by_name,
            by_stem,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn pack_name(&self) -> &str {
        &self.pack_name
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[ArchiveEntry] {
        &self.entries
    }

    /// 按精确文件名（大小写无关）零拷贝读取切片
    pub fn get_exact(&self, name: &str) -> Option<&[u8]> {
        let key = name.trim().to_ascii_lowercase();
        let &idx = self.by_name.get(&key)?;
        let e = &self.entries[idx];
        Some(&self.mmap[e.offset..e.offset + e.size])
    }

    /// 按文件名或无扩展名 stem（大小写无关）零拷贝读取切片
    /// 优先级严格对齐原版引擎：精确名 -> .ggd -> .gg2 -> .gg0 -> 同 stem 回退
    /// （彻底避免 GGD 内 TITLE.GG0 与 TITLE.GGD 等同 stem 多扩展名文件撞车）
    pub fn get_flexible(&self, name: &str) -> Option<(&ArchiveEntry, &[u8])> {
        let key = name.trim().to_ascii_lowercase();
        if let Some(&idx) = self.by_name.get(&key) {
            let e = &self.entries[idx];
            return Some((e, &self.mmap[e.offset..e.offset + e.size]));
        }
        let stem = extract_stem_lower(&key);
        for ext in [".ggd", ".gg2", ".gg0", ".ogg", ".bin", ".isf"] {
            let cand = format!("{stem}{ext}");
            if let Some(&idx) = self.by_name.get(&cand) {
                let e = &self.entries[idx];
                return Some((e, &self.mmap[e.offset..e.offset + e.size]));
            }
        }
        let &idx = self.by_stem.get(&stem)?;
        let e = &self.entries[idx];
        Some((e, &self.mmap[e.offset..e.offset + e.size]))
    }

    /// 按 stem 精确读取（大小写无关）
    pub fn get_by_stem(&self, stem: &str) -> Option<(&ArchiveEntry, &[u8])> {
        let key = extract_stem_lower(&stem.trim().to_ascii_lowercase());
        let &idx = self.by_stem.get(&key)?;
        let e = &self.entries[idx];
        Some((e, &self.mmap[e.offset..e.offset + e.size]))
    }
}

/// 活跃图像封包命名空间（受 `Op 0xF0` 槽 1 驱动）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GgdNamespace {
    Ggd,
    Ggd2,
}

/// 活跃语音封包命名空间（受 `Op 0xF0` 槽 4 驱动）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VoiceNamespace {
    Voice1,
    Voice2,
}

/// 图像查找命中来源（用于缓存键隔离与诊断审计）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageSource {
    LangZhOverride,
    LangJpOverride,
    Ggd,
    Ggd2,
}

/// 图像解析结果
pub struct ResolvedImage<'a> {
    pub source: ImageSource,
    pub canonical_key: String,
    pub bytes: Cow<'a, [u8]>,
}

/// 独立多命名空间虚拟文件系统
///
/// 支持两种目录布局自动探测：
/// 1. BYOA 布局：`<root>/Archive/{ISF,GGD,GGD2,DATA,WMSC,SE,VOICE1,VOICE2}` + `<root>/patch/{lang_zh,lang_jp,i18n_zh.idx}`
/// 2. 原盘只读直连布局：`<root>/{ISF,GGD,GGD2,DATA,WMSC,SE,VOICE1,VOICE2}` + `<root>/ggd_sc/`
pub struct Vfs {
    root: PathBuf,
    isf: Sm2Archive,
    ggd: Sm2Archive,
    ggd2: Option<Sm2Archive>,
    data: Option<Sm2Archive>,
    wmsc: Option<Sm2Archive>,
    se: Option<Sm2Archive>,
    voice1: Option<Sm2Archive>,
    voice2: Option<Sm2Archive>,
    /// 中文语言覆写层：stem_lower -> 文件路径
    lang_zh_overrides: HashMap<String, PathBuf>,
    /// 日文语言覆写层：stem_lower -> 文件路径
    lang_jp_overrides: HashMap<String, PathBuf>,
    /// 当前活跃图像命名空间（默认 GGD，由 Op 0xF0 slot=1 切换）
    active_ggd: GgdNamespace,
    /// 当前活跃语音命名空间（默认 VOICE1，由 Op 0xF0 slot=4 切换）
    active_voice: VoiceNamespace,
    /// 当前活跃语言（影响语言覆写层路由）
    language: Language,
    /// i18n_zh.idx 路径（若存在）
    i18n_idx_path: Option<PathBuf>,
    /// 影片文件内存缓存（挂载时一次性建立，键为小写 stem，兼容 APFS 大小写且杜绝播片扫盘）
    movie_files: HashMap<String, PathBuf>,
}

impl Vfs {
    /// 打开 BYOA 根目录或原盘根目录（全链路大小写无关探测，兼容 iOS APFS 大小写敏感文件系统）
    pub fn open<P: AsRef<Path>>(root: P) -> io::Result<Self> {
        let root_buf = root.as_ref().to_path_buf();
        let archive_dir = match find_dir_case_insensitive(&root_buf, "Archive") {
            Some(cand) if find_case_insensitive(&cand, "ISF").is_ok() => cand,
            _ => root_buf.clone(),
        };

        let isf = Sm2Archive::open(find_case_insensitive(&archive_dir, "ISF")?)?;
        let ggd = Sm2Archive::open(find_case_insensitive(&archive_dir, "GGD")?)?;
        let ggd2 = open_optional_archive(&archive_dir, "GGD2")?;
        let data = open_optional_archive(&archive_dir, "DATA")?;
        let wmsc = open_optional_archive(&archive_dir, "WMSC")?;
        let se = open_optional_archive(&archive_dir, "SE")?;
        let voice1 = open_optional_archive(&archive_dir, "VOICE1")?;
        let voice2 = open_optional_archive(&archive_dir, "VOICE2")?;

        let mut lang_zh_overrides = HashMap::new();
        let mut lang_jp_overrides = HashMap::new();

        // 优先加载 BYOA patch/lang_zh & patch/lang_jp（大小写无关）；若无则兼容原盘只读目录的 ggd_sc/
        let patch_dir = find_dir_case_insensitive(&root_buf, "patch");
        let patch_zh = patch_dir
            .as_deref()
            .and_then(|p| find_dir_case_insensitive(p, "lang_zh"));
        let patch_jp = patch_dir
            .as_deref()
            .and_then(|p| find_dir_case_insensitive(p, "lang_jp"));

        if let Some(dir) = patch_zh {
            scan_override_dir(&dir, &mut lang_zh_overrides)?;
        } else if let Some(raw_sc) = find_dir_case_insensitive(&root_buf, "ggd_sc") {
            scan_override_dir(&raw_sc, &mut lang_zh_overrides)?;
        }
        if let Some(dir) = patch_jp {
            scan_override_dir(&dir, &mut lang_jp_overrides)?;
        }

        let i18n_idx_path = patch_dir
            .as_deref()
            .and_then(|p| find_case_insensitive(p, "i18n_zh.idx").ok());

        let mut movie_files = HashMap::new();
        // 先扫描根目录 .ogv，再扫描 movie/ 目录（movie/ 优先级更高）
        scan_movie_dir(&root_buf, &mut movie_files);
        if let Some(movie_dir) = find_dir_case_insensitive(&root_buf, "movie") {
            scan_movie_dir(&movie_dir, &mut movie_files);
        }

        Ok(Self {
            root: root_buf,
            isf,
            ggd,
            ggd2,
            data,
            wmsc,
            se,
            voice1,
            voice2,
            lang_zh_overrides,
            lang_jp_overrides,
            active_ggd: GgdNamespace::Ggd,
            active_voice: VoiceNamespace::Voice1,
            language: Language::Zh,
            i18n_idx_path,
            movie_files,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn i18n_idx_path(&self) -> Option<&Path> {
        self.i18n_idx_path.as_deref()
    }

    pub fn isf_archive(&self) -> &Sm2Archive {
        &self.isf
    }

    pub fn ggd_archive(&self) -> &Sm2Archive {
        &self.ggd
    }

    pub fn ggd2_archive(&self) -> Option<&Sm2Archive> {
        self.ggd2.as_ref()
    }

    pub fn data_archive(&self) -> Option<&Sm2Archive> {
        self.data.as_ref()
    }

    pub fn active_ggd(&self) -> GgdNamespace {
        self.active_ggd
    }

    pub fn active_voice(&self) -> VoiceNamespace {
        self.active_voice
    }

    pub fn language(&self) -> Language {
        self.language
    }

    /// 设置当前语言（供实时热切调用）
    pub fn set_language(&mut self, lang: Language) {
        self.language = lang;
    }

    /// 响应 `Op 0xF0 SwitchArchive(slot, name)` 切换活跃封包命名空间
    /// slot: 0=ISF, 1=GGD/GGD2, 2=SE, 3=MID, 4=VOICE1/VOICE2, 5=WMSC
    pub fn switch_archive(&mut self, slot: u8, name: &str) {
        let up = name.trim().to_ascii_uppercase();
        match slot {
            1 => {
                if up == "GGD2" {
                    self.active_ggd = GgdNamespace::Ggd2;
                } else {
                    self.active_ggd = GgdNamespace::Ggd;
                }
            }
            4 => {
                if up == "VOICE2" {
                    self.active_voice = VoiceNamespace::Voice2;
                } else {
                    self.active_voice = VoiceNamespace::Voice1;
                }
            }
            _ => {}
        }
    }

    /// 读取 ISF 脚本原始字节（支持传 "START" 或 "START.ISF"）
    pub fn read_isf(&self, name: &str) -> Option<&[u8]> {
        let key = name.trim().to_ascii_lowercase();
        if let Some(b) = self.isf.get_exact(&key) {
            return Some(b);
        }
        let with_ext = if key.ends_with(".isf") {
            key
        } else {
            format!("{}.isf", key)
        };
        self.isf.get_exact(&with_ext)
    }

    /// 判断给定图像 stem 是否位于语言覆写层（用于语言热切时精准定向失效缓存）
    pub fn is_lang_overridden_stem(&self, stem: &str) -> bool {
        let key = extract_stem_lower(&stem.trim().to_ascii_lowercase());
        self.lang_zh_overrides.contains_key(&key) || self.lang_jp_overrides.contains_key(&key)
    }

    /// 按架构红线优先级读取图像字节：
    /// 1. 语言覆写层（`patch/lang_zh` 或 `patch/lang_jp`，按 stem 匹配）
    /// 2. 当前活跃图包命名空间（`GGD` 或 `GGD2`）
    /// 3. 另一图包/公共无修回退
    pub fn resolve_image(&self, filename: &str) -> Option<ResolvedImage<'_>> {
        let trimmed = filename.trim();
        if trimmed.is_empty() {
            return None;
        }
        let lower = trimmed.to_ascii_lowercase();
        let stem = extract_stem_lower(&lower);

        // 1. 语言覆写层（按当前语言查对应覆写映射）
        let (override_map, override_src) = match self.language {
            Language::Zh => (&self.lang_zh_overrides, ImageSource::LangZhOverride),
            Language::Jp => (&self.lang_jp_overrides, ImageSource::LangJpOverride),
        };
        if let Some(path) = override_map.get(&stem) {
            if let Ok(bytes) = fs::read(path) {
                let tag = match override_src {
                    ImageSource::LangZhOverride => "zh",
                    ImageSource::LangJpOverride => "jp",
                    _ => "ov",
                };
                return Some(ResolvedImage {
                    source: override_src,
                    canonical_key: format!("{}:{}", tag, stem),
                    bytes: Cow::Owned(bytes),
                });
            }
        }

        // 2. 当前活跃图包命名空间
        match self.active_ggd {
            GgdNamespace::Ggd => {
                if let Some((e, bytes)) = self.ggd.get_flexible(&lower) {
                    return Some(ResolvedImage {
                        source: ImageSource::Ggd,
                        canonical_key: format!("ggd:{}", e.name_lower),
                        bytes: Cow::Borrowed(bytes),
                    });
                }
                // 3. 另一图包回退
                if let Some(ref g2) = self.ggd2 {
                    if let Some((e, bytes)) = g2.get_flexible(&lower) {
                        return Some(ResolvedImage {
                            source: ImageSource::Ggd2,
                            canonical_key: format!("ggd2:{}", e.name_lower),
                            bytes: Cow::Borrowed(bytes),
                        });
                    }
                }
            }
            GgdNamespace::Ggd2 => {
                if let Some(ref g2) = self.ggd2 {
                    if let Some((e, bytes)) = g2.get_flexible(&lower) {
                        return Some(ResolvedImage {
                            source: ImageSource::Ggd2,
                            canonical_key: format!("ggd2:{}", e.name_lower),
                            bytes: Cow::Borrowed(bytes),
                        });
                    }
                }
                // 3. 公共无修回退到 GGD
                if let Some((e, bytes)) = self.ggd.get_flexible(&lower) {
                    return Some(ResolvedImage {
                        source: ImageSource::Ggd,
                        canonical_key: format!("ggd:{}", e.name_lower),
                        bytes: Cow::Borrowed(bytes),
                    });
                }
            }
        }
        None
    }

    /// 读取 DATA 封包条目（如 EFF01..17.BIN / SEF01..05.BIN / KA_*.ANI / KA_CUR.CUR）
    pub fn read_data(&self, name: &str) -> Option<&[u8]> {
        self.data.as_ref()?.get_flexible(name).map(|(_, b)| b)
    }

    /// 读取 WMSC 封包 BGM 字节（自动将脚本中的 ".wav" stem 映射至 ".ogg"）
    pub fn read_bgm(&self, name: &str) -> Option<&[u8]> {
        self.wmsc.as_ref()?.get_flexible(name).map(|(_, b)| b)
    }

    /// 读取 SE 封包音效字节
    pub fn read_se(&self, name: &str) -> Option<&[u8]> {
        self.se.as_ref()?.get_flexible(name).map(|(_, b)| b)
    }

    /// 按当前活跃语音命名空间（VOICE1/VOICE2）读取语音字节，未命中时自动回退另一语音包
    pub fn read_voice(&self, name: &str) -> Option<&[u8]> {
        let (primary, fallback) = match self.active_voice {
            VoiceNamespace::Voice1 => (self.voice1.as_ref(), self.voice2.as_ref()),
            VoiceNamespace::Voice2 => (self.voice2.as_ref(), self.voice1.as_ref()),
        };
        if let Some(p) = primary {
            if let Some((_, b)) = p.get_flexible(name) {
                return Some(b);
            }
        }
        if let Some(f) = fallback {
            if let Some((_, b)) = f.get_flexible(name) {
                return Some(b);
            }
        }
        None
    }

    /// 解析影片路径（直接命中挂载期内存索引，大小写无关且零扫盘开销）
    pub fn resolve_movie_path(&self, raw_name: &str) -> Option<PathBuf> {
        let normalized = raw_name.trim().replace('\\', "/").to_ascii_lowercase();
        let stem = extract_stem_lower(&normalized);
        self.movie_files.get(&stem).cloned()
    }

    pub fn lang_zh_override_count(&self) -> usize {
        self.lang_zh_overrides.len()
    }

    pub fn lang_jp_override_count(&self) -> usize {
        self.lang_jp_overrides.len()
    }
}

fn parse_fixed_ascii(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

pub fn extract_stem_lower(lower_name: &str) -> String {
    let base = lower_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(lower_name);
    match base.rfind('.') {
        Some(dot) if dot > 0 => base[..dot].to_string(),
        _ => base.to_string(),
    }
}

pub fn find_dir_case_insensitive(dir: &Path, target: &str) -> Option<PathBuf> {
    let direct = dir.join(target);
    if direct.is_dir() {
        return Some(direct);
    }
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    if name.eq_ignore_ascii_case(target) {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

pub fn find_case_insensitive(dir: &Path, target: &str) -> io::Result<PathBuf> {
    let direct = dir.join(target);
    if direct.is_file() {
        return Ok(direct);
    }
    let target_lower = target.to_ascii_lowercase();
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    if name.to_ascii_lowercase() == target_lower {
                        return Ok(p);
                    }
                }
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("找不到封包 {} 于 {}", target, dir.display()),
    ))
}

fn open_optional_archive(dir: &Path, target: &str) -> io::Result<Option<Sm2Archive>> {
    match find_case_insensitive(dir, target) {
        Ok(p) => Ok(Some(Sm2Archive::open(p)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn scan_override_dir(dir: &Path, out: &mut HashMap<String, PathBuf>) -> io::Result<()> {
    for ent in fs::read_dir(dir)? {
        let ent = ent?;
        let p = ent.path();
        if p.is_file() {
            if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
                let stem = extract_stem_lower(&fname.to_ascii_lowercase());
                out.insert(stem, p);
            }
        }
    }
    Ok(())
}

fn scan_movie_dir(dir: &Path, out: &mut HashMap<String, PathBuf>) {
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() {
                if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
                    let lower = fname.to_ascii_lowercase();
                    if lower.ends_with(".ogv") {
                        let stem = extract_stem_lower(&lower);
                        out.insert(stem, p);
                    }
                }
            }
        }
    }
}
