//! 纯 ADV 文本流状态机与精确坐标排版引擎
//!
//! 严格还原原盘 `KA_M.GG2` 底框与反汇编几何实证：
//! - 对话框底图：`KA_M.GG2` (`552×152`) 锚定 `(44, 320)`
//! - 文字有效绘制区：`(60, 336)`，尺寸 `536×136`
//! - 基准字号：`20px`，支持 `Op 0x27` 动态字号 `10..50px`，行距 `font_size + 4`
//! - 人名 `0x04 <char_id>` 内联绘制并设悬挂缩进，5 行硬翻页
//! - 512 行环形 Backlog
//! - `Op 0xD6` 双人同时抢话并发打字数据协议：左右/上下双轨独立打字推进，点击跳过双轨原子齐显
//! - 保留原始日文段与 32B 上下文尾字节，支持运行期中/日实时热切并立即重算全部当前行块坐标！

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::i18n::{normalize_glyph_symbols, I18nIndex, Language};

/// 默认底框与有效文字区几何常量（严格左上角原点）
pub const TEXT_BOX_X: i32 = 44;
pub const TEXT_BOX_Y: i32 = 320;
pub const TEXT_BOX_W: i32 = 552;
pub const TEXT_BOX_H: i32 = 152;

pub const TEXT_AREA_X: i32 = 60;
pub const TEXT_AREA_Y: i32 = 336;
pub const TEXT_AREA_W: i32 = 536;
pub const TEXT_AREA_H: i32 = 136;

/// 512 行环形回看记录上限
pub const BACKLOG_CAPACITY: usize = 512;

/// 文本颜色（RGB）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Default for TextRgb {
    fn default() -> Self {
        Self {
            r: 255,
            g: 255,
            b: 255,
        }
    }
}

/// 精确计算后的单个渲染行块（直接推给 Godot 绘制，消灭 RichTextLabel 基线/缩进漂移）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutLine {
    /// 所属轨道（0 = 普通单轨 / 双轨轨 1；1 = 双轨轨 2）
    pub track: u8,
    /// 行起点 X 像素坐标（相对 640×480 左上角，已计入悬挂缩进）
    pub x: i32,
    /// 行顶部 Y 像素坐标（相对 640×480 左上角）
    pub y: i32,
    /// 字号（像素高度，10..=50）
    pub font_size: u16,
    /// 悬挂缩进 X（像素）
    pub indent_x: i32,
    /// 前景色 RGB
    pub color: TextRgb,
    /// 阴影色 RGB
    pub shadow_color: TextRgb,
    /// 阴影模式（`Op 0xF8`）
    pub shadow_mode: u8,
    /// 该行完整字符文本（用于全显）
    pub text: String,
    /// 该行当前打字机可见字符数（按 `char` 计）
    pub visible_chars: usize,
}

/// 文本流解析后的结构化 Token（保留原文与上下文尾字节，用于语言实时热切重排版）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TextStreamToken {
    /// `0x00`: 重置悬挂缩进
    ResetIndent,
    /// `0x02`: 页内等待点击（不换行、不清页）
    WaitClickInline,
    /// `0x03`: 清页并重置光标至左上角
    ClearPage,
    /// `0x04 <char_id>`: 内联绘制角色名并设悬挂缩进
    SpeakerName(u8),
    /// `0x06`: 显式换行
    NewLine,
    /// `0x0A`: 已格式化后的变量十进制字符串
    VarNumber(String),
    /// `0xFF`: 正文片段（保留日文原文 UTF-8 与紧随其后的最多 32B 原始尾字节用于 CTX 查译）
    TextRun {
        jp_utf8: String,
        trailing_bytes: Vec<u8>,
    },
}

/// 单条 Backlog 回看记录（支持语言热切实时切回中/日）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BacklogEntry {
    pub speaker_id: Option<u8>,
    pub speaker_jp: String,
    pub speaker_display: String,
    pub text_jp: String,
    pub text_display: String,
    pub trailing_bytes: Vec<u8>,
    pub voice_file: Option<String>,
}

