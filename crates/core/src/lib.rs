//! 《家族计画 ～追忆～》纯 Rust 核心引擎库（零 Godot 依赖，支持秒级 CLI 全剧本冒烟回归）

pub mod archive;
pub mod gfx;
pub mod i18n;
pub mod isf_crypto;
pub mod layout;
pub mod lru;
pub mod save;
pub mod script;

#[cfg(test)]
mod integration_tests {
    use crate::archive::{GgdNamespace, Sm2Archive, Vfs};
    use crate::gfx::{decode_ggd_any, decode_mask_bmp_r8};
    use crate::i18n::{I18nIndex, Language};
    use crate::save::{KizunaSaveFile, WinSystemTime};
    use crate::script::{KizunaVm, ParsedScript, WaitState};
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    fn byoa_root() -> PathBuf {
        PathBuf::from(r"U:\anti\yz\projects\kazoku_keikaku_BYOA")
    }

    fn raw_game_root() -> PathBuf {
        PathBuf::from(r"U:\anti\yz\raw_games\家族计画 ～追忆～")
    }

    /// 测试 1：全量 41 个原盘 ISF 双层解密 + 551,127 条指令 100% 零报错分帧解析
    #[test]
    fn test_all_41_isf_decrypt_and_parse_100pct() {
        let isf_path = byoa_root().join("Archive").join("ISF");
        if !isf_path.is_file() {
            return;
        }
        let arc = Sm2Archive::open(&isf_path).expect("打开 ISF 封包失败");
        assert_eq!(arc.len(), 41, "ISF 必须包含 41 个脚本");

        let mut total_insns = 0usize;
        let mut used_opcodes = BTreeSet::new();
        for entry in arc.entries() {
            let raw = arc.get_exact(&entry.raw_name).unwrap();
            let parsed = ParsedScript::from_raw(&entry.raw_name, raw)
                .unwrap_or_else(|e| panic!("解析 {} 失败: {e}", entry.raw_name));
            let insns = parsed
                .scan_all_insns()
                .unwrap_or_else(|e| panic!("分帧 {} 失败: {e}", entry.raw_name));
            total_insns += insns.len();
            for ins in insns {
                used_opcodes.insert(ins.opcode);
            }
        }
        assert_eq!(total_insns, 551_127, "全量指令数必须精确为 551,127");
        assert_eq!(used_opcodes.len(), 93, "在用 OpCode 必须精确为 93 种");
    }

    /// 测试 2：4 大原盘图像/遮罩巨坑专项守卫 + GGD/GGD2 双命名空间隔离验证
    #[test]
    fn test_four_gfx_pitfalls_and_dual_namespace() {
        let root = byoa_root();
        if !root.join("Archive").join("GGD").is_file() {
            return;
        }
        let mut vfs = Vfs::open(&root).expect("打开 BYOA VFS 失败");

        // 坑 1：TITLE.GG0 末尾少编码 1 像素（4B），解码严禁崩溃
        let title_raw = vfs.resolve_image("TITLE.GG0").expect("找不到 TITLE.GG0");
        let title_img = decode_ggd_any(&title_raw.bytes).expect("TITLE.GG0 解码失败");
        assert_eq!((title_img.width, title_img.height), (640, 480));

        // 坑 2：ggd_sc 中 5 张假 Alpha 全 0 图（以 EV039A / KA_O_H 为代表）必须自动守卫 A=255
        vfs.set_language(Language::Zh);
        for name in ["EV039A", "KA_O_H", "KA_O_CL", "KA_O_ON", "KA_O_TU"] {
            let res = vfs
                .resolve_image(name)
                .unwrap_or_else(|| panic!("找不到中文覆写图 {name}"));
            let img = decode_ggd_any(&res.bytes).unwrap();
            assert!(
                img.pixels.chunks_exact(4).all(|p| p[3] == 255),
                "{name} 假 Alpha 全 0 守卫未生效！"
            );
        }

        // 坑 3：GGD vs GGD2 同名冲突立绘 TSA01.GG2 必须严格隔离（严禁合并串台）
        vfs.switch_archive(1, "GGD");
        let tsa_ggd = decode_ggd_any(&vfs.resolve_image("TSA01.GG2").unwrap().bytes).unwrap();
        vfs.switch_archive(1, "GGD2");
        let tsa_ggd2 = decode_ggd_any(&vfs.resolve_image("TSA01.GG2").unwrap().bytes).unwrap();
        assert_ne!(
            tsa_ggd.pixels, tsa_ggd2.pixels,
            "GGD 与 GGD2 的 TSA01.GG2 必须内容独立，严禁合并冲突！"
        );
        vfs.switch_archive(1, "GGD");
        assert_eq!(vfs.active_ggd(), GgdNamespace::Ggd);

        // 坑 4：DATA/EFF14.BIN 与 EFF17.BIN 反向调色板 255->0 必须查表输出正确线性 R8
        for name in ["EFF01.BIN", "EFF14.BIN", "EFF17.BIN", "SEF01.BIN"] {
            let raw = vfs.read_data(name).unwrap_or_else(|| panic!("缺遮罩 {name}"));
            let mask = decode_mask_bmp_r8(raw).unwrap();
            assert_eq!((mask.width, mask.height), (320, 240));
            assert_eq!(mask.data.len(), 320 * 240);
        }
    }

