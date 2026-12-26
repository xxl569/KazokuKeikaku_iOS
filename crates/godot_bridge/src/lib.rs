//! 《家族计画 ～追忆～》GDExtension 桥接层（`cdylib` Windows + `staticlib` iOS arm64）
//!
//! 严格遵守 `/gal2` 四大红线：
//! 1. 全部 `#[func]` 包裹 `std::panic::catch_unwind(AssertUnwindSafe(...))` 防火墙，严禁 panic 跨 C ABI 崩溃；
//! 2. 唯一真相源在 `kazoku_core::script::KizunaVm`，GDScript 零业务状态副本；
//! 3. 预分配复用帧缓冲字节流，零 GPU 回读、零外部子进程。

use godot::prelude::*;
use kazoku_core::archive::{find_case_insensitive, find_dir_case_insensitive};
use kazoku_core::gfx::{
    decode_cursor_or_ani, decode_dib_160x120_to_png, decode_ggd_any, SurfaceManager,
};
use kazoku_core::i18n::Language;
use kazoku_core::save::{
    load_sidecar_thumbnail, KizunaSaveFile, UserSettings, WinSystemTime,
};
use kazoku_core::script::KizunaVm;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};

const MAX_PROGRESS_SLOTS_COUNT: usize = 27;

struct KazokuExtension;

#[gdextension]
unsafe impl ExtensionLibrary for KazokuExtension {}

#[derive(GodotClass)]
#[class(base=Node)]
pub struct GdKizunaEngine {
    base: Base<Node>,
    vm: Option<KizunaVm>,
}

#[godot_api]
impl INode for GdKizunaEngine {
    fn init(base: Base<Node>) -> Self {
        Self { base, vm: None }
    }
}

fn guard_str<F: FnOnce() -> String>(op: &str, f: F) -> GString {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(s) => GString::from(s),
        Err(_) => {
            godot_error!("[GdKizunaEngine] panic intercepted in {op}");
            GString::from(format!("{{\"ok\":false,\"error\":\"panic in {op}\"}}"))
        }
    }
}

fn guard_bytes<F: FnOnce() -> Vec<u8>>(op: &str, f: F) -> PackedByteArray {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => PackedByteArray::from(v.as_slice()),
        Err(_) => {
            godot_error!("[GdKizunaEngine] panic intercepted in {op}");
            PackedByteArray::new()
        }
    }
}

fn guard_bool<F: FnOnce() -> bool>(op: &str, f: F) -> bool {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => {
            godot_error!("[GdKizunaEngine] panic intercepted in {op}");
            false
        }
    }
}

fn guard_i32<F: FnOnce() -> i32>(op: &str, f: F) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => {
            godot_error!("[GdKizunaEngine] panic intercepted in {op}");
            -1
        }
    }
}

fn guard_unit<F: FnOnce()>(op: &str, f: F) {
    if catch_unwind(AssertUnwindSafe(f)).is_err() {
        godot_error!("[GdKizunaEngine] panic intercepted in {op}");
    }
}

/// 探测可用 BYOA 外置资产根目录（遵循 iOS `user://` 即 Documents 铁律，全链路大小写无关兼容 APFS）
fn probe_byoa_root(candidates: &[String]) -> Option<PathBuf> {
    for raw in candidates {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = PathBuf::from(trimmed);
        if has_required_archives(&p) {
            return Some(p);
        }
        for sub in ["kazoku_keikaku_BYOA", "KazokuKeikaku_BYOA", "BYOA"] {
            if let Some(sp) = find_dir_case_insensitive(&p, sub) {
                if has_required_archives(&sp) {
                    return Some(sp);
                }
            }
        }
    }
    None
}

fn has_required_archives(root: &Path) -> bool {
    let check_dir = |d: &Path| {
        find_case_insensitive(d, "ISF").is_ok() && find_case_insensitive(d, "GGD").is_ok()
    };
    if let Some(arch_dir) = find_dir_case_insensitive(root, "Archive") {
        if check_dir(&arch_dir) {
            return true;
        }
    }
    check_dir(root)
}