/// 单条文本轨状态（普通模式仅用 track 0；`Op 0xD6` 双人抢话同时驱动 track 0 与 track 1）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpeechTrackState {
    pub raw_tokens: Vec<TextStreamToken>,
    pub lines: Vec<LayoutLine>,
    pub total_chars: usize,
    pub revealed_chars: usize,
    pub finished: bool,
}

/// 纯 ADV 文本排版引擎与 512 行 Backlog 状态机
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextLayoutEngine {
    /// 对话框区域（默认 44, 320, 552, 152）
    pub box_rect: [i32; 4],
    /// 文字有效绘制区（默认 60, 336, 536, 136）
    pub area_rect: [i32; 4],
    /// 底图皮肤名（默认 KA_M.GG2）
    pub skin_name: String,
    /// 是否可见
    pub visible: bool,
    /// 当前字号（默认 20px，合法范围 10..=50）
    pub font_size: u16,
    /// 逐字速度（字符/秒；0 表示瞬显）
    pub chars_per_sec: f32,
    /// 3 槽文字色：0=未读前景色，1=阴影色，2=已读/辅助色
    pub colors: [TextRgb; 3],
    /// 描边/阴影模式（`Op 0xF8`）
    pub shadow_mode: u8,
    /// 说话人名称表（`Op 0x25` 注册的 100 名角色日文原名）
    pub char_names_jp: Vec<String>,
    /// 主对话轨（普通 `0x2B` 与双轨 `0xD6` 轨 1）
    pub primary_track: SpeechTrackState,
    /// 副对话轨（仅 `0xD6` 双人抢话轨 2 活跃时使用）
    pub secondary_track: SpeechTrackState,
    /// 是否正处于 `0xD6` 双轨并发输出模式
    pub dual_mode: bool,
    /// `0xD6 sub=1/2` 预约缓存
    pending_dual_1: Vec<TextStreamToken>,
    pending_dual_2: Vec<TextStreamToken>,
    /// 打字机小数时间累积（用于帧推进）
    char_accum_primary: f32,
    char_accum_secondary: f32,
    /// 是否开启 Backlog 记录
    pub backlog_enabled: bool,
    /// 512 行环形回看缓冲
    backlog: VecDeque<BacklogEntry>,
    /// 当前页面是否包含待等待点击标记
    pub waiting_click: bool,
}

impl Default for TextLayoutEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TextLayoutEngine {
    pub fn new() -> Self {
        Self {
            box_rect: [TEXT_BOX_X, TEXT_BOX_Y, TEXT_BOX_W, TEXT_BOX_H],
            area_rect: [TEXT_AREA_X, TEXT_AREA_Y, TEXT_AREA_W, TEXT_AREA_H],
            skin_name: "KA_M.GG2".to_string(),
            visible: false,
            font_size: 20,
            chars_per_sec: 45.0,
            colors: [
                TextRgb {
                    r: 255,
                    g: 255,
                    b: 255,
                },
                TextRgb {
                    r: 8,
                    g: 12,
                    b: 72,
                },
                TextRgb { r: 0, g: 0, b: 0 },
            ],
            shadow_mode: 5,
            char_names_jp: vec![String::new(); 256],
            primary_track: SpeechTrackState::default(),
            secondary_track: SpeechTrackState::default(),
            dual_mode: false,
            pending_dual_1: Vec::new(),
            pending_dual_2: Vec::new(),
            char_accum_primary: 0.0,
            char_accum_secondary: 0.0,
            backlog_enabled: true,
            backlog: VecDeque::with_capacity(BACKLOG_CAPACITY),
            waiting_click: false,
        }
    }

    /// `Op 0x20`: 设置对话框位置（并同步偏移文字有效区）
    pub fn set_window_pos(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let bw = if w > 0 { w } else { TEXT_BOX_W };
        let bh = if h > 0 { h } else { TEXT_BOX_H };
        self.box_rect = [x, y, bw, bh];
        self.area_rect = [x + 16, y + 16, (bw - 16).max(64), (bh - 16).max(32)];
    }

