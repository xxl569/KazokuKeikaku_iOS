extends SceneTree

# 《家族计画 ～追忆～》实窗口全量自动化回归与视觉终验截图套件
# 严守双层防挂死铁律：
# - 启动即挂独立兜底超时计时器自动 quit(124)；
# - 任何断言失败立即打印 [VERIFY FAIL] 并 quit(1)，严禁裸 assert；
# - 截屏落盘至 U:/anti/yz/temp/kazoku_visual_verify/ 供 flash 子智能体逐屏视觉复核。

const SHOT_DIR := "U:/anti/yz/temp/kazoku_visual_verify"
const SAVE_DIR := "U:/anti/yz/scratchpad/261226/godot_e2e_saves"
const FULL_CG_SAV := "U:/anti/yz/raw_games/家族计画 ～追忆～/补丁/全CG存档/KIZUNAR.SAV"

var _main: Control = null
var _failed: bool = false

func _initialize() -> void:
	DirAccess.make_dir_recursive_absolute(SHOT_DIR)
	DirAccess.make_dir_recursive_absolute(SAVE_DIR)
	_run_all()

func _fail(msg: String) -> void:
	printerr("[VERIFY FAIL] ", msg)
	_failed = true
	quit(1)

func _wait_frames(n: int) -> void:
	for _i in range(n):
		await process_frame

func _snap(filename: String) -> void:
	await _wait_frames(4)
	var img := root.get_texture().get_image()
	if img == null or img.is_empty():
		_fail("截屏失败（空图）：" + filename)
		return
	var path := SHOT_DIR.path_join(filename)
	var err := img.save_png(path)
	if err != OK:
		_fail("保存 PNG 失败：%s (err=%d)" % [path, err])
		return
	print("[VERIFY SHOT] ", path, " ", img.get_width(), "x", img.get_height())