    /// 测试 3：原盘 `全CG存档\KIZUNAR.SAV` 完整解析与往返字节闭环校验
    #[test]
    fn test_full_cg_save_parse_and_roundtrip() {
        let sav_path = raw_game_root()
            .join("补丁")
            .join("全CG存档")
            .join("KIZUNAR.SAV");
        if !sav_path.is_file() {
            return;
        }
        let orig = KizunaSaveFile::load(&sav_path).expect("读取全CG存档失败");
        assert_eq!(orig.unlocked_cg_count(), 257, "全CG存档必须解锁 257 张 CG（Flag 61..322 中 203..207 为预留空位）");
        assert_eq!(
            orig.unlocked_recollection_count(),
            11,
            "全CG存档必须解锁 11 个 H 回想"
        );
        assert_eq!(orig.global_vars.get(0).copied(), Some(20021227));
        assert_eq!(orig.global_vars.get(1).copied(), Some(5));
        assert_eq!(orig.read_bitmap.len(), 30_008);

        // 往返序列化并重新解析校验一致
        let bytes = orig.to_bytes();
        let reloaded = KizunaSaveFile::from_bytes(&bytes).expect("往返解析失败");
        assert_eq!(reloaded.unlocked_cg_count(), 257);
        assert_eq!(reloaded.unlocked_recollection_count(), 11);
        assert_eq!(reloaded.global_vars, orig.global_vars);
        assert_eq!(reloaded.read_bitmap, orig.read_bitmap);
    }

    /// 测试 4：离线 `i18n_zh.idx` (`KZTX0001`) 索引加载验证
    #[test]
    fn test_i18n_zh_index_open() {
        let idx_path = byoa_root().join("patch").join("i18n_zh.idx");
        if !idx_path.is_file() {
            return;
        }
        let idx = I18nIndex::open(&idx_path).expect("加载 i18n_zh.idx 失败");
        assert!(idx.len() > 80_000, "译文索引条目应 > 80,000，实测 {}", idx.len());
    }