    /// `Op 0x25`: 注册角色原名
    pub fn define_char_name(&mut self, char_id: u8, jp_name: String) {
        self.char_names_jp[char_id as usize] = jp_name;
    }

    /// `Op 0x27`: 动态字号设定（夹逼 10..=50px）
    pub fn set_font_size(&mut self, px: i32) {
        self.font_size = px.clamp(10, 50) as u16;
    }

    /// `Op 0x29`: 清空当前对话框文字
    pub fn clear_text(&mut self) {
        self.primary_track = SpeechTrackState::default();
        self.secondary_track = SpeechTrackState::default();
        self.dual_mode = false;
        self.waiting_click = false;
        self.char_accum_primary = 0.0;
        self.char_accum_secondary = 0.0;
    }

    /// 清空 Backlog（`Op 0xA0`）
    pub fn clear_backlog(&mut self) {
        self.backlog.clear();
    }

    pub fn backlog(&self) -> &VecDeque<BacklogEntry> {
        &self.backlog
    }

    /// 将 `Op 0x2B` / `Op 0xD6` 原始字节流解析为结构化 Token 列表（无跨指令尾字节兼容包装）
    pub fn parse_text_stream<F>(
        raw: &[u8],
        read_var: F,
    ) -> Vec<TextStreamToken>
    where
        F: FnMut(u16) -> i32,
    {
        Self::parse_text_stream_with_tail(raw, &[], read_var)
    }

    /// 将 `Op 0x2B` / `Op 0xD6` 原始字节流解析为结构化 Token 列表（携带紧随其后的原始脚本字节码 `post_tail` 补满 32B 上下文键，100% 对齐 kzn_sc.dll 内存查表）
    pub fn parse_text_stream_with_tail<F>(
        raw: &[u8],
        post_tail: &[u8],
        mut read_var: F,
    ) -> Vec<TextStreamToken>
    where
        F: FnMut(u16) -> i32,
    {
        let collect_trail = |pos: usize| -> Vec<u8> {
            let mut v = Vec::with_capacity(32);
            let avail = (raw.len().saturating_sub(pos)).min(32);
            v.extend_from_slice(&raw[pos..pos + avail]);
            if v.len() < 32 && !post_tail.is_empty() {
                let need = (32 - v.len()).min(post_tail.len());
                v.extend_from_slice(&post_tail[..need]);
            }
            v
        };
        let mut tokens = Vec::new();
        let mut i = 0usize;
        while i < raw.len() {
            let code = raw[i];
            i += 1;
            match code {
                0x00 => tokens.push(TextStreamToken::ResetIndent),
                0x01 => {
                    // slot, R, G, B (4B)
                    i = (i + 4).min(raw.len());
                }
                0x02 => tokens.push(TextStreamToken::WaitClickInline),
                0x03 => tokens.push(TextStreamToken::ClearPage),
                0x04 => {
                    if i < raw.len() {
                        tokens.push(TextStreamToken::SpeakerName(raw[i]));
                        i += 1;
                    }
                }
                0x05 => break,
                0x06 => tokens.push(TextStreamToken::NewLine),
                0x07 => {
                    i = (i + 1).min(raw.len());
                }
                0x08 => {
                    i = (i + 4).min(raw.len());
                }
                0x09 => {
                    if i < raw.len() {
                        tokens.push(TextStreamToken::SpeakerName(raw[i]));
                        i += 1;
                    }
                }
                0x0A => {
                    if i + 4 <= raw.len() {
                        let var_id = u16::from_le_bytes([raw[i], raw[i + 1]]);
                        let _pad = raw[i + 2];
                        let width = raw[i + 3] as usize;
                        i += 4;
                        let val = read_var(var_id);
                        let s = if width > 0 {
                            format!("{:0width$}", val, width = width)
                        } else {
                            val.to_string()
                        };
                        tokens.push(TextStreamToken::VarNumber(s));
                    } else {
                        break;
                    }
                }
                0x13 => {
                    while i < raw.len() && raw[i] != 0 {
                        i += 1;
                    }
                    if i < raw.len() {
                        i += 1;
                    }
                }
                0xFF => {
                    let start = i;
                    while i < raw.len() && raw[i] != 0 {
                        i += 1;
                    }
                    let text_bytes = &raw[start..i];
                    // 上下文尾字节：从 NUL 字节起（含 NUL）精确 32B（不足时自动续接后续脚本字节码），严格匹配 kzn_sc.dll 哈希键
                    let trailing_bytes = collect_trail(i);
                    if i < raw.len() && raw[i] == 0 {
                        i += 1;
                    }
                    let jp_utf8 = decode_sjis(text_bytes);
                    tokens.push(TextStreamToken::TextRun {
                        jp_utf8,
                        trailing_bytes,
                    });
                }
                _ => {
                    // 容错：极少数（如 SNR01/SNR09 中 18 条）无 0xFF 引导直接裸 SJIS 字节流
                    let start = i - 1;
                    while i < raw.len() && raw[i] != 0 {
                        i += 1;
                    }
                    let text_bytes = &raw[start..i];
                    let trailing_bytes = collect_trail(i);
                    if i < raw.len() && raw[i] == 0 {
                        i += 1;
                    }
                    let jp_utf8 = decode_sjis(text_bytes);
                    tokens.push(TextStreamToken::TextRun {
                        jp_utf8,
                        trailing_bytes,
                    });
                }
            }
        }
        tokens
    }

