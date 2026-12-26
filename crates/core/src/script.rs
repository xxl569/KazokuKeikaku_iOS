//! ISF 字节码解析器与确定性状态机 VM（100% 覆盖全盘 41 脚本 551,127 条指令、93 种在用 OpCode）
//!
//! 严格遵循单向数据流（No Double State）：
//! - VM 持有全部业务真相源（脚本/标签双栈、542 i32 变量、1025 Flag、30001 已读位、14 槽离屏 Surface、
//!   64 热区三态、分支选项、文本排版引擎、动态设置页、双命名空间 VFS、双语索引）。
//! - 通过 `VmEvent` 队列向 Godot 桥接层推送增量变化，绝不在 GDScript 侧维护双份业务状态。

use crate::archive::{GgdNamespace, Vfs};
use crate::gfx::{
    classify_op57_transition, decode_ggd_any, decode_mask_bmp_r8, BlitMode, MaskR8, RgbaImage,
    SurfaceManager, TransitionCommand, TransitionKind,
};
use crate::i18n::{I18nIndex, Language};
use crate::isf_crypto::decrypt_isf;
use crate::layout::{decode_sjis, LayoutLine, TextLayoutEngine, TextRgb};
use crate::lru::ByteLruCache;
use crate::save::{
    save_sidecar_thumbnail_atomic, KizunaSaveFile, ProgressSlotData, UserSettings, WinSystemTime,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

const VIEW_W: u32 = 640;
const VIEW_H: u32 = 480;
const MAX_PROGRESS_SLOTS: usize = 27;

/// 单条解码后的 ISF 原始指令帧
#[derive(Debug, Clone)]
pub struct DecodedInsn {
    pub offset: usize,
    pub opcode: u8,
    pub total_len: usize,
    pub payload_offset: usize,
    pub payload_len: usize,
}

/// 已解密并索引标签表的单个 ISF 脚本
#[derive(Debug, Clone)]
pub struct ParsedScript {
    pub name: String,
    pub hdr_end: usize,
    pub labels: Vec<usize>,
    pub code: Vec<u8>,
}

impl ParsedScript {
    /// 从原始封包字节解密并解析 ISF 头与标签表
    pub fn from_raw(name: impl Into<String>, raw: &[u8]) -> Result<Self, String> {
        let name = name.into().to_ascii_uppercase();
        let plain = decrypt_isf(raw);
        if plain.len() < 8 {
            return Err(format!("{name}: 解密后长度不足 8B ({})", plain.len()));
        }
        let hdr_end = u32::from_le_bytes(plain[0..4].try_into().unwrap()) as usize;
        if hdr_end < 8 || hdr_end > plain.len() || (hdr_end - 8) % 4 != 0 {
            return Err(format!(
                "{name}: 非法 hdr_end={hdr_end}, total={}",
                plain.len()
            ));
        }
        let label_cnt = (hdr_end - 8) / 4;
        let mut labels = Vec::with_capacity(label_cnt);
        let code_len = plain.len() - hdr_end;
        for i in 0..label_cnt {
            let off = u32::from_le_bytes(plain[8 + i * 4..12 + i * 4].try_into().unwrap()) as usize;
            if off > code_len {
                return Err(format!(
                    "{name}: label[{i}] 越界 off={off} > code_len={code_len}"
                ));
            }
            labels.push(off);
        }
        Ok(Self {
            name,
            hdr_end,
            labels,
            code: plain[hdr_end..].to_vec(),
        })
    }

    /// 在指定 PC 处分帧读取单条指令（严格对应 `0x434EE9`）
    pub fn fetch_at(&self, pc: usize) -> Result<DecodedInsn, String> {
        if pc + 2 > self.code.len() {
            return Err(format!(
                "{}@{pc:#X}: PC 越界 (len={})",
                self.name,
                self.code.len()
            ));
        }
        let opcode = self.code[pc];
        let b1 = self.code[pc + 1];
        let (total_len, hdr_size) = if (b1 & 0x80) != 0 {
            if pc + 3 > self.code.len() {
                return Err(format!("{}@{pc:#X}: 3B 指令头截断", self.name));
            }
            let len = (((b1 & 0x7F) as usize) << 8) | (self.code[pc + 2] as usize);
            (len, 3usize)
        } else {
            (b1 as usize, 2usize)
        };
        if total_len < hdr_size || pc + total_len > self.code.len() {
            return Err(format!(
                "{}@{pc:#X}: 非法指令长度 total_len={total_len}, hdr={hdr_size}, code_len={}",
                self.name,
                self.code.len()
            ));
        }
        Ok(DecodedInsn {
            offset: pc,
            opcode,
            total_len,
            payload_offset: pc + hdr_size,
            payload_len: total_len - hdr_size,
        })
    }

    /// 扫描全脚本全部指令（用于 100% 字节闭合与 OpCode 覆盖率校验）
    pub fn scan_all_insns(&self) -> Result<Vec<DecodedInsn>, String> {
        let mut out = Vec::new();
        let mut pc = 0usize;
        while pc < self.code.len() {
            let insn = self.fetch_at(pc)?;
            pc += insn.total_len;
            out.push(insn);
        }
        Ok(out)
    }
}

/// 指令 Payload 顺序读取游标
struct PayloadCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> PayloadCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn rest(&self) -> &'a [u8] {
        &self.data[self.pos.min(self.data.len())..]
    }

    fn read_u8(&mut self) -> u8 {
        if self.pos < self.data.len() {
            let v = self.data[self.pos];
            self.pos += 1;
            v
        } else {
            0
        }
    }

    fn read_u16(&mut self) -> u16 {
        if self.pos + 2 <= self.data.len() {
            let v = u16::from_le_bytes(self.data[self.pos..self.pos + 2].try_into().unwrap());
            self.pos += 2;
            v
        } else {
            0
        }
    }

    fn read_u32(&mut self) -> u32 {
        if self.pos + 4 <= self.data.len() {
            let v = u32::from_le_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap());
            self.pos += 4;
            v
        } else {
            0
        }
    }

    /// 读取 32-bit 编码表达式原语（`0x434990` + `0x424B20`）：
    /// - `bit31`: 变量索引 `vars[raw & 0x3FFFFFFF]`
    /// - `bit30`: 随机 `rng % max(1, val)`
    /// - `bits0..29`: 30-bit 有符号整数（`bit29` 符号扩展）
    fn read_expr_raw(&mut self) -> u32 {
        self.read_u32()
    }

    /// 读取以 `\0` 结尾的原始字节串（对应 `read_str13`/`read_str28`/`read_cstring`）
    fn read_cstr_bytes(&mut self) -> &'a [u8] {
        let start = self.pos;
        while self.pos < self.data.len() && self.data[self.pos] != 0 {
            self.pos += 1;
        }
        let slice = &self.data[start..self.pos];
        if self.pos < self.data.len() && self.data[self.pos] == 0 {
            self.pos += 1;
        }
        slice
    }
}

/// 单个脚本分支选项（`Op 0x15`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChoiceItem {
    pub id: u8,
    pub rect: [i32; 4], // [x, y, w, h]
    pub text_jp: String,
    pub text_display: String,
    pub raw_cstr: Vec<u8>,
}

/// 单个脚本热区（`Op 0x84`，最多 64 个，左上+右下矩形坐标）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HotspotItem {
    pub id: u8,
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
    pub attr: u8,
    pub label_id: u16,
    pub extra: [u8; 3],
    pub enabled: bool,
    pub nav: [i32; 8],
}

impl HotspotItem {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.enabled && x >= self.x1 && x <= self.x2 && y >= self.y1 && y <= self.y2
    }
}

/// 脚本通过 `Op 0xE0..0xE4` 动态注册的配置控件（用于 3 页设置面板绑定）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicMenuPage {
    pub page_id: u8,
    pub title_jp: String,
    pub title_display: String,
    pub groups: Vec<DynamicMenuGroup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicMenuGroup {
    pub group_id: u8,
    pub title_jp: String,
    pub title_display: String,
    pub items: Vec<DynamicMenuControl>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DynamicMenuControl {
    Radio {
        id: u8,
        var_id: u16,
        label_jp: String,
        label_display: String,
    },
    Check {
        id: u8,
        flag_id: u16,
        label_jp: String,
        label_display: String,
    },
    Slider {
        id: u8,
        var_id: u16,
        label_jp: String,
        label_display: String,
        min_label_jp: String,
        max_label_jp: String,
        min_val: i32,
        max_val: i32,
        default_val: i32,
    },
}

/// VM 当前阻塞等待态
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaitState {
    Running,
    /// 等待对话点击推进（`0x2B` / `0xD6` / 页内 `0x02`）
    TextClick,
    /// 等待分支选择（`0x18`），结果写入 `var_id`
    Choice { var_id: u16, win_id: u8 },
    /// 等待 64 热区交互（`0x85`），写入 `var_id` 与 `var_event`
    Hotspot {
        var_id: u16,
        var_event: u16,
        count: u8,
        flags: u8,
    },
    /// 等待主视口转场/淡色/遮罩完成（支持点击跳过）
    Transition { duration_ms: u32, elapsed_ms: u32 },
    /// 等待定时延迟（`0xF1` / `0xF2`）
    TimerWait { target_ms: u32, elapsed_ms: u32 },
    /// 等待过场视频播完（`0xF3`）
    Movie { filename: String },
    /// 等待脚本触发的读档对话框（`0xA6`）
    SystemDialog { dlg_type: u8 },
    /// 脚本终止（`0x00`）
    Halted,
}

/// 推向 Godot 哑终端表现层的强类型增量事件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum VmEvent {
    /// 主视口需要直接刷新为最新 640×480 帧缓冲
    DisplayFrameUpdated,
    /// 主视口大画布视口偏移变化（`0x51`，用于 Shader UV 滚动）
    DisplayViewportMoved {
        surface_id: usize,
        vx: i32,
        vy: i32,
        surf_w: u32,
        surf_h: u32,
        surf_gen: u64,
    },
    /// 触发主视口转场（含 Shader / Rust 插帧分类与遮罩名）
    TransitionStarted(TransitionCommand),
    /// 触发屏幕震动（`0x63`）
    ScreenShake {
        count: u16,
        amp_x: u8,
        amp_y: u8,
        interval_ms: u32,
    },
    /// 对话框显隐或文字排版更新
    TextUpdated {
        visible: bool,
        dual_mode: bool,
        primary_lines: Vec<LayoutLine>,
        secondary_lines: Vec<LayoutLine>,
        waiting_click: bool,
    },
    /// 分支选项列表更新
    ChoicesUpdated {
        visible: bool,
        items: Vec<ChoiceItem>,
        colors: [[u8; 3]; 6],
    },
    /// 活跃热区矩形更新（供 Godot 触控层与 CG 防穿透避让）
    HotspotsUpdated {
        active_count: u8,
        rects: Vec<[i32; 4]>,
    },
    /// 播放 BGM（WMSC 封包内 Ogg Vorbis 名称，整曲循环）
    BgmPlay { name: String, looping: bool },
    /// 停止/淡出 BGM
    BgmStop { fade_ms: u32 },
    /// BGM 音量渐变
    BgmFade { target_vol: i32, fade_ms: u32 },
    /// 播放 SE
    SePlay {
        channel: usize,
        name: String,
        looping: bool,
    },
    /// 停止 SE
    SeStop { channel: usize, fade_ms: u32 },
    /// 播放语音（来自当前活跃 VOICE1/VOICE2）
    VoicePlay { name: String },
    /// 停止语音
    VoiceStop,
    /// 播放过场视频（.ogv 路径）
    MoviePlay {
        rect: [i32; 4],
        filename: String,
        resolved_path: String,
    },
    /// 存读档与右键权限变更（`0xF4`）
    SaveEnableChanged(bool),
    /// 脚本调用原生存读档/确认弹窗（`0xA6`）
    OpenSystemDialog(u8),
    /// 光标模式变更（`0x81`：0=TEXT, 3=CUR, 4=AUTO, 5=BACK）
    CursorChanged(u8),
    /// 语言热切完成，UI 与文本框需立即同步刷新
    LanguageChanged(Language),
    /// 自动播放 / 快进模式变化（保证前端 HUD 指示灯与引擎真相源实时同步）
    PlaybackModeChanged { auto_mode: bool, skip_mode: bool },
    /// 警告日志（如原盘 8 个死分支缺图名）
    Warning(String),
}

/// 脚本调用栈帧（`0x02`/`0x03`）
#[derive(Debug, Clone)]
struct ScriptCallFrame {
    script_name: String,
    return_pc: usize,
    label_stack_base: usize,
}