#[godot_api]
impl GdKizunaEngine {
    /// 挂载 BYOA 外置资产并启动 `START.ISF`（返回 JSON：`{"ok":true,"asset_root":"..."}`）
    #[func]
    fn mount_and_boot(&mut self, asset_candidates: PackedStringArray, save_dir: GString) -> GString {
        guard_str("mount_and_boot", || {
            let cands: Vec<String> = asset_candidates.as_slice().iter().map(|s| s.to_string()).collect();
            let Some(root) = probe_byoa_root(&cands) else {
                return serde_json::json!({
                    "ok": false,
                    "missing_byoa": true,
                    "error": "未检测到外置资产封包 (Archive/ISF + GGD)"
                })
                .to_string();
            };
            let save_path = PathBuf::from(save_dir.to_string());
            let _ = std::fs::create_dir_all(&save_path);
            match KizunaVm::open(&root, &save_path) {
                Ok(mut vm) => match vm.boot() {
                    Ok(()) => {
                        let lang = match vm.vfs.language() {
                            Language::Zh => "zh",
                            Language::Jp => "jp",
                        };
                        self.vm = Some(vm);
                        serde_json::json!({
                            "ok": true,
                            "asset_root": root.to_string_lossy(),
                            "language": lang
                        })
                        .to_string()
                    }
                    Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
                },
                Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
            }
        })
    }

    /// 推进一帧 VM（`delta_ms` 毫秒），返回当前 `WaitState` JSON
    #[func]
    fn step_tick(&mut self, delta_ms: i32, max_insns: i32) -> GString {
        guard_str("step_tick", || {
            let Some(vm) = self.vm.as_mut() else {
                return "{\"state\":\"Unmounted\"}".to_string();
            };
            match vm.tick(delta_ms.max(0) as u32, max_insns.clamp(64, 50_000) as usize) {
                Ok(st) => serde_json::to_string(&st).unwrap_or_else(|_| "\"Running\"".to_string()),
                Err(e) => {
                    godot_error!("[KizunaVm] tick error: {e}");
                    serde_json::json!({"Error": e}).to_string()
                }
            }
        })
    }

    /// 拉取本帧全部增量 `VmEvent`（JSON 数组）
    #[func]
    fn poll_events_json(&mut self) -> GString {
        guard_str("poll_events_json", || {
            let Some(vm) = self.vm.as_mut() else {
                return "[]".to_string();
            };
            let evs = vm.drain_events();
            serde_json::to_string(&evs).unwrap_or_else(|_| "[]".to_string())
        })
    }

    /// 获取当前主视口 640×480 RGBA8 帧缓冲（供预分配 ImageTexture.update() 复用）
    #[func]
    fn get_display_rgba(&self) -> PackedByteArray {
        guard_bytes("get_display_rgba", || {
            let Some(vm) = self.vm.as_ref() else {
                return vec![0u8; 640 * 480 * 4];
            };
            vm.surfaces.snapshot_display_rgba640x480()
        })
    }

    /// 获取指定离屏 Surface 整图 RGBA8 + 尺寸（用于大画布 640×960 / 960×680 / 1280×480 Shader 卷屏）
    #[func]
    fn get_surface_info(&self, surf_id: i32) -> Dictionary {
        let mut dict = Dictionary::new();
        guard_unit("get_surface_info", || {
            if let Some(vm) = self.vm.as_ref() {
                if let Some(s) = vm.surfaces.get(surf_id.max(0) as usize) {
                    dict.set("ok", true);
                    dict.set("width", s.width as i32);
                    dict.set("height", s.height as i32);
                    dict.set("pixels", PackedByteArray::from(s.pixels.as_slice()));
                    return;
                }
            }
            dict.set("ok", false);
        });
        dict
    }

    /// 转场起始帧 640×480 RGBA8
    #[func]
    fn get_transition_from_rgba(&self) -> PackedByteArray {
        guard_bytes("get_transition_from_rgba", || {
            self.vm
                .as_ref()
                .map(|v| v.transition_from_rgba.clone())
                .unwrap_or_default()
        })
    }

    /// 转场目标帧 640×480 RGBA8
    #[func]
    fn get_transition_to_rgba(&self) -> PackedByteArray {
        guard_bytes("get_transition_to_rgba", || {
            self.vm
                .as_ref()
                .map(|v| v.transition_to_rgba.clone())
                .unwrap_or_default()
        })
    }

    /// 转场线性 R8 遮罩（320×240，已预查调色板并预翻转 EFF14/EFF17）
    #[func]
    fn get_transition_mask_r8(&self) -> PackedByteArray {
        guard_bytes("get_transition_mask_r8", || {
            self.vm
                .as_ref()
                .and_then(|v| v.active_mask.as_ref().map(|m| m.data.clone()))
                .unwrap_or_default()
        })
    }