    /// 推送普通 `Op 0x2B` 对话流并立即完成精确排版
    pub fn push_print_text(
        &mut self,
        tokens: Vec<TextStreamToken>,
        lang: Language,
        i18n: Option<&I18nIndex>,
        voice_file: Option<String>,
        instant: bool,
    ) {
        let has_clear = tokens
            .iter()
            .any(|t| matches!(t, TextStreamToken::ClearPage));
        if has_clear || self.dual_mode {
            self.primary_track.raw_tokens.clear();
            self.secondary_track = SpeechTrackState::default();
            self.dual_mode = false;
        }
        self.primary_track.raw_tokens.extend(tokens.clone());
        self.visible = true;
        self.relayout_current(lang, i18n, instant);
        self.record_backlog(&tokens, lang, i18n, voice_file);
        self.waiting_click = true;
    }

    /// 预约 `Op 0xD6 sub=1/2` 双轨抢话文本
    pub fn stage_dual_speech(&mut self, track_sub: u8, tokens: Vec<TextStreamToken>) {
        if track_sub == 1 {
            self.pending_dual_1 = tokens;
        } else if track_sub == 2 {
            self.pending_dual_2 = tokens;
        }
    }

    /// 提交 `Op 0xD6 sub=0` 双轨抢话并发排版（轨 1 上半区，轨 2 下半区，独立打字推进）
    pub fn commit_dual_speech(
        &mut self,
        lang: Language,
        i18n: Option<&I18nIndex>,
        voice_file: Option<String>,
        instant: bool,
    ) {
        self.dual_mode = true;
        self.visible = true;
        self.primary_track.raw_tokens = std::mem::take(&mut self.pending_dual_1);
        self.secondary_track.raw_tokens = std::mem::take(&mut self.pending_dual_2);
        self.char_accum_primary = 0.0;
        self.char_accum_secondary = 0.0;
        self.relayout_current(lang, i18n, instant);

        let t1 = self.primary_track.raw_tokens.clone();
        let t2 = self.secondary_track.raw_tokens.clone();
        self.record_backlog(&t1, lang, i18n, voice_file.clone());
        self.record_backlog(&t2, lang, i18n, None);
        self.waiting_click = true;
    }