/// 简单确定性 PRNG（用于表达式 `bit30` 随机数）
#[derive(Debug, Clone)]
struct SimpleRng(u64);
impl SimpleRng {
    fn next_u32(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 32) as u32
    }
}

/// 《家族计画 ～追忆～》完整纯 Rust 虚拟机
pub struct KizunaVm {
    pub vfs: Vfs,
    pub i18n: Option<I18nIndex>,
    pub surfaces: SurfaceManager,
    pub layout: TextLayoutEngine,
    pub image_cache: ByteLruCache<String, RgbaImage>,
    pub mask_cache: HashMap<String, MaskR8>,
    pub save_file: KizunaSaveFile,
    pub save_dir: PathBuf,
    pub settings: UserSettings,

    scripts: HashMap<String, ParsedScript>,
    pub current_script: String,
    pub pc: usize,
    script_stack: Vec<ScriptCallFrame>,
    label_stack: Vec<usize>,

    pub vars: Vec<i32>,
    pub flags: Vec<bool>,
    pub read_bits: Vec<bool>,
    read_bits_dirty: bool,
    pub sys_config: [u8; 32],

    pub wait_state: WaitState,
    pub save_enabled: bool,
    pub skip_enabled: bool,
    pub current_save_title_jp: String,
    pub current_save_title_display: String,

    pub choices: Vec<ChoiceItem>,
    pub choice_visible: bool,
    pub choice_colors: [[u8; 3]; 6],

    pub hotspots: Vec<HotspotItem>,
    pub active_hotspot_count: u8,
    pub hovered_hotspot: Option<u8>,
    pub pressed_hotspot: Option<u8>,
    pub pending_hotspot_event: Option<(i32, i32)>,

    pub dynamic_pages: Vec<DynamicMenuPage>,
    pub se_loaded: [Option<String>; 32],
    pub current_bgm: Option<String>,
    pub current_voice: Option<String>,
    pub voice_playing: bool,
    pub current_cursor_slot: u8,

    /// 转场前后帧快照（供 Godot 双帧 Shader 或 Rust CPU 插帧消费）
    pub transition_from_rgba: Vec<u8>,
    pub transition_to_rgba: Vec<u8>,
    pub active_transition: Option<TransitionCommand>,
    pub active_mask: Option<MaskR8>,

    /// 高精度秒表（`0xFA`/`0xFB`/`0xFC`）
    pub stopwatch_running: bool,
    pub stopwatch_ms: u32,
    pub auto_mode: bool,
    pub skip_mode: bool,
    pub read_skip_only: bool,
    pub auto_elapsed_ms: u32,
    /// `0x44` / `0xF1` 累计步数统计
    pub total_steps: u64,

    rng: SimpleRng,
    events: VecDeque<VmEvent>,
}

impl KizunaVm {
    /// 从指定 BYOA 根目录（或原盘只读目录）与存档目录初始化 VM
    pub fn open<P: AsRef<Path>, Q: AsRef<Path>>(asset_root: P, save_dir: Q) -> Result<Self, String> {
        let vfs = Vfs::open(asset_root.as_ref())
            .map_err(|e| format!("挂载 VFS 失败 ({}): {e}", asset_root.as_ref().display()))?;

        let i18n = if let Some(idx_path) = vfs.i18n_idx_path() {
            match I18nIndex::open(&idx_path) {
                Ok(idx) => Some(idx),
                Err(e) => {
                    eprintln!("[WARN] 加载译文索引失败 ({}): {e}", idx_path.display());
                    None
                }
            }
        } else {
            None
        };

        let save_dir = save_dir.as_ref().to_path_buf();
        let sav_path = save_dir.join("KIZUNAR.SAV");
        let save_file = if sav_path.is_file() {
            KizunaSaveFile::load(&sav_path).unwrap_or_else(|_| KizunaSaveFile::new_empty())
        } else {
            KizunaSaveFile::new_empty()
        };

        let settings_path = save_dir.join("user_settings.json");
        let settings = if settings_path.is_file() {
            UserSettings::load_json(&settings_path).unwrap_or_default()
        } else {
            UserSettings::default()
        };

        let mut vm = Self {
            vfs,
            i18n,
            surfaces: SurfaceManager::new(),
            layout: TextLayoutEngine::new(),
            image_cache: ByteLruCache::with_default_limit(),
            mask_cache: HashMap::new(),
            save_file,
            save_dir,
            settings: settings.clone(),
            scripts: HashMap::new(),
            current_script: String::new(),
            pc: 0,
            script_stack: Vec::new(),
            label_stack: Vec::new(),
            vars: vec![0; 1024],
            flags: vec![false; 2048],
            read_bits: vec![false; 30008],
            read_bits_dirty: false,
            sys_config: [0; 32],
            wait_state: WaitState::Running,
            save_enabled: false,
            skip_enabled: true,
            current_save_title_jp: String::new(),
            current_save_title_display: String::new(),
            choices: Vec::new(),
            choice_visible: false,
            choice_colors: [
                [255, 215, 145],
                [77, 50, 0],
                [0, 0, 0],
                [255, 146, 66],
                [155, 64, 0],
                [255, 255, 166],
            ],
            hotspots: (0..64)
                .map(|id| HotspotItem {
                    id: id as u8,
                    x1: 0,
                    y1: 0,
                    x2: 0,
                    y2: 0,
                    attr: 0,
                    label_id: 0,
                    extra: [0; 3],
                    enabled: false,
                    nav: [0; 8],
                })
                .collect(),
            active_hotspot_count: 0,
            hovered_hotspot: None,
            pressed_hotspot: None,
            pending_hotspot_event: None,
            dynamic_pages: Vec::new(),
            se_loaded: std::array::from_fn(|_| None),
            current_bgm: None,
            current_voice: None,
            voice_playing: false,
            current_cursor_slot: 3,
            transition_from_rgba: vec![0; (VIEW_W * VIEW_H * 4) as usize],
            transition_to_rgba: vec![0; (VIEW_W * VIEW_H * 4) as usize],
            active_transition: None,
            active_mask: None,
            stopwatch_running: false,
            stopwatch_ms: 0,
            auto_mode: false,
            skip_mode: false,
            read_skip_only: settings.skip_read_only,
            auto_elapsed_ms: 0,
            total_steps: 0,
            rng: SimpleRng(0x20021227_u64),
            events: VecDeque::new(),
        };

        vm.vfs.set_language(settings.language);
        vm.sync_settings_to_vm();
        // 从存档加载已读位图
        for (i, &b) in vm.save_file.read_bitmap.iter().enumerate() {
            if i < vm.read_bits.len() {
                vm.read_bits[i] = b;
            }
        }
        Ok(vm)
    }

    /// 启动入口脚本 `START.ISF`
    pub fn boot(&mut self) -> Result<(), String> {
        self.load_script_jump("START")
    }

    /// 直跳任意脚本与标签（供本地 PC 回归断点与自动化测试使用）
    pub fn jump_to_script(&mut self, script_name: &str, label_id: Option<usize>) -> Result<(), String> {
        self.load_script_jump(script_name)?;
        if let Some(lid) = label_id {
            self.goto_label(lid)?;
        }
        Ok(())
    }

    /// 取出全部待消费的增量事件
    pub fn drain_events(&mut self) -> Vec<VmEvent> {
        self.events.drain(..).collect()
    }

    /// 将脚本加载到内存缓存（自动解密 + 标签表校验）
    pub fn ensure_script_loaded(&mut self, name: &str) -> Result<String, String> {
        let stem = name
            .trim()
            .trim_end_matches(|c| c == '\0')
            .to_ascii_uppercase();
        let key = if stem.ends_with(".ISF") {
            stem
        } else {
            format!("{stem}.ISF")
        };
        if !self.scripts.contains_key(&key) {
            let raw = self
                .vfs
                .read_isf(&key)
                .ok_or_else(|| format!("找不到 ISF 脚本: {key}"))?;
            let parsed = ParsedScript::from_raw(&key, raw)?;
            self.scripts.insert(key.clone(), parsed);
        }
        Ok(key)
    }

    fn load_script_jump(&mut self, name: &str) -> Result<(), String> {
        let key = self.ensure_script_loaded(name)?;
        self.script_stack.clear();
        self.label_stack.clear();
        self.current_script = key.clone();
        self.pc = 0;
        self.wait_state = WaitState::Running;
        // 跳转进入非剧情自绘 UI 脚本（标题/鉴赏/Staff/启动）时，强制隐藏并清空剧情文本框与分支选项，防残留压盖
        if matches!(
            key.as_str(),
            "START.ISF" | "TITLE.ISF" | "CGMODE.ISF" | "BGMMODE.ISF" | "SEXMODE.ISF" | "STAFF.ISF"
        ) {
            self.layout.visible = false;
            self.layout.clear_text();
            self.choice_visible = false;
            self.choices.clear();
            self.emit_text_updated();
            self.emit_choices_updated();
        }
        Ok(())
    }

    fn call_script(&mut self, name: &str) -> Result<(), String> {
        let key = self.ensure_script_loaded(name)?;
        self.script_stack.push(ScriptCallFrame {
            script_name: self.current_script.clone(),
            return_pc: self.pc,
            label_stack_base: self.label_stack.len(),
        });
        self.current_script = key;
        self.pc = 0;
        Ok(())
    }

    fn ret_script(&mut self) -> Result<(), String> {
        if let Some(frame) = self.script_stack.pop() {
            self.label_stack.truncate(frame.label_stack_base);
            self.current_script = frame.script_name;
            self.pc = frame.return_pc;
            Ok(())
        } else {
            self.wait_state = WaitState::Halted;
            Ok(())
        }
    }

    fn goto_label(&mut self, label_id: usize) -> Result<(), String> {
        let script = self
            .scripts
            .get(&self.current_script)
            .ok_or_else(|| format!("当前脚本未加载: {}", self.current_script))?;
        if label_id >= script.labels.len() {
            return Err(format!(
                "{}: label_id={label_id} 越界 (total={})",
                script.name,
                script.labels.len()
            ));
        }
        self.pc = script.labels[label_id];
        Ok(())
    }

    /// 评估 30-bit 有符号表达式原语（`0x424B20`）
    pub fn eval_expr(&mut self, raw: u32) -> i32 {
        let is_var = (raw & 0x8000_0000) != 0;
        let is_rnd = (raw & 0x4000_0000) != 0;
        let mut val = (raw & 0x3FFF_FFFF) as i32;
        if (val & 0x2000_0000) != 0 {
            val |= !0x3FFF_FFFF; // 30-bit 符号扩展
        }
        if is_var {
            let idx = (raw & 0x3FFF_FFFF) as usize;
            let v = self.vars.get(idx).copied().unwrap_or(0);
            if is_rnd && v > 0 {
                (self.rng.next_u32() as i32).abs() % v
            } else {
                v
            }
        } else if is_rnd && val > 0 {
            (self.rng.next_u32() as i32).abs() % val
        } else {
            val
        }
    }

    fn set_var(&mut self, idx: usize, val: i32) {
        if idx >= self.vars.len() {
            self.vars.resize(idx + 1, 0);
        }
        self.vars[idx] = val;
    }

    fn get_var(&self, idx: usize) -> i32 {
        self.vars.get(idx).copied().unwrap_or(0)
    }

    pub fn set_flag(&mut self, idx: usize, val: bool) {
        if idx >= self.flags.len() {
            self.flags.resize(idx + 1, false);
        }
        self.flags[idx] = val;
    }

    fn get_flag(&self, idx: usize) -> bool {
        self.flags.get(idx).copied().unwrap_or(false)
    }

    /// 计算当前脚本语句在 30,001 位已读位图中的确定性槽位索引
    fn calc_read_bit_index(&self, insn_off: usize) -> usize {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.current_script.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= insn_off as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        let cap = self.read_bits.len().max(1);
        (h as usize) % cap
    }