    /// Rust CPU 转场插帧（用于师父红线中的特殊块状/波纹交错转场例外）
    #[func]
    fn render_cpu_transition_rgba(&self, progress: f32) -> PackedByteArray {
        guard_bytes("render_cpu_transition_rgba", || {
            let Some(vm) = self.vm.as_ref() else {
                return Vec::new();
            };
            let Some(cmd) = vm.active_transition.as_ref() else {
                return vm.surfaces.snapshot_display_rgba640x480();
            };
            SurfaceManager::render_cpu_transition_frame(
                &vm.transition_from_rgba,
                &vm.transition_to_rgba,
                cmd.kind,
                progress.clamp(0.0, 1.0),
            )
        })
    }

    /// 读取并解码单张 GGD 贴图（如 `KA_M.GG2` 对话框底框）
    #[func]
    fn read_image_rgba(&mut self, name: GString) -> Dictionary {
        let mut dict = Dictionary::new();
        guard_unit("read_image_rgba", || {
            if let Some(vm) = self.vm.as_mut() {
                if let Ok(img) = vm.load_image_cached(&name.to_string()) {
                    dict.set("ok", true);
                    dict.set("width", img.width as i32);
                    dict.set("height", img.height as i32);
                    dict.set("pixels", PackedByteArray::from(img.pixels.as_slice()));
                    return;
                }
            }
            dict.set("ok", false);
        });
        dict
    }

    /// 解码 `DATA` 中的动画光标帧（`KA_TEXT` 5 帧、`KA_AUTO` 8 帧、`KA_BACK` 5 帧、`KA_CUR` 1 帧）
    #[func]
    fn read_cursor_frames(&self, name: GString) -> Dictionary {
        let mut dict = Dictionary::new();
        guard_unit("read_cursor_frames", || {
            if let Some(vm) = self.vm.as_ref() {
                if let Some(raw) = vm.vfs.read_data(&name.to_string()) {
                    if let Ok(asset) = decode_cursor_or_ani(raw) {
                        let mut frames = Array::<Dictionary>::new();
                        for f in &asset.frames {
                            let mut fd = Dictionary::new();
                            fd.set("width", f.image.width as i32);
                            fd.set("height", f.image.height as i32);
                            fd.set("jiffies", 8_i32);
                            fd.set("pixels", PackedByteArray::from(f.image.pixels.as_slice()));
                            frames.push(&fd);
                        }
                        dict.set("ok", true);
                        dict.set("frames", frames);
                        return;
                    }
                }
            }
            dict.set("ok", false);
        });
        dict
    }

    /// 零拷贝切片读取明文 Ogg Vorbis 音频字节（BGM / SE / Voice）
    #[func]
    fn read_bgm_ogg(&self, name: GString) -> PackedByteArray {
        guard_bytes("read_bgm_ogg", || {
            self.vm
                .as_ref()
                .and_then(|v| v.vfs.read_bgm(&name.to_string()).map(|b| b.to_vec()))
                .unwrap_or_default()
        })
    }

    #[func]
    fn read_se_ogg(&self, name: GString) -> PackedByteArray {
        guard_bytes("read_se_ogg", || {
            self.vm
                .as_ref()
                .and_then(|v| v.vfs.read_se(&name.to_string()).map(|b| b.to_vec()))
                .unwrap_or_default()
        })
    }

    #[func]
    fn read_voice_ogg(&self, name: GString) -> PackedByteArray {
        guard_bytes("read_voice_ogg", || {
            self.vm
                .as_ref()
                .and_then(|v| v.vfs.read_voice(&name.to_string()).map(|b| b.to_vec()))
                .unwrap_or_default()
        })
    }

    // === 输入与交互转发（零业务状态保存在 GDScript） ===