    /// 实时双语热切：立刻按新语言重新翻译并重算当前对话框（单轨/双轨）与 Backlog 显示文本
    pub fn on_language_changed(&mut self, lang: Language, i18n: Option<&I18nIndex>) {
        // 保持当前打字完成度（若原本已全显则继续全显）
        let was_finished = self.is_reveal_complete();
        self.relayout_current(lang, i18n, was_finished);
        // 同步刷新 Backlog 显示文案
        for entry in self.backlog.iter_mut() {
            entry.speaker_display = translate_text(lang, i18n, &entry.speaker_jp, None);
            let trail = if entry.trailing_bytes.is_empty() {
                None
            } else {
                Some(entry.trailing_bytes.as_slice())
            };
            entry.text_display = translate_text(lang, i18n, &entry.text_jp, trail);
        }
    }

    /// 按 `dt_sec` 推进单轨/双轨打字机进度；返回是否有新字符出现
    pub fn advance_typewriter(&mut self, dt_sec: f32) -> bool {
        if self.chars_per_sec <= 0.0 {
            let changed = !self.is_reveal_complete();
            self.reveal_all_atomic();
            return changed;
        }
        let mut changed = false;
        if !self.primary_track.finished {
            self.char_accum_primary += dt_sec * self.chars_per_sec;
            let step = self.char_accum_primary as usize;
            if step > 0 {
                self.char_accum_primary -= step as f32;
                let new_vis = (self.primary_track.revealed_chars + step)
                    .min(self.primary_track.total_chars);
                if new_vis != self.primary_track.revealed_chars {
                    self.primary_track.revealed_chars = new_vis;
                    apply_visible_chars(&mut self.primary_track);
                    changed = true;
                }
            }
        }
        if self.dual_mode && !self.secondary_track.finished {
            self.char_accum_secondary += dt_sec * self.chars_per_sec;
            let step = self.char_accum_secondary as usize;
            if step > 0 {
                self.char_accum_secondary -= step as f32;
                let new_vis = (self.secondary_track.revealed_chars + step)
                    .min(self.secondary_track.total_chars);
                if new_vis != self.secondary_track.revealed_chars {
                    self.secondary_track.revealed_chars = new_vis;
                    apply_visible_chars(&mut self.secondary_track);
                    changed = true;
                }
            }
        }
        changed
    }

    /// 玩家点击跳过：单轨或 `0xD6` 双轨**原子齐显**！
    pub fn reveal_all_atomic(&mut self) {
        self.primary_track.revealed_chars = self.primary_track.total_chars;
        apply_visible_chars(&mut self.primary_track);
        if self.dual_mode {
            self.secondary_track.revealed_chars = self.secondary_track.total_chars;
            apply_visible_chars(&mut self.secondary_track);
        }
    }

    /// 当前单轨或双轨打字机是否全部显示完成
    pub fn is_reveal_complete(&self) -> bool {
        if self.dual_mode {
            self.primary_track.finished && self.secondary_track.finished
        } else {
            self.primary_track.finished
        }
    }

    /// 合并返回当前所有待渲染的精确坐标行块（含双轨）
    pub fn active_lines(&self) -> Vec<LayoutLine> {
        let mut out = self.primary_track.lines.clone();
        if self.dual_mode {
            out.extend(self.secondary_track.lines.iter().cloned());
        }
        out
    }

    /// 供冒烟测试与日志使用的当前可读文本摘要
    pub fn current_plain_text(&self) -> String {
        let mut parts = Vec::new();
        for l in &self.primary_track.lines {
            parts.push(l.text.as_str());
        }
        if self.dual_mode {
            parts.push(" / ");
            for l in &self.secondary_track.lines {
                parts.push(l.text.as_str());
            }
        }
        parts.join("")
    }