    /// 运行若干时间片（推进秒表、打字机、转场、自动/快进、直到遇到阻塞等待或达到指令上限）
    pub fn tick(&mut self, delta_ms: u32, max_insns: usize) -> Result<WaitState, String> {
        if self.stopwatch_running {
            self.stopwatch_ms = self.stopwatch_ms.saturating_add(delta_ms);
        }

        // 1. 推进阻塞状态（打字机 / 转场 / 延时 / 自动播放 / 快进）
        match self.wait_state.clone() {
            WaitState::Transition {
                duration_ms,
                elapsed_ms,
            } => {
                let next = if self.skip_mode {
                    duration_ms
                } else {
                    elapsed_ms.saturating_add(delta_ms)
                };
                if next >= duration_ms {
                    self.finish_active_transition();
                    self.wait_state = WaitState::Running;
                } else {
                    self.wait_state = WaitState::Transition {
                        duration_ms,
                        elapsed_ms: next,
                    };
                    return Ok(self.wait_state.clone());
                }
            }
            WaitState::TimerWait {
                target_ms,
                elapsed_ms,
            } => {
                let next = if self.skip_mode {
                    target_ms
                } else {
                    elapsed_ms.saturating_add(delta_ms)
                };
                if next >= target_ms {
                    self.wait_state = WaitState::Running;
                } else {
                    self.wait_state = WaitState::TimerWait {
                        target_ms,
                        elapsed_ms: next,
                    };
                    return Ok(self.wait_state.clone());
                }
            }
            WaitState::TextClick => {
                if self.skip_mode {
                    self.layout.reveal_all_atomic();
                    self.layout.waiting_click = false;
                    self.emit_text_updated();
                    self.wait_state = WaitState::Running;
                } else if !self.layout.is_reveal_complete() {
                    if self.layout.advance_typewriter(delta_ms as f32 / 1000.0) {
                        self.emit_text_updated();
                    }
                    return Ok(WaitState::TextClick);
                } else if self.auto_mode {
                    self.auto_elapsed_ms = self.auto_elapsed_ms.saturating_add(delta_ms);
                    if self.auto_elapsed_ms >= self.settings.auto_delay_ms {
                        self.auto_elapsed_ms = 0;
                        self.layout.waiting_click = false;
                        self.wait_state = WaitState::Running;
                    } else {
                        return Ok(WaitState::TextClick);
                    }
                } else {
                    return Ok(WaitState::TextClick);
                }
            }
            WaitState::Hotspot {
                var_id,
                var_event,
                count,
                flags,
            } => {
                if let Some((hid, ev)) = self.pending_hotspot_event.take() {
                    self.set_var(var_id as usize, hid);
                    self.set_var(var_event as usize, ev);
                    self.wait_state = WaitState::Running;
                } else if (flags & 2) == 0 {
                    // flags & 2 == 0 为原版单帧非阻塞轮询（如 START.ISF L14 定时+点击检测、TITLE.ISF 悬停轮询）：
                    // 推进本帧秒表后回写当前悬停态并继续执行一帧，直到再次遇到 0x85 让出帧
                    let hid = self
                        .hovered_hotspot
                        .map(|h| h as i32)
                        .unwrap_or(count as i32);
                    self.set_var(var_id as usize, hid);
                    self.set_var(var_event as usize, 0);
                    self.wait_state = WaitState::Running;
                } else {
                    return Ok(self.wait_state.clone());
                }
            }
            WaitState::Choice { .. }
            | WaitState::Movie { .. }
            | WaitState::SystemDialog { .. }
            | WaitState::Halted => {
                return Ok(self.wait_state.clone());
            }
            WaitState::Running => {}
        }

        // 2. 执行字节码直至阻塞或达步数预算
        let mut executed = 0usize;
        while self.wait_state == WaitState::Running && executed < max_insns {
            self.step_one_insn()?;
            executed += 1;
            self.total_steps += 1;
        }
        Ok(self.wait_state.clone())
    }

    /// 玩家点击屏幕推进（遵守红线：双轨抢话跳过原子齐显；点击可瞬间结束转场/延时）
    pub fn on_advance_click(&mut self) {
        self.auto_elapsed_ms = 0;
        match self.wait_state {
            WaitState::TextClick => {
                if !self.layout.is_reveal_complete() {
                    self.layout.reveal_all_atomic();
                    self.emit_text_updated();
                } else {
                    self.layout.waiting_click = false;
                    self.wait_state = WaitState::Running;
                }
            }
            WaitState::Transition { .. } => {
                self.finish_active_transition();
                self.wait_state = WaitState::Running;
            }
            WaitState::TimerWait { .. } => {
                self.wait_state = WaitState::Running;
            }
            WaitState::Movie { .. } => {
                self.wait_state = WaitState::Running;
            }
            WaitState::Hotspot { .. } => {
                // 片头/过场轮询阶段点击视作左键确认信号
                self.pending_hotspot_event = Some((0, 2));
            }
            _ => {}
        }
    }

    /// 过场视频自然播放完成回调
    pub fn on_movie_finished(&mut self) {
        if matches!(self.wait_state, WaitState::Movie { .. }) {
            self.wait_state = WaitState::Running;
        }
    }

    /// 前端系统弹窗（由 `0xE5`/`0xA6` 呼出的读档框等）关闭或取消后的恢复回调
    pub fn on_system_dialog_closed(&mut self) {
        if matches!(self.wait_state, WaitState::SystemDialog { .. }) {
            self.wait_state = WaitState::Running;
        }
    }

    /// 玩家在分支选项层选中某项（`Op 0x18`）
    pub fn on_select_choice(&mut self, choice_id: u8) -> bool {
        if let WaitState::Choice { var_id, .. } = self.wait_state {
            self.set_var(var_id as usize, choice_id as i32);
            self.choice_visible = false;
            self.choices.clear();
            self.events.push_back(VmEvent::ChoicesUpdated {
                visible: false,
                items: Vec::new(),
                colors: self.choice_colors,
            });
            self.wait_state = WaitState::Running;
            true
        } else {
            false
        }
    }

    /// 64 热区三态状态机 —— 步骤 1：按下 / 悬停（严禁与 Click 同帧连发，且不得覆盖未消费的高优先级点击/右键事件）
    pub fn on_hotspot_hover(&mut self, x: i32, y: i32) -> Option<u8> {
        let hit = self.hit_test_hotspot(x, y);
        if hit != self.hovered_hotspot {
            self.hovered_hotspot = hit;
            if !matches!(self.pending_hotspot_event, Some((_, ev)) if ev != 0) {
                let hid = hit
                    .map(|id| id as i32)
                    .unwrap_or(self.active_hotspot_count as i32);
                self.pending_hotspot_event = Some((hid, 0));
            }
        }
        hit
    }

    /// 64 热区三态状态机 —— 触屏按下：记录按下热区并仅发 Hover 触发脚本高亮
    pub fn on_hotspot_pointer_down(&mut self, x: i32, y: i32) -> Option<u8> {
        let hit = self.hit_test_hotspot(x, y);
        self.pressed_hotspot = hit;
        self.on_hotspot_hover(x, y);
        hit
    }

    /// 64 热区三态状态机 —— 触屏区内抬手：仅当抬手与按下命中同一热区时才发左键确认 `V[event]=2`
    pub fn on_hotspot_pointer_up(&mut self, x: i32, y: i32) -> Option<u8> {
        let hit = self.hit_test_hotspot(x, y);
        let pressed = self.pressed_hotspot.take();
        if let (Some(h), Some(p)) = (hit, pressed) {
            if h == p {
                self.pending_hotspot_event = Some((h as i32, 2));
                return Some(h);
            }
        }
        // 滑出区外抬手 -> 取消 Hover（但绝不覆盖同帧已排队的有效点击/右键事件）
        if !matches!(self.pending_hotspot_event, Some((_, ev)) if ev != 0) {
            self.hovered_hotspot = None;
            self.pending_hotspot_event = Some((self.active_hotspot_count as i32, 0));
        }
        None
    }

    /// 64 热区右键返回（对齐原版 `0x00440CC7`：右键/Esc 写入 `V[event] = -1`）
    pub fn on_hotspot_right_click(&mut self) {
        self.pressed_hotspot = None;
        let hid = self.hovered_hotspot.map(|id| id as i32).unwrap_or(-1);
        self.pending_hotspot_event = Some((hid, -1));
    }

    /// 检测坐标是否命中任意活跃脚本热区（供 CG 鉴赏连点看差分防穿透避让）
    pub fn hit_test_hotspot(&self, x: i32, y: i32) -> Option<u8> {
        let limit = (self.active_hotspot_count as usize).min(self.hotspots.len());
        for h in &self.hotspots[..limit] {
            if h.contains(x, y) {
                return Some(h.id);
            }
        }
        None
    }

    /// 语音播完通知（供 Godot 音频节点回调）
    pub fn on_voice_finished(&mut self) {
        self.voice_playing = false;
    }

    /// 统一设置自动播放模式（自动同步发送 `PlaybackModeChanged` 事件）
    pub fn set_auto_mode(&mut self, enabled: bool) {
        let prev_auto = self.auto_mode;
        let prev_skip = self.skip_mode;
        self.auto_mode = enabled;
        if enabled {
            self.skip_mode = false;
        }
        self.auto_elapsed_ms = 0;
        self.emit_playback_mode_if_changed(prev_auto, prev_skip);
    }

    /// 统一设置快进模式（自动同步发送 `PlaybackModeChanged` 事件）
    pub fn set_skip_mode(&mut self, enabled: bool, read_only: bool) {
        let prev_auto = self.auto_mode;
        let prev_skip = self.skip_mode;
        self.skip_mode = enabled;
        self.read_skip_only = read_only;
        if enabled {
            self.auto_mode = false;
        }
        self.emit_playback_mode_if_changed(prev_auto, prev_skip);
    }

    /// 统一停止自动播放与快进（自动同步发送 `PlaybackModeChanged` 事件）
    pub fn stop_auto_and_skip(&mut self) {
        let prev_auto = self.auto_mode;
        let prev_skip = self.skip_mode;
        self.auto_mode = false;
        self.skip_mode = false;
        self.auto_elapsed_ms = 0;
        self.emit_playback_mode_if_changed(prev_auto, prev_skip);
    }

    /// 安全返回标题画面（清空模式、弹窗、文本框、选项、语音标志并清除 `Flag[0x0B]`）
    pub fn return_to_title(&mut self) -> Result<(), String> {
        self.stop_auto_and_skip();
        self.active_transition = None;
        self.active_mask = None;
        self.voice_playing = false;
        self.current_voice = None;
        self.layout.visible = false;
        self.layout.clear_text();
        self.choice_visible = false;
        self.choices.clear();
        self.set_flag(0x0B, false);
        self.events.push_back(VmEvent::VoiceStop);
        self.emit_text_updated();
        self.emit_choices_updated();
        self.jump_to_script("TITLE", None)
    }

    fn emit_playback_mode_if_changed(&mut self, prev_auto: bool, prev_skip: bool) {
        if self.auto_mode != prev_auto || self.skip_mode != prev_skip {
            self.events.push_back(VmEvent::PlaybackModeChanged {
                auto_mode: self.auto_mode,
                skip_mode: self.skip_mode,
            });
        }
    }

    fn emit_choices_updated(&mut self) {
        self.events.push_back(VmEvent::ChoicesUpdated {
            visible: self.choice_visible,
            items: self.choices.clone(),
            colors: self.choice_colors,
        });
    }