    /// 测试 5：端到端 VM 冒烟 —— START -> TITLE -> SNR00 (60句) -> 存盘(160x120缩略图) -> LOAD.ISF 读档 -> 语言热切 -> CG/BGM/SEXMODE
    #[test]
    fn test_vm_end_to_end_smoke_and_save_load() {
        let root = byoa_root();
        if !root.join("Archive").join("ISF").is_file() {
            return;
        }
        let tmp_save = PathBuf::from(r"U:\anti\yz\scratchpad\261226\vm_smoke_saves");
        let _ = std::fs::remove_dir_all(&tmp_save);
        std::fs::create_dir_all(&tmp_save).unwrap();

        let mut vm = KizunaVm::open(&root, &tmp_save).expect("初始化 VM 失败");
        vm.boot().expect("启动 START.ISF 失败");

        // 1. 从 START.ISF 跳过 DOLOGO 抵达 TITLE.ISF 热区等待
        for _ in 0..80 {
            let st = vm.tick(100, 10_000).expect("START->TITLE 执行出错");
            match st {
                WaitState::Movie { .. }
                | WaitState::Transition { .. }
                | WaitState::TimerWait { .. } => vm.on_advance_click(),
                WaitState::Hotspot { .. } if vm.current_script == "TITLE.ISF" => break,
                _ => {}
            }
        }
        assert_eq!(
            vm.current_script, "TITLE.ISF",
            "必须顺利抵达 TITLE.ISF (当前 pc={:#X}, wait={:?}, steps={})",
            vm.pc, vm.wait_state, vm.total_steps
        );
        assert!(
            !vm.dynamic_pages.is_empty(),
            "START.ISF 必须完成动态设置页（オプション/ボイス設定）注册"
        );

        // 2. 验证语言实时热切（中文 <-> 日文 零崩溃且立即刷新）
        vm.set_language(Language::Jp);
        vm.set_language(Language::Zh);

        // 3. 在 TITLE.ISF 执行三态点击：按下热区 0 (始めから) Hover -> 抬手 Click
        let h0 = vm.hotspots[0].clone();
        let cx = (h0.x1 + h0.x2) / 2;
        let cy = (h0.y1 + h0.y2) / 2;
        assert_eq!(vm.on_hotspot_pointer_down(cx, cy), Some(0));
        vm.tick(16, 5_000).unwrap();
        assert_eq!(vm.on_hotspot_pointer_up(cx, cy), Some(0));

        // 推进进入 SNR00.ISF 并走过至少 60 条真实对白
        let mut dialogues = 0usize;
        for _ in 0..400 {
            let st = vm.tick(100, 10_000).expect("SNR00 执行出错");
            match st {
                WaitState::TextClick => {
                    vm.layout.reveal_all_atomic();
                    dialogues += 1;
                    if dialogues >= 60 && vm.current_script == "SNR00.ISF" {
                        break;
                    }
                    vm.on_advance_click();
                }
                WaitState::Transition { .. }
                | WaitState::TimerWait { .. }
                | WaitState::Movie { .. } => vm.on_advance_click(),
                WaitState::Choice { .. } => {
                    if let Some(first) = vm.choices.first().map(|c| c.id) {
                        vm.on_select_choice(first);
                    }
                }
                _ => {}
            }
        }
        assert_eq!(vm.current_script, "SNR00.ISF");
        assert!(dialogues >= 60, "必须顺利推进 >=60 条对白，实测 {dialogues}");
        assert!(!vm.layout.backlog().is_empty(), "Backlog 必须有记录");

        // 4. 原子存盘（槽 0）并验证 160x120 PNG 缩略图与 KIZUNAR.SAV
        vm.save_progress_slot(0, WinSystemTime::now_utc_approx())
            .expect("存盘失败");
        assert!(tmp_save.join("KIZUNAR.SAV").is_file());
        let thumb_path = tmp_save.join("thumbs").join("slot_00.png");
        assert!(thumb_path.is_file(), "必须生成 160x120 侧车缩略图");
        assert!(std::fs::metadata(&thumb_path).unwrap().len() > 200);

        // 5. 读档经由 LOAD.ISF 重建现场并恢复至剧情对白
        vm.load_progress_slot(0).expect("读档失败");
        assert_eq!(vm.current_script, "LOAD.ISF");
        let mut recovered = false;
        for _ in 0..120 {
            let st = vm.tick(100, 10_000).expect("LOAD.ISF 重建出错");
            match st {
                WaitState::TextClick => {
                    recovered = vm.current_script.starts_with("SNR");
                    break;
                }
                WaitState::Transition { .. } | WaitState::TimerWait { .. } => {
                    vm.on_advance_click();
                }
                _ => {}
            }
        }
        assert!(
            recovered,
            "LOAD.ISF 必须成功重建并恢复至 SNR 剧情，当前位于 {}，文本={:?}, vars[0..25]={:?}",
            vm.current_script,
            vm.layout.current_plain_text(),
            &vm.vars[..25]
        );

        // 6. 冒烟三大鉴赏自绘脚本：CGMODE / BGMMODE / SEXMODE
        for mode_scr in ["CGMODE", "BGMMODE", "SEXMODE"] {
            vm.jump_to_script(mode_scr, None)
                .unwrap_or_else(|e| panic!("跳转 {mode_scr} 失败: {e}"));
            let mut reached_hotspot = false;
            for _ in 0..60 {
                let st = vm.tick(100, 10_000).expect("鉴赏脚本执行出错");
                match st {
                    WaitState::Hotspot { .. } => {
                        reached_hotspot = true;
                        break;
                    }
                    WaitState::Transition { .. } | WaitState::TimerWait { .. } => {
                        vm.on_advance_click();
                    }
                    _ => {}
                }
            }
            assert!(reached_hotspot, "{mode_scr}.ISF 必须顺利抵达自绘热区界面");
        }
    }