    #[func]
    fn advance_click(&mut self) {
        guard_unit("advance_click", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.on_advance_click();
            }
        });
    }

    #[func]
    fn movie_finished(&mut self) {
        guard_unit("movie_finished", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.on_movie_finished();
            }
        });
    }

    #[func]
    fn dismiss_system_dialog(&mut self) {
        guard_unit("dismiss_system_dialog", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.on_system_dialog_closed();
            }
        });
    }

    #[func]
    fn voice_finished(&mut self) {
        guard_unit("voice_finished", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.on_voice_finished();
            }
        });
    }

    #[func]
    fn select_choice(&mut self, choice_id: i32) -> bool {
        guard_bool("select_choice", || {
            self.vm
                .as_mut()
                .map(|v| v.on_select_choice(choice_id.clamp(0, 255) as u8))
                .unwrap_or(false)
        })
    }

    #[func]
    fn hotspot_hover(&mut self, x: i32, y: i32) -> i32 {
        guard_i32("hotspot_hover", || {
            self.vm
                .as_mut()
                .and_then(|v| v.on_hotspot_hover(x, y))
                .map(|id| id as i32)
                .unwrap_or(-1)
        })
    }

    #[func]
    fn hotspot_pointer_down(&mut self, x: i32, y: i32) -> i32 {
        guard_i32("hotspot_pointer_down", || {
            self.vm
                .as_mut()
                .and_then(|v| v.on_hotspot_pointer_down(x, y))
                .map(|id| id as i32)
                .unwrap_or(-1)
        })
    }

    #[func]
    fn hotspot_pointer_up(&mut self, x: i32, y: i32) -> i32 {
        guard_i32("hotspot_pointer_up", || {
            self.vm
                .as_mut()
                .and_then(|v| v.on_hotspot_pointer_up(x, y))
                .map(|id| id as i32)
                .unwrap_or(-1)
        })
    }

    #[func]
    fn hotspot_right_click(&mut self) {
        guard_unit("hotspot_right_click", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.on_hotspot_right_click();
            }
        });
    }

    #[func]
    fn is_in_hotspot(&self, x: i32, y: i32) -> bool {
        guard_bool("is_in_hotspot", || {
            self.vm
                .as_ref()
                .and_then(|v| v.hit_test_hotspot(x, y))
                .is_some()
        })
    }

    // === 语言热切、Auto/Skip、存档与设置 ===

    #[func]
    fn set_language(&mut self, lang_code: GString) {
        guard_unit("set_language", || {
            if let Some(vm) = self.vm.as_mut() {
                let lang = if lang_code.to_string().eq_ignore_ascii_case("jp") {
                    Language::Jp
                } else {
                    Language::Zh
                };
                vm.set_language(lang);
            }
        });
    }

    #[func]
    fn get_language(&self) -> GString {
        guard_str("get_language", || match self.vm.as_ref().map(|v| v.vfs.language()) {
            Some(Language::Jp) => "jp".to_string(),
            _ => "zh".to_string(),
        })
    }

    #[func]
    fn set_auto_mode(&mut self, enabled: bool) {
        guard_unit("set_auto_mode", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.set_auto_mode(enabled);
            }
        });
    }

    #[func]
    fn set_skip_mode(&mut self, enabled: bool, read_only: bool) {
        guard_unit("set_skip_mode", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.set_skip_mode(enabled, read_only);
            }
        });
    }

    #[func]
    fn stop_auto_and_skip(&mut self) {
        guard_unit("stop_auto_and_skip", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.stop_auto_and_skip();
            }
        });
    }

    /// 存档（接收 Godot 传入的系统本地时区年月日时分秒，严格满足本地时区红线）
    #[func]
    #[allow(clippy::too_many_arguments)]
    fn save_slot(
        &mut self,
        slot: i32,
        year: i32,
        month: i32,
        day: i32,
        hour: i32,
        minute: i32,
        second: i32,
    ) -> GString {
        guard_str("save_slot", || {
            let Some(vm) = self.vm.as_mut() else {
                return "{\"ok\":false,\"error\":\"VM未启动\"}".to_string();
            };
            let ts = WinSystemTime {
                year: year.max(1970) as u16,
                month: month.clamp(1, 12) as u16,
                day_of_week: 0,
                day: day.clamp(1, 31) as u16,
                hour: hour.clamp(0, 23) as u16,
                minute: minute.clamp(0, 59) as u16,
                second: second.clamp(0, 59) as u16,
                milliseconds: 0,
            };
            match vm.save_progress_slot(slot.max(0) as usize, ts) {
                Ok(()) => "{\"ok\":true}".to_string(),
                Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
            }
        })
    }

    #[func]
    fn load_slot(&mut self, slot: i32) -> GString {
        guard_str("load_slot", || {
            let Some(vm) = self.vm.as_mut() else {
                return "{\"ok\":false,\"error\":\"VM未启动\"}".to_string();
            };
            match vm.load_progress_slot(slot.max(0) as usize) {
                Ok(()) => "{\"ok\":true}".to_string(),
                Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
            }
        })
    }

    /// 导入外部原版 `KIZUNAR.SAV`（如原盘 `全CG存档\KIZUNAR.SAV`）并立即写盘刷新全局解锁
    #[func]
    fn import_raw_save_file(&mut self, path: GString) -> GString {
        guard_str("import_raw_save_file", || {
            let Some(vm) = self.vm.as_mut() else {
                return "{\"ok\":false,\"error\":\"VM未启动\"}".to_string();
            };
            match KizunaSaveFile::load(path.to_string()) {
                Ok(sav) => {
                    let cg = sav.unlocked_cg_count();
                    let rec = sav.unlocked_recollection_count();
                    vm.save_file = sav;
                    let dst = vm.save_dir.join("KIZUNAR.SAV");
                    let _ = vm.save_file.save_atomic(&dst);
                    serde_json::json!({"ok": true, "cg": cg, "recollection": rec}).to_string()
                }
                Err(e) => serde_json::json!({"ok": false, "error": e.to_string()}).to_string(),
            }
        })
    }

    /// 获取全部 27 个存档槽摘要（含本地时区时间戳、已译标题、有无缩略图）
    #[func]
    fn get_save_slots_json(&self) -> GString {
        guard_str("get_save_slots_json", || {
            let Some(vm) = self.vm.as_ref() else {
                return "[]".to_string();
            };
            let mut list = Vec::with_capacity(MAX_PROGRESS_SLOTS_COUNT);
            for i in 0..MAX_PROGRESS_SLOTS_COUNT {
                if let Some(data) = &vm.save_file.progress_slots[i] {
                    let jp = data.title_jp();
                    let disp = if vm.vfs.language() == Language::Zh {
                        vm.i18n
                            .as_ref()
                            .map(|idx| idx.translate_plain(Language::Zh, &jp))
                            .unwrap_or_else(|| jp.clone())
                    } else {
                        jp.clone()
                    };
                    let has_thumb = load_sidecar_thumbnail(&vm.save_dir, i).is_ok()
                        || data.embedded_dib.is_some();
                    list.push(serde_json::json!({
                        "slot": i,
                        "occupied": true,
                        "timestamp": data.timestamp.format_display(),
                        "title": disp,
                        "title_jp": jp,
                        "has_thumb": has_thumb
                    }));
                } else {
                    list.push(serde_json::json!({
                        "slot": i,
                        "occupied": false,
                        "timestamp": "",
                        "title": "",
                        "has_thumb": false
                    }));
                }
            }
            serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string())
        })
    }

    /// 读取指定槽位的 160×120 PNG 缩略图字节（优先侧车 PNG，缺失时实时解码原版 KIZUNAR.SAV 内嵌 DIB）
    #[func]
    fn get_slot_thumb_png(&self, slot: i32) -> PackedByteArray {
        guard_bytes("get_slot_thumb_png", || {
            let Some(vm) = self.vm.as_ref() else {
                return Vec::new();
            };
            let idx = slot.max(0) as usize;
            if let Ok(png) = load_sidecar_thumbnail(&vm.save_dir, idx) {
                if !png.is_empty() {
                    return png;
                }
            }
            if let Some(Some(data)) = vm.save_file.progress_slots.get(idx) {
                if let Some(ref dib) = data.embedded_dib {
                    if let Ok(png) = decode_dib_160x120_to_png(dib) {
                        return png;
                    }
                }
            }
            Vec::new()
        })
    }

    #[func]
    fn get_backlog_json(&self) -> GString {
        guard_str("get_backlog_json", || {
            let Some(vm) = self.vm.as_ref() else {
                return "[]".to_string();
            };
            let lang = vm.vfs.language();
            let items: Vec<_> = vm
                .layout
                .backlog()
                .iter()
                .map(|b| {
                    let text = match lang {
                        Language::Zh => b.text_display.as_str(),
                        Language::Jp => b.text_jp.as_str(),
                    };
                    let speaker = match lang {
                        Language::Zh => b.speaker_display.as_str(),
                        Language::Jp => b.speaker_jp.as_str(),
                    };
                    serde_json::json!({
                        "speaker": speaker,
                        "text": text,
                        "voice": b.voice_file
                    })
                })
                .collect();
            serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string())
        })
    }

    #[func]
    fn get_settings_json(&self) -> GString {
        guard_str("get_settings_json", || {
            let Some(vm) = self.vm.as_ref() else {
                return "{}".to_string();
            };
            serde_json::to_string(&vm.settings).unwrap_or_else(|_| "{}".to_string())
        })
    }

    #[func]
    fn update_settings_json(&mut self, json: GString) {
        guard_unit("update_settings_json", || {
            if let Some(vm) = self.vm.as_mut() {
                if let Ok(new_set) = serde_json::from_str::<UserSettings>(&json.to_string()) {
                    let lang_changed = new_set.language != vm.vfs.language();
                    let target_lang = new_set.language;
                    vm.settings = new_set;
                    vm.sync_settings_to_vm();
                    let _ = vm.save_settings_atomic();
                    if lang_changed {
                        vm.set_language(target_lang);
                    }
                }
            }
        });
    }

    #[func]
    fn get_dynamic_pages_json(&self) -> GString {
        guard_str("get_dynamic_pages_json", || {
            let Some(vm) = self.vm.as_ref() else {
                return "[]".to_string();
            };
            serde_json::to_string(&vm.dynamic_pages).unwrap_or_else(|_| "[]".to_string())
        })
    }

    #[func]
    fn set_dynamic_flag(&mut self, flag_id: i32, val: bool) {
        guard_unit("set_dynamic_flag", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.set_dynamic_flag(flag_id.clamp(0, 65535) as u16, val);
                let _ = vm.save_settings_atomic();
            }
        });
    }

    #[func]
    fn set_dynamic_var(&mut self, var_id: i32, val: i32) {
        guard_unit("set_dynamic_var", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.set_dynamic_var(var_id.clamp(0, 65535) as u16, val);
                let _ = vm.save_settings_atomic();
            }
        });
    }

    #[func]
    fn get_status_json(&self) -> GString {
        guard_str("get_status_json", || {
            let Some(vm) = self.vm.as_ref() else {
                return "{\"mounted\":false}".to_string();
            };
            serde_json::json!({
                "mounted": true,
                "script": vm.current_script,
                "pc": vm.pc,
                "wait_state": vm.wait_state,
                "save_enabled": vm.save_enabled,
                "text_visible": vm.layout.visible,
                "dual_mode": vm.layout.dual_mode,
                "choice_visible": vm.choice_visible,
                "auto_mode": vm.auto_mode,
                "skip_mode": vm.skip_mode,
                "language": match vm.vfs.language() { Language::Zh => "zh", Language::Jp => "jp" },
                "cg_unlocked": vm.save_file.unlocked_cg_count(),
                "recollection_unlocked": vm.save_file.unlocked_recollection_count(),
                "backlog_count": vm.layout.backlog().len(),
                "display_surface": vm.surfaces.display_surface_id(),
                "save_title": vm.current_save_title_display,
                "plain_text": vm.layout.current_plain_text(),
                "in_cg_mode": vm.current_script == "CGMODE.ISF"
            })
            .to_string()
        })
    }

    #[func]
    fn jump_to_script(&mut self, script_name: GString, label_id: i32) -> GString {
        guard_str("jump_to_script", || {
            let Some(vm) = self.vm.as_mut() else {
                return "{\"ok\":false,\"error\":\"VM未启动\"}".to_string();
            };
            let lid = if label_id >= 0 { Some(label_id as usize) } else { None };
            match vm.jump_to_script(&script_name.to_string(), lid) {
                Ok(()) => "{\"ok\":true}".to_string(),
                Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
            }
        })
    }

    #[func]
    fn return_to_title(&mut self) {
        guard_unit("return_to_title", || {
            if let Some(vm) = self.vm.as_mut() {
                let _ = vm.return_to_title();
            }
        });
    }

    #[func]
    fn on_memory_warning(&mut self) {
        guard_unit("on_memory_warning", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.on_memory_warning();
            }
        });
    }

    #[func]
    fn flush_persistent_state(&mut self) {
        guard_unit("flush_persistent_state", || {
            if let Some(vm) = self.vm.as_mut() {
                vm.flush_persistent_state();
            }
        });
    }

    /// 检查静态图像解码工具（防编译器裁剪检查）
    #[func]
    fn is_mounted(&self) -> bool {
        let _ = decode_ggd_any;
        self.vm.is_some()
    }
}