    fn relayout_current(&mut self, lang: Language, i18n: Option<&I18nIndex>, instant: bool) {
        let is_instant = instant || self.chars_per_sec <= 0.0;
        if self.dual_mode {
            let half_h = self.area_rect[3] / 2;
            let area1 = [
                self.area_rect[0],
                self.area_rect[1],
                self.area_rect[2],
                half_h,
            ];
            let area2 = [
                self.area_rect[0],
                self.area_rect[1] + half_h + 4,
                self.area_rect[2],
                half_h,
            ];
            let t1_tokens = self.primary_track.raw_tokens.clone();
            let t2_tokens = self.secondary_track.raw_tokens.clone();
            self.primary_track.lines = self.layout_tokens(&t1_tokens, 0, area1, lang, i18n);
            self.secondary_track.lines = self.layout_tokens(&t2_tokens, 1, area2, lang, i18n);
            self.primary_track.total_chars = count_lines_chars(&self.primary_track.lines);
            self.secondary_track.total_chars = count_lines_chars(&self.secondary_track.lines);
            self.primary_track.revealed_chars = if is_instant {
                self.primary_track.total_chars
            } else {
                0
            };
            self.secondary_track.revealed_chars = if is_instant {
                self.secondary_track.total_chars
            } else {
                0
            };
            apply_visible_chars(&mut self.primary_track);
            apply_visible_chars(&mut self.secondary_track);
        } else {
            let tokens = self.primary_track.raw_tokens.clone();
            self.primary_track.lines =
                self.layout_tokens(&tokens, 0, self.area_rect, lang, i18n);
            self.primary_track.total_chars = count_lines_chars(&self.primary_track.lines);
            self.primary_track.revealed_chars = if is_instant {
                self.primary_track.total_chars
            } else {
                0
            };
            apply_visible_chars(&mut self.primary_track);
        }
    }

    /// 按精确像素宽度与行距（`font_size + 4`）将 Token 流排版为行块数组，支持人名悬挂缩进与 5 行硬翻页
    fn layout_tokens(
        &self,
        tokens: &[TextStreamToken],
        track: u8,
        area: [i32; 4],
        lang: Language,
        i18n: Option<&I18nIndex>,
    ) -> Vec<LayoutLine> {
        let base_x = area[0];
        let base_y = area[1];
        let max_w = area[2].max(self.font_size as i32);
        let line_h = (self.font_size as i32) + 4;
        let max_lines = (area[3] / line_h).clamp(1, 5) as usize;

        let mut lines: Vec<LayoutLine> = Vec::new();
        let mut cur_x = base_x;
        let mut cur_y = base_y;
        let mut indent_x = base_x;
        let mut cur_line_start_x = base_x;
        let mut cur_buf = String::new();

        let flush_line = |lines: &mut Vec<LayoutLine>,
                          buf: &mut String,
                          lx: i32,
                          ly: i32,
                          ind: i32| {
            if !buf.is_empty() {
                lines.push(LayoutLine {
                    track,
                    x: lx,
                    y: ly,
                    font_size: self.font_size,
                    indent_x: ind,
                    color: self.colors[0],
                    shadow_color: self.colors[1],
                    shadow_mode: self.shadow_mode,
                    text: std::mem::take(buf),
                    visible_chars: 0,
                });
            }
        };

        for tok in tokens {
            match tok {
                TextStreamToken::ClearPage => {
                    lines.clear();
                    cur_buf.clear();
                    cur_x = base_x;
                    cur_y = base_y;
                    indent_x = base_x;
                    cur_line_start_x = base_x;
                }
                TextStreamToken::ResetIndent => {
                    indent_x = base_x;
                }
                TextStreamToken::WaitClickInline => {}
                TextStreamToken::NewLine => {
                    flush_line(&mut lines, &mut cur_buf, cur_line_start_x, cur_y, indent_x);
                    cur_y += line_h;
                    if lines.len() >= max_lines {
                        // 超出 5 行硬翻页，仅保留最后一页显示（确保绝不溢出底框）
                        lines.clear();
                        cur_y = base_y;
                    }
                    cur_x = indent_x;
                    cur_line_start_x = indent_x;
                }
                TextStreamToken::SpeakerName(cid) => {
                    let raw_name = self
                        .char_names_jp
                        .get(*cid as usize)
                        .map(|s| s.as_str())
                        .unwrap_or("");
                    if !raw_name.is_empty() {
                        let name_disp = translate_text(lang, i18n, raw_name, None);
                        let name_w = measure_str_px(&name_disp, self.font_size);
                        cur_buf.push_str(&name_disp);
                        cur_x += name_w;
                        // 悬挂缩进：后续折行对齐说话人名之后（但至少保留 4 个全角字宽度防挤压）
                        let max_indent = base_x + max_w - (self.font_size as i32 * 4);
                        indent_x = cur_x.min(max_indent.max(base_x));
                    }
                }
                TextStreamToken::VarNumber(s) => {
                    for ch in s.chars() {
                        let cw = measure_char_px(ch, self.font_size);
                        if cur_x + cw > base_x + max_w && !cur_buf.is_empty() {
                            flush_line(&mut lines, &mut cur_buf, cur_line_start_x, cur_y, indent_x);
                            cur_y += line_h;
                            if lines.len() >= max_lines {
                                lines.clear();
                                cur_y = base_y;
                            }
                            cur_x = indent_x;
                            cur_line_start_x = indent_x;
                        }
                        cur_buf.push(ch);
                        cur_x += cw;
                    }
                }
                TextStreamToken::TextRun {
                    jp_utf8,
                    trailing_bytes,
                } => {
                    let trail = if trailing_bytes.is_empty() {
                        None
                    } else {
                        Some(trailing_bytes.as_slice())
                    };
                    let disp = translate_text(lang, i18n, jp_utf8, trail);
                    for ch in disp.chars() {
                        if ch == '\n' {
                            flush_line(&mut lines, &mut cur_buf, cur_line_start_x, cur_y, indent_x);
                            cur_y += line_h;
                            if lines.len() >= max_lines {
                                lines.clear();
                                cur_y = base_y;
                            }
                            cur_x = indent_x;
                            cur_line_start_x = indent_x;
                            continue;
                        }
                        let cw = measure_char_px(ch, self.font_size);
                        if cur_x + cw > base_x + max_w && !cur_buf.is_empty() {
                            flush_line(&mut lines, &mut cur_buf, cur_line_start_x, cur_y, indent_x);
                            cur_y += line_h;
                            if lines.len() >= max_lines {
                                lines.clear();
                                cur_y = base_y;
                            }
                            cur_x = indent_x;
                            cur_line_start_x = indent_x;
                        }
                        cur_buf.push(ch);
                        cur_x += cw;
                    }
                }
            }
        }
        flush_line(&mut lines, &mut cur_buf, cur_line_start_x, cur_y, indent_x);
        lines
    }