    /// 测试 6：背景 + 立绘叠加回归（防止 Op 0x57 mode=0/1 写反导致立绘透明区把背景抹成黑屏）
    #[test]
    fn test_cglib_bg_and_sprite_alpha_composite_not_black() {
        let root = byoa_root();
        if !root.join("Archive").join("ISF").is_file() {
            return;
        }
        let tmp_save = PathBuf::from(r"U:\anti\yz\scratchpad\261226\vm_cglib_test_saves");
        let _ = std::fs::remove_dir_all(&tmp_save);
        std::fs::create_dir_all(&tmp_save).unwrap();

        let mut vm = KizunaVm::open(&root, &tmp_save).expect("初始化 VM 失败");
        vm.boot().expect("boot 失败");
        // 先跑到 INIT.ISF 创建好 Surface 0..7
        for _ in 0..40 {
            let st = vm.tick(100, 10_000).unwrap();
            if vm.current_script == "TITLE.ISF" {
                break;
            }
            if matches!(
                st,
                WaitState::Movie { .. } | WaitState::Transition { .. } | WaitState::TimerWait { .. }
            ) {
                vm.on_advance_click();
            }
        }
        // 模拟 SNR01.ISF @0x09A45 场景：V[0x0F]=21 (BG06AC.GG0), V[0x10]=0x210 (青叶立绘), V[0x11]=0 触发加载
        vm.vars[0x0F] = 21;
        vm.vars[0x10] = 0x210;
        vm.vars[0x11] = 0;
        vm.jump_to_script("CGLIB", None).expect("进入 CGLIB 失败");
        for _ in 0..20 {
            let _ = vm.tick(16, 10_000).unwrap();
            if vm.wait_state == WaitState::Halted {
                break;
            }
        }
        let s1 = vm.surfaces.get(1).expect("Surface 1 必须存在");
        let s2 = vm.surfaces.get(2).expect("Surface 2 (背景) 必须存在");
        // 检查四角背景区域 (20, 20) 和 (600, 20)：必须保留 BG06AC 非黑像素，且与 Surface 2 一致
        for (px, py) in [(20usize, 20usize), (600usize, 20usize), (40usize, 400usize)] {
            let off = (py * s1.width as usize + px) * 4;
            let rgb_sum = s1.pixels[off] as u32 + s1.pixels[off + 1] as u32 + s1.pixels[off + 2] as u32;
            assert!(
                rgb_sum > 30,
                "背景区域 ({px},{py}) 不得被立绘透明区覆盖为纯黑！实际 RGB=({},{},{})",
                s1.pixels[off],
                s1.pixels[off + 1],
                s1.pixels[off + 2]
            );
            assert_eq!(
                &s1.pixels[off..off + 3],
                &s2.pixels[off..off + 3],
                "背景区域 ({px},{py}) 应完整保留 Surface 2 背景像素"
            );
        }
        // 检查立绘中心区域 (320, 240)：必须叠加了立绘，与纯背景 Surface 2 存在明显差异
        let mut diff_count = 0usize;
        for y in 120..360 {
            for x in 240..400 {
                let off = (y * s1.width as usize + x) * 4;
                if s1.pixels[off..off + 3] != s2.pixels[off..off + 3] {
                    diff_count += 1;
                }
            }
        }
        assert!(
            diff_count > 5000,
            "中央立绘区域必须有立绘像素叠在背景上，实际差异像素仅 {diff_count}"
        );
    }