    /// 语言实时热切（遵守师父红线：立即清空受语言影响的图像缓存、重绘当前自绘 UI Surface 与当前文本框/选项！）
    pub fn set_language(&mut self, lang: Language) {
        if self.vfs.language() == lang {
            return;
        }
        self.vfs.set_language(lang);
        self.settings.language = lang;

        // 1. 清空全部图像 LRU 缓存（确保所有语言覆写图立即重载新语种）
        self.image_cache.trim_all();

        // 2. 若当前位于纯自绘 UI 菜单脚本（TITLE/CGMODE/BGMMODE/SEXMODE），立即重绘该自绘界面至热区就绪态
        if matches!(
            self.current_script.as_str(),
            "TITLE.ISF" | "CGMODE.ISF" | "BGMMODE.ISF" | "SEXMODE.ISF"
        ) {
            let cur_scr = self.current_script.clone();
            // 清除 TITLE.ISF 的"已从 START.ISF 完成初绘"跳过标志 Flag[0x0E]，强制重新执行 TCG.ISF 加载新语种 KA_T_P
            if cur_scr == "TITLE.ISF" {
                self.set_flag(0x0E, false);
            }
            let prev_skip = self.skip_mode;
            self.skip_mode = true;
            if self.load_script_jump(&cur_scr).is_ok() {
                for _ in 0..80 {
                    match self.tick(16, 10_000) {
                        Ok(WaitState::Hotspot { .. }) => break,
                        Ok(WaitState::Transition { .. }) | Ok(WaitState::TimerWait { .. }) => {
                            self.on_advance_click();
                        }
                        _ => {}
                    }
                }
            }
            self.skip_mode = prev_skip;
            self.events.push_back(VmEvent::DisplayFrameUpdated);
        } else {
            // 剧情模式：重绘当前已加载到离屏 Surface 中的受语言影响贴图
            let affected = self
                .surfaces
                .surfaces_loaded_with_any(|name| self.vfs.is_lang_overridden_stem(name));
            let mut touched_display = false;
            for (surf_id, name) in affected {
                if let Ok(img) = self.load_image_cached(&name) {
                    self.surfaces.load_ggd_to_surface(surf_id, &img, Some(&name));
                    if surf_id == self.surfaces.display_surface_id() {
                        touched_display = true;
                    }
                }
            }
            if touched_display {
                self.events.push_back(VmEvent::DisplayFrameUpdated);
            }
        }

        // 3. 立即刷新当前文本框、双轨抢话与分支选项文本
        self.layout.on_language_changed(lang, self.i18n.as_ref());
        self.emit_text_updated();

        let i18n_ref = self.i18n.as_ref();
        if !self.choices.is_empty() {
            for c in &mut self.choices {
                c.text_display = translate_plain_with(lang, i18n_ref, &c.text_jp);
            }
            self.events.push_back(VmEvent::ChoicesUpdated {
                visible: self.choice_visible,
                items: self.choices.clone(),
                colors: self.choice_colors,
            });
        }

        // 4. 刷新动态设置页标题与存档标题
        self.current_save_title_display =
            translate_plain_with(lang, i18n_ref, &self.current_save_title_jp);
        for page in &mut self.dynamic_pages {
            page.title_display = translate_plain_with(lang, i18n_ref, &page.title_jp);
            for grp in &mut page.groups {
                grp.title_display = translate_plain_with(lang, i18n_ref, &grp.title_jp);
                for item in &mut grp.items {
                    match item {
                        DynamicMenuControl::Radio {
                            label_jp,
                            label_display,
                            ..
                        }
                        | DynamicMenuControl::Check {
                            label_jp,
                            label_display,
                            ..
                        }
                        | DynamicMenuControl::Slider {
                            label_jp,
                            label_display,
                            ..
                        } => {
                            *label_display = translate_plain_with(lang, i18n_ref, label_jp);
                        }
                    }
                }
            }
        }

        let _ = self.save_settings_atomic();
        self.events.push_back(VmEvent::LanguageChanged(lang));
    }

    /// 保存进度到原版 30 槽 `KIZUNAR.SAV`（槽 0..26）+ CPU 160×120 纯净侧车缩略图 + `SAVE.TMP` 原子写盘
    pub fn save_progress_slot(
        &mut self,
        slot: usize,
        local_time: WinSystemTime,
    ) -> Result<(), String> {
        if slot >= MAX_PROGRESS_SLOTS {
            return Err(format!("非法存档槽位 {slot}"));
        }
        // 同步已读位图至槽 29
        self.save_file.ensure_read_bitmap(self.read_bits.len());
        for (i, &b) in self.read_bits.iter().enumerate() {
            self.save_file.read_bitmap[i] = b;
        }

        let mut data = ProgressSlotData {
            timestamp: local_time,
            embedded_dib: Some(self.surfaces.capture_thumbnail_160x120_dib()),
            title_raw: [0u8; 160],
            local_flags: self.flags.clone(),
            local_vars: self.vars.clone(),
            tail_reserved: [0u8; 48],
        };
        data.set_title_jp(&self.current_save_title_jp);
        self.save_file.progress_slots[slot] = Some(data);

        let sav_path = self.save_dir.join("KIZUNAR.SAV");
        self.save_file
            .save_atomic(&sav_path)
            .map_err(|e| format!("原子写入 KIZUNAR.SAV 失败: {e}"))?;
        self.read_bits_dirty = false;

        let png_bytes = self
            .surfaces
            .capture_thumbnail_160x120_png()
            .map_err(|e| format!("生成 160x120 PNG 缩略图失败: {e}"))?;
        save_sidecar_thumbnail_atomic(&self.save_dir, slot, &png_bytes)
            .map_err(|e| format!("写入侧车缩略图失败: {e}"))?;
        Ok(())
    }

    /// 读取原版 30 槽 `KIZUNAR.SAV` 进度槽（槽 0..26）并严格跳转 `LOAD.ISF` 重建现场！
    pub fn load_progress_slot(&mut self, slot: usize) -> Result<(), String> {
        if slot >= MAX_PROGRESS_SLOTS {
            return Err(format!("非法读档槽位 {slot}"));
        }
        let data = self.save_file.progress_slots[slot]
            .clone()
            .ok_or_else(|| format!("槽位 {slot} 为空"))?;

        for (i, &f) in data.local_flags.iter().enumerate() {
            self.set_flag(i, f);
        }
        for (i, &v) in data.local_vars.iter().enumerate() {
            self.set_var(i, v);
        }
        self.current_save_title_jp = data.title_jp();
        self.current_save_title_display = self.translate_plain_jp(&self.current_save_title_jp);

        // 重置演出状态并跳转原版 LOAD.ISF 按变量重建画面/BGM/SE/剧情节点
        self.stop_auto_and_skip();
        self.voice_playing = false;
        self.current_voice = None;
        self.choice_visible = false;
        self.choices.clear();
        self.layout.visible = false;
        self.layout.clear_text();
        self.active_transition = None;
        self.active_mask = None;
        self.events.push_back(VmEvent::VoiceStop);
        self.emit_text_updated();
        self.emit_choices_updated();
        self.load_script_jump("LOAD")
    }

    /// 切后台或退出前静默原子刷盘（持久化 30,008 位已读位图与用户设置，防 iOS Jetsam 杀后台丢进度）
    pub fn flush_persistent_state(&mut self) {
        if self.read_bits_dirty {
            self.save_file.ensure_read_bitmap(self.read_bits.len());
            for (i, &b) in self.read_bits.iter().enumerate() {
                self.save_file.read_bitmap[i] = b;
            }
            let sav_path = self.save_dir.join("KIZUNAR.SAV");
            if self.save_file.save_atomic(&sav_path).is_ok() {
                self.read_bits_dirty = false;
            }
        }
        let _ = self.save_settings_atomic();
    }

    /// 持久化用户设置（`user_settings.json` 原子写盘）
    pub fn save_settings_atomic(&self) -> Result<(), String> {
        let p = self.save_dir.join("user_settings.json");
        self.settings
            .save_json_atomic(&p)
            .map_err(|e| format!("写入设置失败: {e}"))
    }

    /// 响应系统内存告警（iOS Jetsam 防护）：立即清空图像 LRU 缓存（保留 14 槽离屏 Surface）
    pub fn on_memory_warning(&mut self) {
        self.image_cache.trim_all();
    }

    /// 同步 `UserSettings` 与动态设置项至 VM 内部变量/标志位
    pub fn sync_settings_to_vm(&mut self) {
        self.read_skip_only = self.settings.skip_read_only;
        self.layout.chars_per_sec = self.settings.text_speed;
        for (&fid, &val) in &self.settings.dynamic_flags.clone() {
            self.set_flag(fid as usize, val);
        }
        for (&vid, &val) in &self.settings.dynamic_vars.clone() {
            self.set_var(vid as usize, val);
        }
    }

    /// 外部 UI 修改动态 Flag（如 7 角色语音开关 `ボイス設定`）
    pub fn set_dynamic_flag(&mut self, flag_id: u16, val: bool) {
        self.set_flag(flag_id as usize, val);
        self.settings.dynamic_flags.insert(flag_id, val);
    }

    /// 外部 UI 修改动态 Var（如自动点击间隔 0..10、OP 画质 `標準/高画質`）
    pub fn set_dynamic_var(&mut self, var_id: u16, val: i32) {
        self.set_var(var_id as usize, val);
        self.settings.dynamic_vars.insert(var_id, val);
    }

    /// 从 VFS + LRU 解码加载图像（自动带 4 大原盘巨坑守卫）
    pub fn load_image_cached(&mut self, name: &str) -> Result<RgbaImage, String> {
        let ns_tag = match self.vfs.active_ggd() {
            GgdNamespace::Ggd => "ggd",
            GgdNamespace::Ggd2 => "ggd2",
        };
        let lang_tag = match self.vfs.language() {
            Language::Zh => "zh",
            Language::Jp => "jp",
        };
        let cache_key = format!("{lang_tag}:{ns_tag}:{}", name.to_ascii_lowercase());
        if let Some(img) = self.image_cache.get(&cache_key) {
            return Ok(img.clone());
        }
        let resolved = self
            .vfs
            .resolve_image(name)
            .ok_or_else(|| format!("图像资源未找到: {name} (ns={ns_tag})"))?;
        let img = decode_ggd_any(&resolved.bytes).map_err(|e| format!("解码 {name} 失败: {e}"))?;
        self.image_cache.insert(cache_key, img.clone());
        Ok(img)
    }

    /// 加载 320×240 线性 R8 转场遮罩（预查调色板并预翻转 `EFF14/EFF17.BIN`）
    pub fn load_mask_cached(&mut self, name: &str) -> Result<MaskR8, String> {
        let key = name.to_ascii_lowercase();
        if let Some(m) = self.mask_cache.get(&key) {
            return Ok(m.clone());
        }
        let raw = self
            .vfs
            .read_data(name)
            .ok_or_else(|| format!("遮罩文件未找到: {name}"))?;
        let mask = decode_mask_bmp_r8(raw).map_err(|e| format!("解码遮罩 {name} 失败: {e}"))?;
        self.mask_cache.insert(key, mask.clone());
        Ok(mask)
    }

    fn translate_plain_jp(&self, jp: &str) -> String {
        translate_plain_with(self.vfs.language(), self.i18n.as_ref(), jp)
    }

    fn emit_text_updated(&mut self) {
        let p = self.layout.primary_track.lines.clone();
        let s = if self.layout.dual_mode {
            self.layout.secondary_track.lines.clone()
        } else {
            Vec::new()
        };
        self.events.push_back(VmEvent::TextUpdated {
            visible: self.layout.visible,
            dual_mode: self.layout.dual_mode,
            primary_lines: p,
            secondary_lines: s,
            waiting_click: self.layout.waiting_click && self.layout.is_reveal_complete(),
        });
    }

    fn finish_active_transition(&mut self) {
        if let Some(cmd) = self.active_transition.take() {
            let dst_id = self.surfaces.display_surface_id();
            match cmd.kind {
                TransitionKind::FadeToColor { r, g, b } => {
                    self.surfaces.fill_surface(dst_id, r, g, b);
                }
                _ => {
                    self.surfaces.blit_offscreen(
                        cmd.src_surface,
                        cmd.src_rect[0],
                        cmd.src_rect[1],
                        cmd.src_rect[2],
                        cmd.src_rect[3],
                        dst_id,
                        cmd.dst_pos[0],
                        cmd.dst_pos[1],
                        BlitMode::OpaqueCopy,
                    );
                }
            }
            self.active_mask = None;
            self.events.push_back(VmEvent::DisplayFrameUpdated);
        }
    }