    fn record_backlog(
        &mut self,
        tokens: &[TextStreamToken],
        lang: Language,
        i18n: Option<&I18nIndex>,
        voice_file: Option<String>,
    ) {
        if !self.backlog_enabled {
            return;
        }
        let mut speaker_id = None;
        let mut speaker_jp = String::new();
        let mut text_jp = String::new();
        let mut trailing = Vec::new();
        for tok in tokens {
            match tok {
                TextStreamToken::SpeakerName(cid) => {
                    speaker_id = Some(*cid);
                    if let Some(n) = self.char_names_jp.get(*cid as usize) {
                        speaker_jp = n.clone();
                    }
                }
                TextStreamToken::TextRun {
                    jp_utf8,
                    trailing_bytes,
                } => {
                    if trailing.is_empty() {
                        trailing = trailing_bytes.clone();
                    }
                    text_jp.push_str(jp_utf8);
                }
                TextStreamToken::VarNumber(s) => text_jp.push_str(s),
                TextStreamToken::NewLine => text_jp.push('\n'),
                _ => {}
            }
        }
        if text_jp.trim().is_empty() && speaker_jp.is_empty() {
            return;
        }
        let speaker_display = translate_text(lang, i18n, &speaker_jp, None);
        let trail_opt = if trailing.is_empty() {
            None
        } else {
            Some(trailing.as_slice())
        };
        let text_display = translate_text(lang, i18n, &text_jp, trail_opt);
        if self.backlog.len() >= BACKLOG_CAPACITY {
            self.backlog.pop_front();
        }
        self.backlog.push_back(BacklogEntry {
            speaker_id,
            speaker_jp,
            speaker_display,
            text_jp,
            text_display,
            trailing_bytes: trailing,
            voice_file,
        });
    }
}