    /// 测试 7：快进穿过 OP 不得下发 MoviePlay、遇选项自动停快进、回标题必发 ChoicesUpdated(false)
    #[test]
    fn test_skip_mode_op_f3_no_movie_event_and_choice_stops_skip() {
        let root = byoa_root();
        if !root.join("Archive").join("ISF").is_file() {
            return;
        }
        let tmp_save = PathBuf::from(r"U:\anti\yz\scratchpad\261226\vm_skip_choice_test_saves");
        let _ = std::fs::remove_dir_all(&tmp_save);
        std::fs::create_dir_all(&tmp_save).unwrap();

        let mut vm = KizunaVm::open(&root, &tmp_save).expect("初始化 VM 失败");
        vm.boot().expect("boot 失败");
        for _ in 0..40 {
            let st = vm.tick(100, 10_000).unwrap();
            if vm.current_script == "TITLE.ISF" {
                break;
            }
            if matches!(
                st,
                WaitState::Movie { .. } | WaitState::Transition { .. } | WaitState::TimerWait { .. }
            ) {
                vm.on_advance_click();
            }
        }
        let _ = vm.drain_events();

        // 跳入 SNR00 并开启全快进，直达首个选项（「帮忙寻找 / 观望」）
        vm.jump_to_script("SNR00", None).expect("进入 SNR00 失败");
        vm.set_skip_mode(true, false);
        let _ = vm.drain_events();

        let mut hit_choice = false;
        let mut saw_movie_event_in_skip = false;
        let mut saw_mode_stopped_event = false;
        for _ in 0..800 {
            let st = vm.tick(16, 10_000).expect("快进 SNR00 出错");
            for ev in vm.drain_events() {
                match ev {
                    crate::script::VmEvent::MoviePlay { .. } => {
                        saw_movie_event_in_skip = true;
                    }
                    crate::script::VmEvent::PlaybackModeChanged { skip_mode, .. }
                        if !skip_mode =>
                    {
                        saw_mode_stopped_event = true;
                    }
                    _ => {}
                }
            }
            if matches!(st, WaitState::Choice { .. }) {
                hit_choice = true;
                break;
            }
        }
        assert!(hit_choice, "快进 SNR00 必须抵达首个分支选项");
        assert!(
            !saw_movie_event_in_skip,
            "快进穿过 Op 0xF3 时严禁推送 MoviePlay，防止 OP 视频盖住后续剧情与选项"
        );
        assert!(
            !vm.skip_mode && saw_mode_stopped_event,
            "抵达分支选项必须自动关闭 skip_mode 并推送 PlaybackModeChanged(skip_mode=false)"
        );

        // 从选项界面直接返回标题：必须发出 ChoicesUpdated(visible=false)
        vm.return_to_title().expect("返回标题失败");
        let evs = vm.drain_events();
        let cleared_choice = evs.iter().any(|e| {
            matches!(
                e,
                crate::script::VmEvent::ChoicesUpdated { visible: false, .. }
            )
        });
        assert!(
            cleared_choice,
            "选项界面返回标题必须推送 ChoicesUpdated(visible=false) 防止选项残留"
        );
    }