    /// 执行当前 PC 处的一条指令（穷尽模式匹配 93 条在用 OpCode）
    fn step_one_insn(&mut self) -> Result<(), String> {
        let (insn, payload_vec, post_tail) = {
            let script = self
                .scripts
                .get(&self.current_script)
                .ok_or_else(|| format!("脚本未加载: {}", self.current_script))?;
            if self.pc >= script.code.len() {
                self.wait_state = WaitState::Halted;
                return Ok(());
            }
            let insn = script.fetch_at(self.pc)?;
            let pl = script.code[insn.payload_offset..insn.payload_offset + insn.payload_len].to_vec();
            let after = self.pc + insn.total_len;
            let tail_end = (after + 32).min(script.code.len());
            let tail = script.code[after..tail_end].to_vec();
            (insn, pl, tail)
        };

        // 默认推进 PC；跳转/调用指令会在分支中覆盖 self.pc
        self.pc += insn.total_len;
        let mut cur = PayloadCursor::new(&payload_vec);

        match insn.opcode {
            // === 控制流 (0x00..0x08) ===
            0x00 => {
                // ScriptHalt
                self.wait_state = WaitState::Halted;
            }
            0x01 => {
                // JumpScript(str13)
                let name = decode_sjis(cur.read_cstr_bytes());
                self.load_script_jump(&name)?;
            }
            0x02 => {
                // CallScript(str13)
                let name = decode_sjis(cur.read_cstr_bytes());
                self.call_script(&name)?;
            }
            0x03 => {
                // RetScript
                self.ret_script()?;
            }
            0x04 => {
                // GotoLabel(u16)
                let lid = cur.read_u16() as usize;
                self.goto_label(lid)?;
            }
            0x05 => {
                // CallLabel(u16)
                let lid = cur.read_u16() as usize;
                if self.label_stack.len() < 1024 {
                    self.label_stack.push(self.pc);
                }
                self.goto_label(lid)?;
            }
            0x06 => {
                // RetLabel
                if let Some(ret_pc) = self.label_stack.pop() {
                    self.pc = ret_pc;
                }
            }
            0x07 | 0x08 => {
                // SwitchGoto / SwitchCall: expr val, u8 cnt, u16[cnt]
                let raw_val = cur.read_expr_raw();
                let val = self.eval_expr(raw_val);
                let cnt = cur.read_u8() as usize;
                let mut targets = Vec::with_capacity(cnt);
                for _ in 0..cnt {
                    targets.push(cur.read_u16() as usize);
                }
                if val >= 0 && (val as usize) < cnt {
                    if insn.opcode == 0x08 && self.label_stack.len() < 1024 {
                        self.label_stack.push(self.pc);
                    }
                    self.goto_label(targets[val as usize])?;
                }
            }

            // === 分支选项 (0x13..0x1B) ===
            0x13 => {
                // SetChoiceColors: u8 win + 6*RGB(18B)
                let _win = cur.read_u8();
                for c in &mut self.choice_colors {
                    c[0] = cur.read_u8();
                    c[1] = cur.read_u8();
                    c[2] = cur.read_u8();
                }
            }
            0x15 => {
                // AddChoice: u8 win, u8 id, 4*expr(x,y,w,h), cstr
                let _win = cur.read_u8();
                let id = cur.read_u8();
                let x = self.eval_expr(cur.read_expr_raw());
                let y = self.eval_expr(cur.read_expr_raw());
                let w = self.eval_expr(cur.read_expr_raw());
                let h = self.eval_expr(cur.read_expr_raw());
                let raw_cstr = cur.read_cstr_bytes().to_vec();
                let text_jp = decode_sjis(&raw_cstr);
                let text_display = self.translate_plain_jp(&text_jp);
                self.choices.push(ChoiceItem {
                    id,
                    rect: [x, y, w, h],
                    text_jp,
                    text_display,
                    raw_cstr,
                });
            }
            0x16 => {
                // ChoiceWinShow / attr: u8 win, expr count_or_mode, u8 flag
                let _win = cur.read_u8();
                let _v = self.eval_expr(cur.read_expr_raw());
                let _f = cur.read_u8();
            }
            0x17 => {
                // ClearChoices: u8 win
                let _win = cur.read_u8();
                self.choices.clear();
                self.choice_visible = false;
                self.events.push_back(VmEvent::ChoicesUpdated {
                    visible: false,
                    items: Vec::new(),
                    colors: self.choice_colors,
                });
            }
            0x18 => {
                // ExecChoice: u8 win, u16 var_id, u8 mode
                let win_id = cur.read_u8();
                let var_id = cur.read_u16();
                let mode = cur.read_u8();
                // mode == 2 (如 LOAD.ISF) 仅初始化/清空选项态而不阻塞；有已注册选项时阻塞等待选择
                if !self.choices.is_empty() && (mode & 3) != 0 {
                    self.choice_visible = true;
                    // 遇分支选项自动停止快进，并通知前端同步关闭「快进●」指示灯
                    let prev_auto = self.auto_mode;
                    let prev_skip = self.skip_mode;
                    self.skip_mode = false;
                    self.emit_playback_mode_if_changed(prev_auto, prev_skip);
                    self.emit_choices_updated();
                    self.wait_state = WaitState::Choice { var_id, win_id };
                }
            }
            0x1A | 0x1B => {
                // ChoiceWinAttr / ChoiceWinPos (无参重置/布局收口)
            }

            // === 文本框 (0x20..0x2B, 0xD6, 0xF8, 0xF9) ===
            0x20 => {
                // SetTextWinPos: u8 win, 4*expr(x,y,w,h), u8 flag
                let _win = cur.read_u8();
                let x = self.eval_expr(cur.read_expr_raw());
                let y = self.eval_expr(cur.read_expr_raw());
                let w = self.eval_expr(cur.read_expr_raw());
                let h = self.eval_expr(cur.read_expr_raw());
                let _flag = cur.read_u8();
                self.layout.set_window_pos(x, y, w, h);
            }
            0x21 => {
                // SetTextWinSkin: u8 win, u8 mode, str28 ggd...
                let _win = cur.read_u8();
                let _mode = cur.read_u8();
                let skin = decode_sjis(cur.read_cstr_bytes());
                if !skin.is_empty() {
                    self.layout.skin_name = skin;
                }
            }
            0x23 => {
                // TextWinSetStyle: u8 win, expr, expr, u8
                let _win = cur.read_u8();
                let _a = self.eval_expr(cur.read_expr_raw());
                let _b = self.eval_expr(cur.read_expr_raw());
                let _c = cur.read_u8();
            }
            0x25 => {
                // DefineCharName: u8 win, u8 char_id, remaining bytes (可无末尾 NUL)
                let _win = cur.read_u8();
                let char_id = cur.read_u8();
                let raw_name = cur.rest();
                let trimmed = raw_name
                    .iter()
                    .position(|&b| b == 0)
                    .map(|p| &raw_name[..p])
                    .unwrap_or(raw_name);
                let name_jp = decode_sjis(trimmed);
                self.layout.define_char_name(char_id, name_jp);
            }
            0x26 => {
                // TextWinShow / Hide: u8 win, expr mode
                let _win = cur.read_u8();
                let mode = self.eval_expr(cur.read_expr_raw());
                self.layout.visible = mode != 0;
                self.emit_text_updated();
            }
            0x27 => {
                // SetTextFontSize: u8 win, expr px
                let _win = cur.read_u8();
                let px = self.eval_expr(cur.read_expr_raw());
                self.layout.set_font_size(px);
            }
            0x29 => {
                // TextWinClear: u8 win
                let _win = cur.read_u8();
                self.layout.clear_text();
                self.emit_text_updated();
            }
            0x2A => {
                // TextWinHide / Reset: u8 win
                let _win = cur.read_u8();
                self.layout.visible = false;
                self.layout.clear_text();
                self.emit_text_updated();
            }
            0x2B => {
                // PrintText: u8 win, u8[] text_stream
                let _win = cur.read_u8();
                let stream = cur.rest().to_vec();
                let vars_snapshot = self.vars.clone();
                let lang = self.vfs.language();
                let tokens = TextLayoutEngine::parse_text_stream_with_tail(
                    &stream,
                    &post_tail,
                    |vid| vars_snapshot.get(vid as usize).copied().unwrap_or(0),
                );
                self.layout.visible = true;
                self.layout.push_print_text(
                    tokens,
                    lang,
                    self.i18n.as_ref(),
                    self.current_voice.clone(),
                    self.skip_mode,
                );
                self.layout.waiting_click = true;
                self.auto_elapsed_ms = 0;
                // 标记当前句已读位（按脚本名+PC 哈希映射至 30,001 位已读位图，同步 Bit-RLE 持久化）
                let read_idx = self.calc_read_bit_index(insn.offset);
                let already_read = self.read_bits.get(read_idx).copied().unwrap_or(false);
                if read_idx < self.read_bits.len() && !already_read {
                    self.read_bits[read_idx] = true;
                    self.read_bits_dirty = true;
                }
                // 若处于“仅既读快进”且本句尚未读过，自动停快进防跳过新剧情并同步 HUD 指示灯
                if self.skip_mode && self.read_skip_only && !already_read {
                    let prev_auto = self.auto_mode;
                    let prev_skip = self.skip_mode;
                    self.skip_mode = false;
                    self.emit_playback_mode_if_changed(prev_auto, prev_skip);
                }
                self.emit_text_updated();
                self.wait_state = WaitState::TextClick;
            }
            0xD6 => {
                // DualSpeech: u8 win, u8 sub(1=预约轨1, 2=预约轨2, 0=提交并发)
                let _win = cur.read_u8();
                let sub = cur.read_u8();
                let stream = cur.rest().to_vec();
                let vars_snapshot = self.vars.clone();
                let lang = self.vfs.language();
                match sub {
                    1 | 2 => {
                        let tokens = TextLayoutEngine::parse_text_stream_with_tail(
                            &stream,
                            &post_tail,
                            |vid| vars_snapshot.get(vid as usize).copied().unwrap_or(0),
                        );
                        self.layout.stage_dual_speech(sub, tokens);
                    }
                    0 => {
                        self.layout.visible = true;
                        self.layout.commit_dual_speech(
                            lang,
                            self.i18n.as_ref(),
                            self.current_voice.clone(),
                            self.skip_mode,
                        );
                        self.layout.waiting_click = true;
                        self.auto_elapsed_ms = 0;
                        self.emit_text_updated();
                        self.wait_state = WaitState::TextClick;
                    }
                    _ => {}
                }
            }
            0xF8 => {
                // SetTextShadow: u8 win, u8 mode
                let _win = cur.read_u8();
                self.layout.shadow_mode = cur.read_u8();
            }
            0xF9 => {
                // SetTextColor: u8 win, u8 slot(0..2), u8 r, u8 g, u8 b
                let _win = cur.read_u8();
                let slot = cur.read_u8() as usize;
                let r = cur.read_u8();
                let g = cur.read_u8();
                let b = cur.read_u8();
                if slot < 3 {
                    self.layout.colors[slot] = TextRgb { r, g, b };
                }
            }

            // === 标志位 (0x30..0x3B) ===
            0x30 => {
                // AllocFlags: u16 max_id
                let max_id = cur.read_u16() as usize;
                if self.flags.len() <= max_id {
                    self.flags.resize(max_id + 1, false);
                }
            }
            0x31 => {
                // SetFlag: u16 flag_id, u8 val
                let fid = cur.read_u16() as usize;
                let val = cur.read_u8() != 0;
                self.set_flag(fid, val);
            }
            0x32 => {
                // FillFlags: u16 start, u16 end, u8 val
                let s = cur.read_u16() as usize;
                let e = cur.read_u16() as usize;
                let val = cur.read_u8() != 0;
                for fid in s..=e {
                    self.set_flag(fid, val);
                }
            }
            0x33 => {
                // JmpIfFlagOne: u16 flag_id, u16 label_id (实证 START.ISF @071B/@09B9: Flag!=0 时跳转)
                let fid = cur.read_u16() as usize;
                let lid = cur.read_u16() as usize;
                if self.get_flag(fid) {
                    self.goto_label(lid)?;
                }
            }
            0x3B => {
                // JmpIfFlagZero: u16 flag_id, u16 label_id (实证 START.ISF @0A40: Flag==0 时跳转)
                let fid = cur.read_u16() as usize;
                let lid = cur.read_u16() as usize;
                if !self.get_flag(fid) {
                    self.goto_label(lid)?;
                }
            }
            0x37 => {
                // SysConfigSet: expr key, expr val
                let k = self.eval_expr(cur.read_expr_raw());
                let v = self.eval_expr(cur.read_expr_raw());
                if (0..32).contains(&k) {
                    self.sys_config[k as usize] = (v & 0xFF) as u8;
                }
            }
            0x3A => {
                // JmpIfSysState: u8 state_id, u8 expected, u16 label_id
                let state_id = cur.read_u8();
                let expected = cur.read_u8();
                let lid = cur.read_u16() as usize;
                let matched = self.eval_sys_state_3a(state_id, expected);
                if matched {
                    self.goto_label(lid)?;
                }
            }

            // === 变量与全局存档 (0x40..0x4B) ===
            0x40 => {
                // AllocVars: u16 max_id
                let max_id = cur.read_u16() as usize;
                if self.vars.len() <= max_id {
                    self.vars.resize(max_id + 1, 0);
                }
            }
            0x44 => {
                // VarCalc: u16 dst, loop { u8 op; if op==5 break; expr rhs }
                // 严格支持乘除优先（先算 * / % 再合 + -）
                let dst = cur.read_u16() as usize;
                let mut terms: Vec<(u8, i32)> = Vec::new();
                while cur.remaining() > 0 {
                    let op = cur.read_u8();
                    if op == 0x05 {
                        break;
                    }
                    let rhs = self.eval_expr(cur.read_expr_raw());
                    terms.push((op, rhs));
                }
                let result = eval_var_calc(&terms);
                self.set_var(dst, result);
            }
            0x45 => {
                // FillVars: u16 start, u16 end, expr val
                let s = cur.read_u16() as usize;
                let e = cur.read_u16() as usize;
                let val = self.eval_expr(cur.read_expr_raw());
                for vid in s..=e {
                    self.set_var(vid, val);
                }
            }
            0x47 => {
                // VarIf: AND 链比较 (expr lhs, u8 cmp, expr rhs, u8 act)
                // act == 0x00 -> goto u16 label; act == 0x01 -> set u16 var = expr; act == 0x02 -> AND 继续; 0xFF -> 结束
                let mut cond_ok = true;
                let mut jumped = false;
                while cur.remaining() >= 9 {
                    let lhs = self.eval_expr(cur.read_expr_raw());
                    let cmp = cur.read_u8();
                    let rhs = self.eval_expr(cur.read_expr_raw());
                    let ok = match cmp {
                        0 => lhs == rhs,
                        1 => lhs < rhs,
                        2 => lhs <= rhs,
                        3 => lhs > rhs,
                        4 => lhs >= rhs,
                        5 => lhs != rhs,
                        _ => false,
                    };
                    cond_ok = cond_ok && ok;
                    let act = cur.read_u8();
                    match act {
                        0x00 => {
                            let lid = cur.read_u16() as usize;
                            if cond_ok {
                                self.goto_label(lid)?;
                                jumped = true;
                                break;
                            }
                            // 读取结尾 0xFF 或继续下一分支
                            if cur.remaining() > 0 && cur.rest()[0] == 0xFF {
                                cur.read_u8();
                                break;
                            }
                            cond_ok = true;
                        }
                        0x01 => {
                            let dst = cur.read_u16() as usize;
                            let val = self.eval_expr(cur.read_expr_raw());
                            if cond_ok {
                                self.set_var(dst, val);
                            }
                            if cur.remaining() > 0 && cur.rest()[0] == 0xFF {
                                cur.read_u8();
                                break;
                            }
                            cond_ok = true;
                        }
                        0x02 => {
                            // AND 链继续读取下一组比较
                        }
                        0xFF => break,
                        _ => break,
                    }
                }
                let _ = jumped;
            }
            0x48 => {
                // InitGlobalSav: u16 gflags, u16 gvars
                let gf = cur.read_u16() as usize;
                let gv = cur.read_u16() as usize;
                self.save_file.ensure_global_flags(gf);
                self.save_file.ensure_global_vars(gv);
            }
            0x49 => {
                // SaveGlobal: expr sav_idx, expr vm_idx, expr cnt, u8 type(0=flag,1=var)
                let sav_idx = self.eval_expr(cur.read_expr_raw()).max(0) as usize;
                let vm_idx = self.eval_expr(cur.read_expr_raw()).max(0) as usize;
                let cnt = self.eval_expr(cur.read_expr_raw()).max(0) as usize;
                let kind = cur.read_u8();
                if kind == 0 {
                    self.save_file.ensure_global_flags(sav_idx + cnt);
                    for i in 0..cnt {
                        self.save_file.global_flags[sav_idx + i] = self.get_flag(vm_idx + i);
                    }
                } else {
                    self.save_file.ensure_global_vars(sav_idx + cnt);
                    for i in 0..cnt {
                        self.save_file.global_vars[sav_idx + i] = self.get_var(vm_idx + i);
                    }
                }
                if self.read_bits_dirty {
                    self.save_file.ensure_read_bitmap(self.read_bits.len());
                    for (i, &b) in self.read_bits.iter().enumerate() {
                        self.save_file.read_bitmap[i] = b;
                    }
                }
                let sav_path = self.save_dir.join("KIZUNAR.SAV");
                if self.save_file.save_atomic(&sav_path).is_ok() {
                    self.read_bits_dirty = false;
                }
            }
            0x4A => {
                // LoadGlobal: expr sav_idx, expr vm_idx, expr cnt, u8 type(0=flag,1=var)
                let sav_idx = self.eval_expr(cur.read_expr_raw()).max(0) as usize;
                let vm_idx = self.eval_expr(cur.read_expr_raw()).max(0) as usize;
                let cnt = self.eval_expr(cur.read_expr_raw()).max(0) as usize;
                let kind = cur.read_u8();
                if kind == 0 {
                    self.save_file.ensure_global_flags(sav_idx + cnt);
                    for i in 0..cnt {
                        let f = self.save_file.global_flags[sav_idx + i];
                        self.set_flag(vm_idx + i, f);
                    }
                } else {
                    self.save_file.ensure_global_vars(sav_idx + cnt);
                    for i in 0..cnt {
                        let v = self.save_file.global_vars[sav_idx + i];
                        self.set_var(vm_idx + i, v);
                    }
                }
            }
            0x4B => {
                // GetSysStateVar: u16 dst_var, u8 state_id
                let dst_var = cur.read_u16() as usize;
                let state_id = cur.read_u8();
                let val = self.eval_sys_state_4b(dst_var, state_id);
                self.set_var(dst_var, val);
            }

            // === 图形、离屏 Surface、28 种转场、遮罩与震动 (0x50..0x63) ===
            0x50 => {
                // CreateSurface: expr id, expr w, expr h
                let id = self.eval_expr(cur.read_expr_raw()).max(0) as usize;
                let w = self.eval_expr(cur.read_expr_raw()).max(1) as u32;
                let h = self.eval_expr(cur.read_expr_raw()).max(1) as u32;
                self.surfaces.create_surface(id, w, h);
            }
            0x51 => {
                // SetDisplaySurf: expr id, expr vx, expr vy
                let id = self.eval_expr(cur.read_expr_raw()).max(0) as usize;
                let vx = self.eval_expr(cur.read_expr_raw());
                let vy = self.eval_expr(cur.read_expr_raw());
                self.surfaces.set_display_surface(id, vx, vy);
                if let Some(s) = self.surfaces.get(id) {
                    if s.width > VIEW_W || s.height > VIEW_H {
                        // 大画布卷屏仅推 DisplayViewportMoved，避免同帧 DisplayFrameUpdated 重置 Shader UV
                        self.events.push_back(VmEvent::DisplayViewportMoved {
                            surface_id: id,
                            vx,
                            vy,
                            surf_w: s.width,
                            surf_h: s.height,
                            surf_gen: s.generation,
                        });
                    } else {
                        self.events.push_back(VmEvent::DisplayFrameUpdated);
                    }
                } else {
                    self.events.push_back(VmEvent::DisplayFrameUpdated);
                }
            }
            0x53 => {
                // FillSurface: expr id, u8 r, u8 g, u8 b
                let id = self.eval_expr(cur.read_expr_raw()).max(0) as usize;
                let r = cur.read_u8();
                let g = cur.read_u8();
                let b = cur.read_u8();
                self.surfaces.fill_surface(id, r, g, b);
                if id == self.surfaces.display_surface_id() {
                    self.events.push_back(VmEvent::DisplayFrameUpdated);
                }
            }
            0x55 => {
                // FadeToColor: expr ms, u8 r, u8 g, u8 b, u8 wait
                let ms = self.eval_expr(cur.read_expr_raw()).max(0) as u32;
                let r = cur.read_u8();
                let g = cur.read_u8();
                let b = cur.read_u8();
                let wait = cur.read_u8();
                if ms == 0 || self.skip_mode {
                    let did = self.surfaces.display_surface_id();
                    self.surfaces.fill_surface(did, r, g, b);
                    self.events.push_back(VmEvent::DisplayFrameUpdated);
                } else {
                    self.transition_from_rgba = self.surfaces.snapshot_display_rgba640x480();
                    self.transition_to_rgba =
                        RgbaImage::solid(VIEW_W, VIEW_H, r, g, b, 255).pixels;
                    let cmd = TransitionCommand {
                        raw_mode: 0x55,
                        kind: TransitionKind::FadeToColor { r, g, b },
                        backend: crate::gfx::TransitionBackend::GodotShader,
                        src_surface: self.surfaces.display_surface_id(),
                        src_rect: [0, 0, VIEW_W as i32, VIEW_H as i32],
                        dst_pos: [0, 0],
                        duration_ms: ms,
                        mask_name: None,
                    };
                    self.active_transition = Some(cmd.clone());
                    self.events.push_back(VmEvent::TransitionStarted(cmd));
                    if wait != 0 {
                        self.wait_state = WaitState::Transition {
                            duration_ms: ms,
                            elapsed_ms: 0,
                        };
                    } else {
                        self.finish_active_transition();
                    }
                }
            }
            0x56 => {
                // LoadGGD: expr surf_id, str28 filename
                let id = self.eval_expr(cur.read_expr_raw()).max(0) as usize;
                let filename = decode_sjis(cur.read_cstr_bytes());
                match self.load_image_cached(&filename) {
                    Ok(img) => {
                        self.surfaces
                            .load_ggd_to_surface(id, &img, Some(&filename));
                        if id == self.surfaces.display_surface_id() {
                            self.events.push_back(VmEvent::DisplayFrameUpdated);
                        }
                    }
                    Err(e) => {
                        // 原盘 8 个死分支缺图名（如 DAMMY.GG0 / BG07AA.GG0）安全容错不崩
                        self.events.push_back(VmEvent::Warning(e));
                    }
                }
            }
            0x57 => {
                // BlitOrTrans: u8 mode + 8..12 expr
                let mode = cur.read_u8();
                let mut args = Vec::with_capacity(12);
                while cur.remaining() >= 4 {
                    args.push(self.eval_expr(cur.read_expr_raw()));
                }
                self.exec_op57(mode, &args);
            }
            0x60 => {
                // MaskWipe: 5*expr(dir, src_surf, ms, inv, step), str13 bin_name
                let dir = self.eval_expr(cur.read_expr_raw());
                let src_surf = self.eval_expr(cur.read_expr_raw()).max(0) as usize;
                let ms = self.eval_expr(cur.read_expr_raw()).max(0) as u32;
                let inv = self.eval_expr(cur.read_expr_raw()) != 0;
                let step = self.eval_expr(cur.read_expr_raw());
                let bin_name = decode_sjis(cur.read_cstr_bytes());

                if ms == 0 || self.skip_mode {
                    let did = self.surfaces.display_surface_id();
                    self.surfaces.blit_offscreen(
                        src_surf,
                        0,
                        0,
                        VIEW_W as i32,
                        VIEW_H as i32,
                        did,
                        0,
                        0,
                        BlitMode::OpaqueCopy,
                    );
                    self.events.push_back(VmEvent::DisplayFrameUpdated);
                } else {
                    self.transition_from_rgba = self.surfaces.snapshot_display_rgba640x480();
                    self.transition_to_rgba = self.snapshot_surface_640x480(src_surf, 0, 0);
                    self.active_mask = self.load_mask_cached(&bin_name).ok();
                    let cmd = TransitionCommand {
                        raw_mode: 0x60,
                        kind: TransitionKind::MaskWipe {
                            direction: dir,
                            invert: inv,
                            step,
                        },
                        backend: crate::gfx::TransitionBackend::GodotShader,
                        src_surface: src_surf,
                        src_rect: [0, 0, VIEW_W as i32, VIEW_H as i32],
                        dst_pos: [0, 0],
                        duration_ms: ms,
                        mask_name: Some(bin_name),
                    };
                    self.active_transition = Some(cmd.clone());
                    self.events.push_back(VmEvent::TransitionStarted(cmd));
                    self.wait_state = WaitState::Transition {
                        duration_ms: ms,
                        elapsed_ms: 0,
                    };
                }
            }
            0x63 => {
                // ScreenShake: u16 cnt, u8 ax, u8 ay, expr interval_ms
                let count = cur.read_u16();
                let amp_x = cur.read_u8();
                let amp_y = cur.read_u8();
                let interval_ms = self.eval_expr(cur.read_expr_raw()).max(16) as u32;
                self.events.push_back(VmEvent::ScreenShake {
                    count,
                    amp_x,
                    amp_y,
                    interval_ms,
                });
            }

            // === 音频 (0x70..0x7F) ===
            0x70 => {
                // BgmPlay: str13 file (如 02.wav -> WMSC 内 02.OGG), u8 loop_flag
                let file = decode_sjis(cur.read_cstr_bytes());
                let looping = cur.read_u8() != 0;
                self.current_bgm = Some(file.clone());
                self.events.push_back(VmEvent::BgmPlay {
                    name: file,
                    looping,
                });
            }
            0x71 => {
                // BgmStop: u8 mode, expr fade_ms
                let _mode = cur.read_u8();
                let fade_ms = self.eval_expr(cur.read_expr_raw()).max(0) as u32;
                self.current_bgm = None;
                self.events.push_back(VmEvent::BgmStop { fade_ms });
            }
            0x72 => {
                // BgmFade: expr fade_ms
                let fade_ms = self.eval_expr(cur.read_expr_raw()).max(0) as u32;
                self.events.push_back(VmEvent::BgmFade {
                    target_vol: 0,
                    fade_ms,
                });
            }
            0x73 => {
                // BgmStopImmediate (无参)
                self.current_bgm = None;
                self.events.push_back(VmEvent::BgmStop { fade_ms: 0 });
            }
            0x74 => {
                // SeLoad: str13 file, expr ch
                let file = decode_sjis(cur.read_cstr_bytes());
                let ch = self.eval_expr(cur.read_expr_raw()).clamp(0, 31) as usize;
                self.se_loaded[ch] = Some(file);
            }
            0x75 => {
                // SePlay: expr ch, expr mode
                let ch = self.eval_expr(cur.read_expr_raw()).clamp(0, 31) as usize;
                let mode = self.eval_expr(cur.read_expr_raw());
                if let Some(name) = self.se_loaded[ch].clone() {
                    self.events.push_back(VmEvent::SePlay {
                        channel: ch,
                        name,
                        looping: (mode & 1) != 0,
                    });
                }
            }
            0x76 => {
                // SeStop: expr ch
                let ch = self.eval_expr(cur.read_expr_raw()).clamp(0, 31) as usize;
                self.events.push_back(VmEvent::SeStop {
                    channel: ch,
                    fade_ms: 0,
                });
            }
            0x77 => {
                // VoiceMode: u8 mode
                let _mode = cur.read_u8();
            }
            0x78 => {
                // VoicePlay: str13 file (如 ONK0001 -> VOICE1/VOICE2 内 ONK0001.OGG)
                let file = decode_sjis(cur.read_cstr_bytes());
                if !file.is_empty() && !self.skip_mode {
                    self.current_voice = Some(file.clone());
                    self.voice_playing = true;
                    self.events.push_back(VmEvent::VoicePlay { name: file });
                }
            }
            0x79 => {
                // VoiceStop / Fade: expr ms
                let _ms = self.eval_expr(cur.read_expr_raw());
                self.voice_playing = false;
                self.current_voice = None;
                self.events.push_back(VmEvent::VoiceStop);
            }
            0x7B => {
                // SeSetVol: expr ch, expr vol
                let _ch = self.eval_expr(cur.read_expr_raw());
                let _vol = self.eval_expr(cur.read_expr_raw());
            }
            0x7E => {
                // VoiceCheck: u8 ch, u16 dst_var
                let _ch = cur.read_u8();
                let dst = cur.read_u16() as usize;
                self.set_var(dst, if self.voice_playing { 1 } else { 0 });
            }
            0x7F => {
                // VoiceWait / Flush
                self.voice_playing = false;
            }

            // === 光标与 64 热区交互 (0x80..0x8F) ===
            0x80 => {
                // CursorLoad: u8 slot, str13 name (如 0, KA_TEXT)
                let _slot = cur.read_u8();
                let _name = decode_sjis(cur.read_cstr_bytes());
            }
            0x81 => {
                // CursorSelect: u8 slot
                let slot = cur.read_u8();
                self.current_cursor_slot = slot;
                self.events.push_back(VmEvent::CursorChanged(slot));
            }
            0x84 => {
                // HotspotAdd: u8 id, 4*expr(x1,y1,x2,y2), u8 attr, u16 label_id, 3*u8
                let id = (cur.read_u8() & 0x3F) as usize;
                let x1 = self.eval_expr(cur.read_expr_raw());
                let y1 = self.eval_expr(cur.read_expr_raw());
                let x2 = self.eval_expr(cur.read_expr_raw());
                let y2 = self.eval_expr(cur.read_expr_raw());
                let attr = cur.read_u8();
                let label_id = cur.read_u16();
                let e0 = cur.read_u8();
                let e1 = cur.read_u8();
                let e2 = cur.read_u8();
                if let Some(h) = self.hotspots.get_mut(id) {
                    h.x1 = x1;
                    h.y1 = y1;
                    h.x2 = x2;
                    h.y2 = y2;
                    h.attr = attr;
                    h.label_id = label_id;
                    h.extra = [e0, e1, e2];
                    h.enabled = true;
                }
            }
            0x85 => {
                // HotspotWait: u16 var_id, u16 var_event, u8 count, u8 flags
                let var_id = cur.read_u16();
                let var_event = cur.read_u16();
                let count = cur.read_u8();
                let flags = cur.read_u8();
                self.active_hotspot_count = count;
                let rects = self.hotspots[..(count as usize).min(64)]
                    .iter()
                    .map(|h| [h.x1, h.y1, (h.x2 - h.x1).max(0), (h.y2 - h.y1).max(0)])
                    .collect();
                self.events.push_back(VmEvent::HotspotsUpdated {
                    active_count: count,
                    rects,
                });
                if let Some((hid, ev)) = self.pending_hotspot_event.take() {
                    self.set_var(var_id as usize, hid);
                    self.set_var(var_event as usize, ev);
                } else {
                    self.wait_state = WaitState::Hotspot {
                        var_id,
                        var_event,
                        count,
                        flags,
                    };
                }
            }
            0x86 | 0x87 => {
                // InputFlush / WaitIdle (无参)
            }
            0x88 => {
                // HotspotNav: u8 id, 8*expr dirs
                let id = (cur.read_u8() & 0x3F) as usize;
                let mut dirs = [0i32; 8];
                for d in &mut dirs {
                    *d = self.eval_expr(cur.read_expr_raw());
                }
                if let Some(h) = self.hotspots.get_mut(id) {
                    h.nav = dirs;
                }
            }
            0x89 => {
                // HotspotFocus: expr id
                let id = (self.eval_expr(cur.read_expr_raw()) & 0x3F) as u8;
                self.hovered_hotspot = Some(id);
            }
            0x8F => {
                // HotspotClearAll (无参，清 64 热区)
                for h in &mut self.hotspots {
                    h.enabled = false;
                }
                self.active_hotspot_count = 0;
                self.hovered_hotspot = None;
                self.pressed_hotspot = None;
                self.events.push_back(VmEvent::HotspotsUpdated {
                    active_count: 0,
                    rects: Vec::new(),
                });
            }

            // === 回看 / 已读 / 系统弹窗 (0xA0..0xA6) ===
            0xA0 => {
                // BacklogClear
                self.layout.clear_backlog();
            }
            0xA1 => {
                // SetWindowBgColor: 6*u8
                let _ = cur.rest();
            }
            0xA5 => {
                // AllocReadFlags: u32 max_id
                let max_id = cur.read_u32() as usize;
                if self.read_bits.len() <= max_id {
                    self.read_bits.resize(max_id + 1, false);
                }
            }
            0xA6 => {
                // SysDialog: u8 dlg_type, u16 a, u16 b
                let dlg_type = cur.read_u8();
                let _a = cur.read_u16();
                let _b = cur.read_u16();
                // START.ISF @ 0x667 以 0x64(100) 初始化参数不阻塞；TITLE.ISF 等调用读档对话时通知前端
                if dlg_type != 0x64 {
                    self.events.push_back(VmEvent::OpenSystemDialog(dlg_type));
                    self.wait_state = WaitState::SystemDialog { dlg_type };
                }
            }

            // === 动态属性菜单 (0xE0..0xE5，对应 3 页设置的 オプション 与 ボイス設定 7 角色开关) ===
            0xE0 => {
                let page_id = cur.read_u8();
                let title_jp = decode_sjis(cur.read_cstr_bytes());
                let title_display = self.translate_plain_jp(&title_jp);
                if !self.dynamic_pages.iter().any(|p| p.page_id == page_id) {
                    self.dynamic_pages.push(DynamicMenuPage {
                        page_id,
                        title_jp,
                        title_display,
                        groups: Vec::new(),
                    });
                }
            }
            0xE1 => {
                let page_id = cur.read_u8();
                let group_id = cur.read_u8();
                let title_jp = decode_sjis(cur.read_cstr_bytes());
                let title_display = self.translate_plain_jp(&title_jp);
                if let Some(page) = self.dynamic_pages.iter_mut().find(|p| p.page_id == page_id) {
                    if !page.groups.iter().any(|g| g.group_id == group_id) {
                        page.groups.push(DynamicMenuGroup {
                            group_id,
                            title_jp,
                            title_display,
                            items: Vec::new(),
                        });
                    }
                }
            }
            0xE2 => {
                // MenuAddRadio: u8 page, u8 grp, u8 id, u16 var_id, str28 label
                let page_id = cur.read_u8();
                let group_id = cur.read_u8();
                let id = cur.read_u8();
                let var_id = cur.read_u16();
                let label_jp = decode_sjis(cur.read_cstr_bytes());
                let label_display = self.translate_plain_jp(&label_jp);
                if let Some(&saved_v) = self.settings.dynamic_vars.get(&var_id) {
                    self.set_var(var_id as usize, saved_v);
                }
                if let Some(grp) = self.find_dynamic_group_mut(page_id, group_id) {
                    let exists = grp.items.iter().any(|it| {
                        matches!(it, DynamicMenuControl::Radio { id: eid, var_id: ev, .. } if *eid == id && *ev == var_id)
                    });
                    if !exists {
                        grp.items.push(DynamicMenuControl::Radio {
                            id,
                            var_id,
                            label_jp,
                            label_display,
                        });
                    }
                }
            }
            0xE3 => {
                // MenuAddCheck: u8 page, u8 grp, u8 id, u16 flag_id, str28 label
                let page_id = cur.read_u8();
                let group_id = cur.read_u8();
                let id = cur.read_u8();
                let flag_id = cur.read_u16();
                let label_jp = decode_sjis(cur.read_cstr_bytes());
                let label_display = self.translate_plain_jp(&label_jp);
                // 若设置里尚无持久化值，默认开启角色语音
                let init_val = *self
                    .settings
                    .dynamic_flags
                    .entry(flag_id)
                    .or_insert(true);
                self.set_flag(flag_id as usize, init_val);
                if let Some(grp) = self.find_dynamic_group_mut(page_id, group_id) {
                    let exists = grp.items.iter().any(|it| {
                        matches!(it, DynamicMenuControl::Check { id: eid, flag_id: ef, .. } if *eid == id && *ef == flag_id)
                    });
                    if !exists {
                        grp.items.push(DynamicMenuControl::Check {
                            id,
                            flag_id,
                            label_jp,
                            label_display,
                        });
                    }
                }
            }
            0xE4 => {
                // MenuAddSlider: u8 page, u8 grp, u8 id, u8 pad, 3*cstr, u8, 3*expr, u8, u16, u16
                let page_id = cur.read_u8();
                let group_id = cur.read_u8();
                let id = cur.read_u8();
                let _pad = cur.read_u8();
                let label_jp = decode_sjis(cur.read_cstr_bytes());
                let min_label_jp = decode_sjis(cur.read_cstr_bytes());
                let max_label_jp = decode_sjis(cur.read_cstr_bytes());
                let _u = cur.read_u8();
                let min_val = self.eval_expr(cur.read_expr_raw());
                let max_val = self.eval_expr(cur.read_expr_raw());
                let default_val = self.eval_expr(cur.read_expr_raw());
                let _u2 = cur.read_u8();
                let var_id = cur.read_u16();
                let _var2 = cur.read_u16();
                let label_display = self.translate_plain_jp(&label_jp);
                let init_v = *self
                    .settings
                    .dynamic_vars
                    .entry(var_id)
                    .or_insert(default_val);
                self.set_var(var_id as usize, init_v);
                if let Some(grp) = self.find_dynamic_group_mut(page_id, group_id) {
                    let exists = grp.items.iter().any(|it| {
                        matches!(it, DynamicMenuControl::Slider { id: eid, var_id: ev, .. } if *eid == id && *ev == var_id)
                    });
                    if !exists {
                        grp.items.push(DynamicMenuControl::Slider {
                            id,
                            var_id,
                            label_jp,
                            label_display,
                            min_label_jp,
                            max_label_jp,
                            min_val,
                            max_val,
                            default_val,
                        });
                    }
                }
            }
            0xE5 => {
                // SysDialog/LoadDialog（TITLE.ISF L[47] `続きから` 以 mode=1 呼出原版读档弹窗）
                let mode = cur.read_u8();
                if mode == 1 || mode == 2 {
                    self.events.push_back(VmEvent::OpenSystemDialog(mode));
                    self.wait_state = WaitState::SystemDialog { dlg_type: mode };
                }
            }

            // === 封包切换、等待、影片、存读档控权与秒表 (0xF0..0xFC) ===
            0xF0 => {
                // SwitchArchive: u8 slot(0..5), str13 name (GGD<->GGD2, VOICE1<->VOICE2)
                let slot = cur.read_u8();
                let name = decode_sjis(cur.read_cstr_bytes());
                self.vfs.switch_archive(slot, &name);
            }
            0xF1 => {
                // WaitMs: expr ms
                let ms = self.eval_expr(cur.read_expr_raw()).max(0) as u32;
                if ms > 0 && !self.skip_mode {
                    self.wait_state = WaitState::TimerWait {
                        target_ms: ms,
                        elapsed_ms: 0,
                    };
                }
            }
            0xF2 => {
                // WaitTimerSync (无参)
            }
            0xF3 => {
                // PlayMovie: 4*expr(x,y,w,h), str13 filename
                let x = self.eval_expr(cur.read_expr_raw());
                let y = self.eval_expr(cur.read_expr_raw());
                let w = self.eval_expr(cur.read_expr_raw());
                let h = self.eval_expr(cur.read_expr_raw());
                let filename = decode_sjis(cur.read_cstr_bytes());
                // 快进模式下直接跳过影片，严禁推送 MoviePlay 导致过场视频盖在后续剧情与选项上！
                if !self.skip_mode {
                    let resolved_path = self
                        .vfs
                        .resolve_movie_path(&filename)
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_default();
                    self.events.push_back(VmEvent::MoviePlay {
                        rect: [x, y, w, h],
                        filename: filename.clone(),
                        resolved_path,
                    });
                    self.wait_state = WaitState::Movie { filename };
                }
            }
            0xF4 => {
                // SetSaveEnable: u8 enable (全盘 126,168 次)
                let en = cur.read_u8() != 0;
                if self.save_enabled != en {
                    self.save_enabled = en;
                    self.events.push_back(VmEvent::SaveEnableChanged(en));
                }
            }
            0xF5 => {
                // SetSkipEnable: u8 enable
                self.skip_enabled = cur.read_u8() != 0;
            }
            0xF7 => {
                // SetSaveTitle: cstr title
                let jp = decode_sjis(cur.read_cstr_bytes());
                self.current_save_title_jp = jp.clone();
                self.current_save_title_display = self.translate_plain_jp(&jp);
            }
            0xFA => {
                // TimerStart: expr init_ms
                self.stopwatch_ms = self.eval_expr(cur.read_expr_raw()).max(0) as u32;
                self.stopwatch_running = true;
            }
            0xFB => {
                // TimerStop
                self.stopwatch_running = false;
            }
            0xFC => {
                // TimerRead: u16 dst_var
                let dst = cur.read_u16() as usize;
                self.set_var(dst, self.stopwatch_ms as i32);
            }

            // === 70 条引擎已定义但本作频次为 0 的未用指令安全跳过 ===
            other => {
                self.events.push_back(VmEvent::Warning(format!(
                    "跳过未用 OpCode 0x{other:02X} @ {}+{:#X}",
                    self.current_script, insn.offset
                )));
            }
        }
        Ok(())
    }