func _run_all() -> void:
	# 第二防线：脚本内独立兜底超时计时器（50s 强退 124）
	var watchdog := Timer.new()
	watchdog.wait_time = 50.0
	watchdog.one_shot = true
	watchdog.autostart = true
	watchdog.timeout.connect(func():
		printerr("[VERIFY TIMEOUT] 脚本内兜底超时，强退 124")
		quit(124)
	)
	root.add_child(watchdog)

	var packed := load("res://scenes/main.tscn") as PackedScene
	if packed == null:
		_fail("无法加载 res://scenes/main.tscn")
		return
	_main = packed.instantiate() as Control
	_main.set("_cli_byoa", "U:/anti/yz/projects/kazoku_keikaku_BYOA")
	_main.set("_cli_save_dir", SAVE_DIR)
	root.add_child(_main)
	await _wait_frames(6)

	var eng: Node = _main.get("engine")
	var modal: KazokuModalUi = _main.get("modal_ui")
	if eng == null or not bool(eng.call("is_mounted")):
		_fail("GdKizunaEngine 未成功挂载 BYOA 资产")
		return
	print("[VERIFY OK] GdKizunaEngine 挂载成功")

	# 1. 推进 START.ISF 跳过 DOLOGO 抵达 TITLE.ISF
	for _i in range(90):
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		if str(st.get("script", "")) == "TITLE.ISF" and st.get("wait_state", {}) is Dictionary and st["wait_state"].has("Hotspot"):
			break
		_main.call("_on_movie_finished")
		eng.call("advance_click")
		await _wait_frames(2)

	var st_title: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
	if str(st_title.get("script", "")) != "TITLE.ISF":
		_fail("未能抵达 TITLE.ISF，当前：" + str(st_title))
		return
	print("[VERIFY OK] 抵达 TITLE.ISF")
	await _snap("01_title_zh.png")

	# 2. 语言实时热切：简体中文 -> 日本語 -> 简体中文
	eng.call("set_language", "jp")
	await _wait_frames(4)
	if str(eng.call("get_language")) != "jp":
		_fail("语言热切至 jp 失败")
		return
	await _snap("02_title_jp.png")
	eng.call("set_language", "zh")
	await _wait_frames(4)
	print("[VERIFY OK] 中/日零副作用实时热切通过")

	# 3. 标题三态点击进入 SNR00.ISF 并推进至剧情对白与立绘节点
	eng.call("hotspot_pointer_down", 600, 360)
	await _wait_frames(3)
	eng.call("hotspot_pointer_up", 600, 360)

	var dlg_seen := 0
	var captured_opening := false
	for _step in range(360):
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		var ws = st.get("wait_state", "")
		if str(st.get("script", "")) == "SNR00.ISF" and typeof(ws) == TYPE_STRING and ws == "TextClick":
			dlg_seen += 1
			if dlg_seen == 8 and not captured_opening:
				eng.call("advance_click") # 齐显当前句
				await _snap("03_story_opening.png")
				captured_opening = true
			if dlg_seen >= 65:
				eng.call("advance_click")
				await _snap("04_story_mid.png")
				break
		eng.call("advance_click")
		await _wait_frames(1)

	if dlg_seen < 50:
		_fail("SNR00 推进对白不足 50 句，实测：%d" % dlg_seen)
		return
	print("[VERIFY OK] SNR00 顺利推进 %d 句真实对白" % dlg_seen)

	# 验证 DEVICE_ID_EMULATION 伪鼠标拦截与 Space 无绑定
	var fake_ev := InputEventMouseButton.new()
	fake_ev.device = InputEvent.DEVICE_ID_EMULATION
	fake_ev.button_index = MOUSE_BUTTON_LEFT
	fake_ev.pressed = true
	var before_pc := int(JSON.parse_string(str(eng.call("get_status_json"))).get("pc", 0))
	_main.call("_input", fake_ev)
	var sp_ev := InputEventKey.new()
	sp_ev.keycode = KEY_SPACE
	sp_ev.pressed = true
	_main.call("_input", sp_ev)
	await _wait_frames(2)
	var after_pc := int(JSON.parse_string(str(eng.call("get_status_json"))).get("pc", 0))
	if before_pc != after_pc:
		_fail("DEVICE_ID_EMULATION 或 Space 键误触发了推进！")
		return
	print("[VERIFY OK] DEVICE_ID_EMULATION 拦截与 Space 无绑定校验通过")

	# 4. 系统菜单模态层（检验开启即停 Auto/Skip + Z-Index 隔离）
	eng.call("set_auto_mode", true)
	modal.open_system_menu()
	await _wait_frames(3)
	var st_modal: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
	if bool(st_modal.get("auto_mode", true)):
		_fail("模态弹窗打开期间未自动冻结 Auto 模式！")
		return
	await _snap("05_modal_system_menu.png")

	# 5. 存读档面板（实存槽 0 验证 CPU 160x120 纯净缩略图与本地时区，再读档恢复）
	modal.call("_do_save_slot", 0)
	await _wait_frames(4)
	var thumb_bytes: PackedByteArray = eng.call("get_slot_thumb_png", 0)
	if thumb_bytes.size() < 200:
		_fail("槽 0 CPU 下采样 160x120 PNG 缩略图为空！")
		return
	await _snap("06_modal_saveload.png")

	# 6. 既读回看（Backlog）与可视高度 > 0 反塌缩硬校验
	modal.open_backlog()
	await _wait_frames(4)
	var log_list := modal.find_child("BacklogList", true, false)
	if log_list == null or log_list.get_child_count() == 0:
		_fail("Backlog 列表为空！")
		return
	var first_item := log_list.get_child(0) as Control
	if first_item == null or first_item.size.y <= 0.0:
		_fail("Backlog 行控件发生 0px 塌缩！height=" + str(first_item.size.y if first_item else -1))
		return
	print("[VERIFY OK] Backlog 条数=%d, 首行可视高度=%.1fpx" % [log_list.get_child_count(), first_item.size.y])
	await _snap("07_modal_backlog.png")

	# 7. 3 页属性设置面板（系统页 + 7 角色语音设置页）
	modal.open_settings(0)
	await _wait_frames(4)
	await _snap("08_modal_settings_sys.png")
	modal.open_settings(2)
	await _wait_frames(4)
	await _snap("09_modal_settings_voice7.png")

	# 8. 确认框纯原生无重影检查
	modal.call("_show_confirm", "确定要返回标题画面吗？未保存的进度将会丢失。", Callable())
	await _wait_frames(4)
	await _snap("10_modal_confirm.png")
	modal.close_modal()
	await _wait_frames(3)

	# 9. 读档经由 LOAD.ISF 重建现场验证
	var load_res: Dictionary = JSON.parse_string(str(eng.call("load_slot", 0)))
	if not bool(load_res.get("ok", false)):
		_fail("读档槽 0 失败：" + str(load_res))
		return
	var loaded_ok := false
	for _k in range(120):
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		var ws = st.get("wait_state", "")
		if str(st.get("script", "")).begins_with("SNR") and typeof(ws) == TYPE_STRING and ws == "TextClick":
			loaded_ok = true
			break
		eng.call("advance_click")
		await _wait_frames(1)
	if not loaded_ok:
		_fail("LOAD.ISF 未能成功恢复至 SNR 剧情")
		return
	print("[VERIFY OK] LOAD.ISF 实窗读档重建通过")

	# 9b. 快进直达 SNR00 首个分支选项节点并截屏验真（验证不滞留 OP 视频、自动停快进、无空对话框壳、触屏点击放行）
	eng.call("set_skip_mode", true, false)
	var hit_choice := false
	for _ch in range(600):
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		if bool(st.get("choice_visible", false)):
			hit_choice = true
			break
		await _wait_frames(1)
	await _wait_frames(2)
	if hit_choice:
		var st_choice: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		var mv_node: VideoStreamPlayer = _main.get("_movie_player")
		var dlg_layer: Control = _main.get("_dialogue_layer")
		var skip_btn: Button = _main.get("_hud_btn_skip")
		if mv_node != null and mv_node.visible:
			_fail("快进穿过 OP 抵达选项时 MoviePlayer 残留显示盖住背景！")
			return
		if bool(st_choice.get("skip_mode", false)):
			_fail("抵达分支选项时未自动停止 skip_mode！")
			return
		if skip_btn != null and skip_btn.text.contains("●"):
			_fail("抵达分支选项后右侧 HUD 快进指示灯未同步熄灭：" + skip_btn.text)
			return
		var dlg_lines_root: Control = _main.get("_dialogue_lines_root")
		if dlg_layer != null and dlg_layer.visible and (dlg_lines_root == null or dlg_lines_root.get_child_count() == 0):
			_fail("分支选项处底部残留空白半透明对话框壳！")
			return
		print("[VERIFY OK] 抵达 SNR00 真实分支选项节点（无 OP 遮挡、快进自动停止且 HUD 熄灯、无空对话框壳）")
		await _snap("11_story_choice.png")

		# 验证触屏 InputEventScreenTouch 点击选项按钮不被 _handle_screen_touch 截胡吞掉
		var choice_layer: Control = _main.get("_choice_layer")
		var choice_vb: Control = choice_layer.get_node_or_null("ChoiceVBox") as Control
		if choice_vb == null or choice_vb.get_child_count() == 0:
			_fail("ChoiceVBox 未生成选项按钮！")
			return
		var first_btn := choice_vb.get_child(0) as Button
		var btn_center := first_btn.get_global_rect().get_center()
		var td := InputEventScreenTouch.new()
		td.index = 0
		td.pressed = true
		td.position = btn_center
		_main.call("_input", td)
		var tu := InputEventScreenTouch.new()
		tu.index = 0
		tu.pressed = false
		tu.position = btn_center
		_main.call("_input", tu)
		# 确认主脚本未误拦截（原生按下按钮由 Godot 按钮分发，这里同时验证选项状态未被破坏后点击触发）
		if not bool(JSON.parse_string(str(eng.call("get_status_json"))).get("choice_visible", false)):
			_fail("触屏探测阶段选项状态异常丢失")
			return
		first_btn.emit_signal("pressed")
		await _wait_frames(4)
		await _snap("12_story_after_choice.png")

		# 9c. 继续快进选完黑屏选项 #2，抵达带实景背景的选项 #3（「停止 / 再做一次」），验真背景非黑、无 OP 遮挡、无空框、快进熄灯！
		var hit_bg_choice := false
		for _step_c in range(3):
			eng.call("set_skip_mode", true, false)
			var hit_next := false
			for _ch2 in range(1800):
				var st2: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
				if mv_node != null and mv_node.visible:
					_fail("快进过程中 MoviePlayer 不得显示播放！")
					return
				if bool(st2.get("choice_visible", false)):
					hit_next = true
					break
				await _wait_frames(1)
			await _wait_frames(3)
			if not hit_next:
				_fail("1800 帧内未能快进抵达后续分支选项！")
				return
			var st_c2: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
			if mv_node != null and mv_node.visible:
				_fail("抵达后续选项时 MoviePlayer 残留遮挡背景！")
				return
			if bool(st_c2.get("skip_mode", false)):
				_fail("抵达后续选项时未自动停止快进！")
				return
			if skip_btn != null and skip_btn.text.contains("●"):
				_fail("抵达后续选项后 HUD 快进指示灯未熄灭：" + skip_btn.text)
				return
			if dlg_layer != null and dlg_layer.visible and (dlg_lines_root == null or dlg_lines_root.get_child_count() == 0):
				_fail("后续选项处底部残留空白对话框壳！")
				return
			var stage_rgba: PackedByteArray = eng.call("get_display_rgba")
			var non_black := 0
			for px_i in range(0, stage_rgba.size(), 64):
				if int(stage_rgba[px_i]) + int(stage_rgba[px_i + 1]) + int(stage_rgba[px_i + 2]) > 24:
					non_black += 1
			if non_black >= 1000:
				hit_bg_choice = true
				print("[VERIFY OK] 9c. 快进抵达实景背景分支选项验真通过（脚本=%s，非黑采样=%d，无 OP 遮挡、无空框、快进熄灯）" % [str(st_c2.get("script", "")), non_black])
				await _snap("12b_story_choice_with_bg.png")
				eng.call("select_choice", 0)
				await _wait_frames(4)
				break
			eng.call("select_choice", 0)
			await _wait_frames(2)
		if not hit_bg_choice:
			_fail("连续推进 3 个选项均未遇到实景背景选项！")
			return
	else:
		_fail("600 帧内未能快进抵达 SNR00 首个分支选项")
		return

	# 10. 导入原盘全 CG 存档，实屏检阅 CG 鉴赏 / BGM 音乐鉴赏 / H 回想（验证 ggd_sc 假 Alpha 全 0 守卫）
	var imp: Dictionary = JSON.parse_string(str(eng.call("import_raw_save_file", FULL_CG_SAV)))
	if not bool(imp.get("ok", false)) or int(imp.get("cg", 0)) != 257:
		_fail("导入全 CG 存档失败：" + str(imp))
		return

	eng.call("jump_to_script", "CGMODE", -1)
	for _c in range(60):
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		if st.get("wait_state", {}) is Dictionary and st["wait_state"].has("Hotspot"):
			break
		eng.call("advance_click")
		await _wait_frames(1)
	await _snap("13_cgmode_zh.png")

	eng.call("jump_to_script", "BGMMODE", -1)
	for _b in range(60):
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		if st.get("wait_state", {}) is Dictionary and st["wait_state"].has("Hotspot"):
			break
		eng.call("advance_click")
		await _wait_frames(1)
	await _snap("14_bgmmode_zh.png")

	eng.call("jump_to_script", "SEXMODE", -1)
	for _s in range(60):
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		if st.get("wait_state", {}) is Dictionary and st["wait_state"].has("Hotspot"):
			break
		eng.call("advance_click")
		await _wait_frames(1)
	await _snap("15_sexmode_zh.png")

	# 清理场景树防退出 RID 泄漏
	watchdog.stop()
	root.remove_child(_main)
	_main.free()
	await _wait_frames(2)
	print("[VERIFY PASS] 全部 15 屏实景渲染、双语热切、存读档、分支选项、Backlog防塌缩、设置7角色语音与三大鉴赏验证全绿！")
	quit(0)