fn translate_text(
    lang: Language,
    i18n: Option<&I18nIndex>,
    jp_utf8: &str,
    trailing: Option<&[u8]>,
) -> String {
    if let Some(idx) = i18n {
        idx.translate_with_context(lang, jp_utf8, trailing)
    } else {
        normalize_glyph_symbols(jp_utf8)
    }
}

/// Shift-JIS (CP932) 解码为 UTF-8
pub fn decode_sjis(bytes: &[u8]) -> String {
    let (cow, _, _) = encoding_rs::SHIFT_JIS.decode(bytes);
    cow.into_owned()
}

/// UTF-8 编码为 Shift-JIS（用于写入原版兼容 `KIZUNAR.SAV` 槽标题）
pub fn encode_sjis(s: &str) -> Vec<u8> {
    let (cow, _, _) = encoding_rs::SHIFT_JIS.encode(s);
    cow.into_owned()
}

#[inline]
fn measure_char_px(ch: char, font_size: u16) -> i32 {
    if ch.is_ascii() || ('\u{FF61}'..='\u{FF9F}').contains(&ch) {
        (font_size as i32 + 1) / 2
    } else {
        font_size as i32
    }
}

fn measure_str_px(s: &str, font_size: u16) -> i32 {
    s.chars().map(|c| measure_char_px(c, font_size)).sum()
}

fn count_lines_chars(lines: &[LayoutLine]) -> usize {
    lines.iter().map(|l| l.text.chars().count()).sum()
}

fn apply_visible_chars(track: &mut SpeechTrackState) {
    let mut remain = track.revealed_chars;
    for line in &mut track.lines {
        let len = line.text.chars().count();
        let take = remain.min(len);
        line.visible_chars = take;
        remain = remain.saturating_sub(take);
    }
    track.finished = track.revealed_chars >= track.total_chars;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dual_speech_atomic_reveal_and_hanging_indent() {
        let mut eng = TextLayoutEngine::new();
        eng.define_char_name(1, "司".into());
        eng.define_char_name(7, "高屋敷".into());

        // 测试单轨人名悬挂缩进与 20px 换行
        let long_line = "「这是一段超过二十六个全角字符长度的测试台词用于验证自动折行与人名悬挂缩进」";
        eng.push_print_text(
            vec![
                TextStreamToken::ClearPage,
                TextStreamToken::SpeakerName(1),
                TextStreamToken::TextRun {
                    jp_utf8: long_line.into(),
                    trailing_bytes: vec![],
                },
            ],
            Language::Jp,
            None,
            None,
            true,
        );
        assert!(eng.primary_track.lines.len() >= 2);
        assert_eq!(eng.primary_track.lines[0].x, TEXT_AREA_X);
        assert_eq!(eng.primary_track.lines[1].x, TEXT_AREA_X + 20);

        // 测试 0xD6 双轨并发与原子齐显
        eng.stage_dual_speech(
            1,
            vec![
                TextStreamToken::SpeakerName(1),
                TextStreamToken::TextRun {
                    jp_utf8: "「木村一郎だ」".into(),
                    trailing_bytes: vec![],
                },
            ],
        );
        eng.stage_dual_speech(
            2,
            vec![
                TextStreamToken::SpeakerName(7),
                TextStreamToken::TextRun {
                    jp_utf8: "「沢村司だ」".into(),
                    trailing_bytes: vec![],
                },
            ],
        );
        eng.commit_dual_speech(Language::Jp, None, None, false);
        assert!(eng.dual_mode);
        assert!(!eng.is_reveal_complete());
        eng.reveal_all_atomic();
        assert!(eng.is_reveal_complete());
        assert_eq!(eng.active_lines().len(), 2);
    }
}