    fn find_dynamic_group_mut(
        &mut self,
        page_id: u8,
        group_id: u8,
    ) -> Option<&mut DynamicMenuGroup> {
        self.dynamic_pages
            .iter_mut()
            .find(|p| p.page_id == page_id)?
            .groups
            .iter_mut()
            .find(|g| g.group_id == group_id)
    }

    /// 执行 `Op 0x57` 离屏 Blit (mode 0/1/20/21) 或 28 种主视口阻塞转场 (mode 2..19, 24..29)
    fn exec_op57(&mut self, mode: u8, args: &[i32]) {
        if args.len() < 7 {
            return;
        }
        let src_surf = args[0].max(0) as usize;
        match mode {
            0 | 1 | 20 | 21 | 22 | 23 => {
                // 离屏合成（按 KIZUNAR.EXE @0x439936 `lea ecx,[mode-1]` 精确对齐）：
                // - mode=0 / 22 / 23 -> 0x40CED0 (SRCCOPY 不透明覆盖拷贝，用于铺背景/菜单切片)
                // - mode=1           -> 0x40CFA0 (SRCAND+SRCPAINT 带 Alpha 透明掩码合成，用于人物立绘叠加)
                // - mode=20          -> 0x4133D0 (全局 Alpha 混合；<=0 跳过，>=255 走 OpaqueCopy)
                // - mode=21          -> 0x4135B0 (掩码+全局 Alpha 混合；<=0 跳过，>=255 走 AlphaMask)
                let sx = args[1];
                let sy = args[2];
                let w = args[3];
                let h = args[4];
                let dst_surf = args[5].max(0) as usize;
                let dx = args[6];
                let dy = args.get(7).copied().unwrap_or(0);
                let raw_alpha = args.get(8).copied().unwrap_or(255);
                let blit_mode = match mode {
                    0 | 22 | 23 => BlitMode::OpaqueCopy,
                    1 => BlitMode::AlphaMask,
                    20 => {
                        if raw_alpha <= 0 {
                            return;
                        } else if raw_alpha >= 255 {
                            BlitMode::OpaqueCopy
                        } else {
                            BlitMode::GlobalAlpha(raw_alpha as u8)
                        }
                    }
                    _ => {
                        if raw_alpha <= 0 {
                            return;
                        } else if raw_alpha >= 255 {
                            BlitMode::AlphaMask
                        } else {
                            BlitMode::MaskedGlobalAlpha(raw_alpha as u8)
                        }
                    }
                };
                self.surfaces
                    .blit_offscreen(src_surf, sx, sy, w, h, dst_surf, dx, dy, blit_mode);
                if dst_surf == self.surfaces.display_surface_id() {
                    self.events.push_back(VmEvent::DisplayFrameUpdated);
                }
            }
            _ => {
                // 28 种主视口转场：`[src, sx, sy, w, h, ms, dx, dy, extra...]`
                let sx = args[1];
                let sy = args[2];
                let w = args[3];
                let h = args[4];
                let ms = args[5].max(0) as u32;
                let dx = args[6];
                let dy = args.get(7).copied().unwrap_or(0);
                let extra = if args.len() > 8 { &args[8..] } else { &[] };
                let cmd = classify_op57_transition(
                    mode,
                    src_surf,
                    [sx, sy, w, h],
                    ms,
                    [dx, dy],
                    extra,
                );
                if ms == 0 || self.skip_mode {
                    let did = self.surfaces.display_surface_id();
                    self.surfaces.blit_offscreen(
                        src_surf,
                        sx,
                        sy,
                        w,
                        h,
                        did,
                        dx,
                        dy,
                        BlitMode::OpaqueCopy,
                    );
                    self.events.push_back(VmEvent::DisplayFrameUpdated);
                } else {
                    self.transition_from_rgba = self.surfaces.snapshot_display_rgba640x480();
                    self.transition_to_rgba = self.snapshot_partial_transition_target(
                        &self.transition_from_rgba,
                        src_surf,
                        sx,
                        sy,
                        w,
                        h,
                        dx,
                        dy,
                    );
                    self.active_transition = Some(cmd.clone());
                    self.events.push_back(VmEvent::TransitionStarted(cmd));
                    self.wait_state = WaitState::Transition {
                        duration_ms: ms,
                        elapsed_ms: 0,
                    };
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn snapshot_partial_transition_target(
        &self,
        base_rgba: &[u8],
        surf_id: usize,
        sx: i32,
        sy: i32,
        w: i32,
        h: i32,
        dx: i32,
        dy: i32,
    ) -> Vec<u8> {
        let mut out = base_rgba.to_vec();
        let Some(s) = self.surfaces.get(surf_id) else {
            return out;
        };
        let sw = s.width as i32;
        let sh = s.height as i32;
        for row in 0..h {
            let y_src = sy + row;
            let y_dst = dy + row;
            if y_src < 0 || y_src >= sh || y_dst < 0 || y_dst >= VIEW_H as i32 {
                continue;
            }
            for col in 0..w {
                let x_src = sx + col;
                let x_dst = dx + col;
                if x_src < 0 || x_src >= sw || x_dst < 0 || x_dst >= VIEW_W as i32 {
                    continue;
                }
                let si = ((y_src as usize) * (s.width as usize) + (x_src as usize)) * 4;
                let di = ((y_dst as usize) * (VIEW_W as usize) + (x_dst as usize)) * 4;
                out[di..di + 4].copy_from_slice(&s.pixels[si..si + 4]);
            }
        }
        out
    }

    fn snapshot_surface_640x480(&self, surf_id: usize, sx: i32, sy: i32) -> Vec<u8> {
        let mut out = vec![0u8; (VIEW_W * VIEW_H * 4) as usize];
        let Some(s) = self.surfaces.get(surf_id) else {
            return out;
        };
        let sw = s.width as i32;
        let sh = s.height as i32;
        for row in 0..VIEW_H as i32 {
            let y = sy + row;
            if y < 0 || y >= sh {
                continue;
            }
            for col in 0..VIEW_W as i32 {
                let x = sx + col;
                if x < 0 || x >= sw {
                    continue;
                }
                let si = ((y as usize) * (s.width as usize) + (x as usize)) * 4;
                let di = ((row as usize) * (VIEW_W as usize) + (col as usize)) * 4;
                out[di..di + 4].copy_from_slice(&s.pixels[si..si + 4]);
            }
        }
        out
    }

    fn eval_sys_state_3a(&self, state_id: u8, expected: u8) -> bool {
        match state_id {
            0..=7 => self.sys_config[state_id as usize] == expected,
            8 => {
                // BGM 是否正在播放（0=无/1=有）
                let playing = self.current_bgm.is_some() as u8;
                playing == expected
            }
            11 => {
                // 全屏标志
                let fs = (self.settings.raw_user_setup[0] != 0) as u8;
                fs == expected
            }
            12 => {
                // 快进态
                let sk = self.skip_mode as u8;
                sk == expected
            }
            14 => {
                // 音频通道状态（默认 3=空闲/未播放，避免 BGMLOAD 死循环）
                let st = if self.current_bgm.is_some() { 1 } else { 3 };
                st == expected
            }
            _ => self.sys_config.get(state_id as usize).copied().unwrap_or(0) == expected,
        }
    }

    fn eval_sys_state_4b(&self, _dst_var: usize, state_id: u8) -> i32 {
        match state_id {
            0 => if self.stopwatch_running { 0 } else { 1 },
            10 => if self.skip_mode { 1 } else { 0 },
            20 => 0, // 文本/语音同步状态
            _ => 0,
        }
    }
}

fn translate_plain_with(lang: Language, i18n: Option<&I18nIndex>, jp: &str) -> String {
    if lang == Language::Zh {
        if let Some(idx) = i18n {
            return idx.translate_plain(Language::Zh, jp);
        }
    }
    jp.to_string()
}

/// 1:1 复刻 KIZUNAR.EXE `0x00438790`（`Op 0x44 VarCalc`）乘除优先链式求值器：
/// 操作符：`0=+`, `1=-`, `2=*`, `3=/`, `4=%`, `5=结束`
fn eval_var_calc(terms: &[(u8, i32)]) -> i32 {
    let mut ebp: i32 = 0;
    let mut esi: i32 = 0;
    for (idx, &(op, val)) in terms.iter().enumerate() {
        let next_op = terms.get(idx + 1).map(|t| t.0).unwrap_or(5);
        if (next_op & 0x0F) >= 2 {
            match op {
                0 => esi = val,
                1 => esi = val.wrapping_neg(),
                2 => esi = esi.wrapping_mul(val),
                3 => {
                    if val != 0 {
                        esi = esi.wrapping_div(val);
                    } else {
                        esi = 0;
                    }
                }
                4 => {
                    if val != 0 {
                        esi = esi.wrapping_rem(val);
                    } else {
                        esi = 0;
                    }
                }
                _ => {}
            }
        } else {
            match op {
                0 => ebp = ebp.wrapping_add(val),
                1 => ebp = ebp.wrapping_sub(val),
                2 => {
                    ebp = ebp.wrapping_add(esi.wrapping_mul(val));
                    esi = 0;
                }
                3 => {
                    if val != 0 {
                        ebp = ebp.wrapping_add(esi.wrapping_div(val));
                    }
                    esi = 0;
                }
                4 => {
                    if val != 0 {
                        ebp = ebp.wrapping_add(esi.wrapping_rem(val));
                    }
                    esi = 0;
                }
                _ => {}
            }
        }
    }
    ebp.wrapping_add(esi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_var_calc_precedence() {
        // +2 + 3 * 4 - 10 / 2 = 2 + 12 - 5 = 9
        let terms = vec![(0, 2), (0, 3), (2, 4), (1, 10), (3, 2)];
        assert_eq!(eval_var_calc(&terms), 9);
        // -5 * 3 + 20 = 5
        let terms2 = vec![(1, 5), (2, 3), (0, 20)];
        assert_eq!(eval_var_calc(&terms2), 5);
    }
}