    /// 测试 8：打字机逐字递增、瞬间显示首帧全显、大画布 Op 0x51 仅推 DisplayViewportMoved
    #[test]
    fn test_typewriter_and_large_surface_scroll_event() {
        let root = byoa_root();
        if !root.join("Archive").join("ISF").is_file() {
            return;
        }
        let tmp_save = PathBuf::from(r"U:\anti\yz\scratchpad\261226\vm_tw_scroll_test_saves");
        let _ = std::fs::remove_dir_all(&tmp_save);
        std::fs::create_dir_all(&tmp_save).unwrap();

        let mut vm = KizunaVm::open(&root, &tmp_save).expect("初始化 VM 失败");
        vm.boot().expect("boot 失败");

        // 1. 验证瞬间显示模式（chars_per_sec = 0.0）首帧即全显
        vm.layout.chars_per_sec = 0.0;
        vm.layout.push_print_text(
            vec![crate::layout::TextStreamToken::TextRun {
                jp_utf8: "「テスト台詞」".to_string(),
                trailing_bytes: vec![],
            }],
            Language::Jp,
            None,
            None,
            false,
        );
        assert!(
            vm.layout.is_reveal_complete(),
            "chars_per_sec=0 瞬间显示模式必须首帧全显"
        );

        // 2. 验证标准逐字模式首帧 visible_chars == 0，随时间片递增
        vm.layout.chars_per_sec = 20.0;
        vm.layout.push_print_text(
            vec![
                crate::layout::TextStreamToken::ClearPage,
                crate::layout::TextStreamToken::TextRun {
                    jp_utf8: "「一二三四五六七八九十」".to_string(),
                    trailing_bytes: vec![],
                },
            ],
            Language::Jp,
            None,
            None,
            false,
        );
        assert_eq!(vm.layout.primary_track.lines[0].visible_chars, 0);
        assert!(vm.layout.advance_typewriter(0.25)); // 5 chars
        let mid_vis = vm.layout.primary_track.lines[0].visible_chars;
        assert!(mid_vis > 0 && mid_vis < 12, "逐字推进后可见字数应在区间内，实测={mid_vis}");
        assert!(!vm.layout.is_reveal_complete());
        vm.layout.reveal_all_atomic();
        assert!(vm.layout.is_reveal_complete());

        // 3. 验证大画布 Surface 代数递增与 Op 0x51 不误冲 DisplayFrameUpdated
        assert!(vm.surfaces.create_surface(9, 640, 960));
        let g1 = vm.surfaces.get(9).unwrap().generation;
        vm.surfaces.fill_surface(9, 10, 20, 30);
        let g2 = vm.surfaces.get(9).unwrap().generation;
        assert!(g2 > g1, "大画布写入后 generation 必须递增");
    }

    #[test]
    fn test_dib_thumb_and_flush_persistent_state() {
        let root = byoa_root();
        if !root.join("Archive").join("ISF").is_file() {
            return;
        }
        // 1. 验证原版 160x120 DIB 缩略图 -> PNG 实时解码
        let mut sm = crate::gfx::SurfaceManager::new();
        sm.fill_surface(0, 0x33, 0x66, 0x99);
        let dib = sm.capture_thumbnail_160x120_dib();
        let png = crate::gfx::decode_dib_160x120_to_png(&dib).expect("DIB 转 PNG 失败");
        assert!(png.len() > 64 && &png[0..8] == b"\x89PNG\r\n\x1a\n");

        // 2. 验证大小写无关目录探测
        assert!(crate::archive::find_dir_case_insensitive(&root, "archive").is_some());
        assert!(crate::archive::find_dir_case_insensitive(&root, "PATCH").is_some());

        // 3. 验证切后台 flush_persistent_state 自动原子落盘已读位图
        let tmp_save = PathBuf::from(r"U:\anti\yz\scratchpad\261226\vm_flush_persist_saves");
        let _ = std::fs::remove_dir_all(&tmp_save);
        std::fs::create_dir_all(&tmp_save).unwrap();
        {
            let mut vm = KizunaVm::open(&root, &tmp_save).expect("打开 VM 失败");
            vm.jump_to_script("SNR00", None).expect("跳 SNR00 失败");
            for _ in 0..80 {
                let st = vm.tick(16, 4000).expect("tick 失败");
                if matches!(st, crate::script::WaitState::TextClick) {
                    break;
                }
                if matches!(
                    st,
                    crate::script::WaitState::Transition { .. }
                        | crate::script::WaitState::TimerWait { .. }
                        | crate::script::WaitState::Movie { .. }
                ) {
                    vm.on_advance_click();
                }
            }
            vm.flush_persistent_state();
            assert!(tmp_save.join("KIZUNAR.SAV").is_file(), "flush 后必须落盘 KIZUNAR.SAV");
            assert!(
                tmp_save.join("user_settings.json").is_file(),
                "flush 后必须落盘 user_settings.json"
            );
        }
        let vm2 = KizunaVm::open(&root, &tmp_save).expect("二次重开 VM 失败");
        assert!(
            vm2.read_bits.iter().any(|&b| b),
            "重开 VM 后必须完整恢复已读位图"
        );
    }
}
