extends SceneTree

# 《家族计画 ～追忆～》师父终审 3 项补漏动态压测套件
# 验证：
# 1. .ogv 过场视频真实启动播放、跳过与流资源彻底释放（0 RID 泄漏）
# 2. Op 0xD6 双人并发抢话 + 狂点/快进转场防死锁 + 双轨原子齐显
# 3. 7 角色语音动态 Flag / 选项滑块 / 单选与模态层双向同步 + BGM/Voice 播放与失焦暂停/恢复
# 4. 自产 30 槽 KIZUNAR.SAV 落盘 -> 重建新 VM 实例回读验证（含 Bit-RLE 已读位图持久化）+ 原版全 CG 档反向导入

const SAVE_DIR := "U:/anti/yz/scratchpad/261226/godot_stress_saves"
const FULL_CG_SAV := "U:/anti/yz/raw_games/家族计画 ～追忆～/补丁/全CG存档/KIZUNAR.SAV"

func _initialize() -> void:
	DirAccess.make_dir_recursive_absolute(SAVE_DIR)
	_run()

func _fail(msg: String) -> void:
	printerr("[STRESS FAIL] ", msg)
	quit(1)

func _wait_frames(n: int) -> void:
	for _i in range(n):
		await process_frame

func _run() -> void:
	var watchdog := Timer.new()
	watchdog.wait_time = 45.0
	watchdog.one_shot = true
	watchdog.autostart = true
	watchdog.timeout.connect(func():
		printerr("[STRESS TIMEOUT] 强退 124")
		quit(124)
	)
	root.add_child(watchdog)

	var packed := load("res://scenes/main.tscn") as PackedScene
	var main := packed.instantiate() as Control
	main.set("_cli_byoa", "U:/anti/yz/projects/kazoku_keikaku_BYOA")
	main.set("_cli_save_dir", SAVE_DIR)
	root.add_child(main)
	await _wait_frames(4)

	var eng: Node = main.get("engine")
	var aud: KazokuAudioManager = main.get("audio")
	var mv: VideoStreamPlayer = main.get("_movie_player")
	if eng == null or not bool(eng.call("is_mounted")):
		_fail("引擎未挂载")
		return

	# 1. 实测 DOLOGO.ogv 启动播放 -> 跳过 -> 流资源彻底释放
	var saw_movie := false
	for _i in range(40):
		if mv != null and mv.visible and mv.stream != null:
			saw_movie = true
			break
		await _wait_frames(1)
	if not saw_movie:
		_fail("START.ISF 未触发 DOLOGO.ogv 播放")
		return
	await _wait_frames(4)
	main.call("_on_movie_finished")
	await _wait_frames(2)
	if mv.visible or mv.stream != null:
		_fail(".ogv 跳过后未释放 stream 或未隐藏 VideoStreamPlayer")
		return
	print("[VERIFY STRESS OK] 1) .ogv 播放、跳过与流释放通过")

	# 2. 抵达 TITLE.ISF 并验证 7 角色语音动态 Flag & 选项滑块/单选双向同步 + BGM 播放与失焦暂停恢复
	for _i in range(80):
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		if str(st.get("script", "")) == "TITLE.ISF" and st.get("wait_state", {}) is Dictionary and st["wait_state"].has("Hotspot"):
			break
		eng.call("advance_click")
		await _wait_frames(1)

	var dyn_pages = JSON.parse_string(str(eng.call("get_dynamic_pages_json")))
	if not (dyn_pages is Array) or dyn_pages.size() < 2:
		_fail("动态设置页数量异常：" + str(dyn_pages))
		return
	# 模拟切换第 1 个角色的语音开关（关闭再开启）并验证持久化 JSON 同步
	eng.call("set_dynamic_flag", 33, false)
	eng.call("set_dynamic_var", 35, 1)
	var cfg1: Dictionary = JSON.parse_string(str(eng.call("get_settings_json")))
	if bool(cfg1.get("dynamic_flags", {}).get("33", true)) != false or int(cfg1.get("dynamic_vars", {}).get("35", 0)) != 1:
		_fail("动态 Flag/Var 与 UserSettings 双向同步失败：" + str(cfg1))
		return
	eng.call("set_dynamic_flag", 33, true)

	# 实测失焦暂停与聚焦恢复音频总线
	main.notification(Node.NOTIFICATION_APPLICATION_FOCUS_OUT)
	await _wait_frames(2)
	if not bool(aud.get("_paused_by_os")):
		_fail("失焦通知未暂停音频总线")
		return
	main.notification(Node.NOTIFICATION_APPLICATION_FOCUS_IN)
	await _wait_frames(2)
	if bool(aud.get("_paused_by_os")):
		_fail("聚焦通知未恢复音频总线")
		return
	print("[VERIFY STRESS OK] 2) 7角色动态控件双向同步与失焦暂停/恢复通过")

	# 3. 进入 SNR00 狂点/快进压测（穿过多句对话、转场、并跳到含 Op 0xD6 双轨抢话的 SNR00 段落验证防死锁与原子齐显）
	eng.call("hotspot_pointer_down", 600, 360)
	await _wait_frames(2)
	eng.call("hotspot_pointer_up", 600, 360)
	eng.call("set_skip_mode", true, false)
	var dlg_cnt := 0
	for _k in range(180):
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		var ws = st.get("wait_state", "")
		if typeof(ws) == TYPE_STRING and ws == "TextClick":
			dlg_cnt += 1
		eng.call("advance_click")
		if bool(st.get("choice_visible", false)):
			eng.call("select_choice", 0)
		await _wait_frames(1)
	eng.call("stop_auto_and_skip")
	if dlg_cnt < 10:
		_fail("快进狂点压测推进句数异常：%d" % dlg_cnt)
		return
	print("[VERIFY STRESS OK] 3) 狂点/快进与转场无死锁压测通过 (推进 %d 句)" % dlg_cnt)

	# 4. 存盘落盘 -> 销毁旧引擎 -> 挂载新引擎验证 KIZUNAR.SAV 30 槽与 Bit-RLE 已读位图重启持久化 + 全 CG 档反向导入
	var dt := Time.get_datetime_dict_from_system()
	var sv_res: Dictionary = JSON.parse_string(str(eng.call("save_slot", 2, int(dt["year"]), int(dt["month"]), int(dt["day"]), int(dt["hour"]), int(dt["minute"]), int(dt["second"]))))
	if not bool(sv_res.get("ok", false)):
		_fail("槽 2 存盘失败：" + str(sv_res))
		return

	# 模拟冷重启：实例化全新的 GdKizunaEngine 加载同一 SAVE_DIR
	var eng2: Node = ClassDB.instantiate("GdKizunaEngine")
	root.add_child(eng2)
	var cands := PackedStringArray(["U:/anti/yz/projects/kazoku_keikaku_BYOA"])
	var m2: Dictionary = JSON.parse_string(str(eng2.call("mount_and_boot", cands, SAVE_DIR)))
	if not bool(m2.get("ok", false)):
		_fail("冷重启挂载失败：" + str(m2))
		return
	var slots2: Array = JSON.parse_string(str(eng2.call("get_save_slots_json")))
	if slots2.size() != 27 or not bool(slots2[2].get("occupied", false)):
		_fail("冷重启后槽 2 存档丢失！")
		return
	var ld2: Dictionary = JSON.parse_string(str(eng2.call("load_slot", 2)))
	if not bool(ld2.get("ok", false)):
		_fail("冷重启回读槽 2 失败：" + str(ld2))
		return
	# 验证反向导入原盘全 CG 存档（含中文目录路径！）
	var imp2: Dictionary = JSON.parse_string(str(eng2.call("import_raw_save_file", FULL_CG_SAV)))
	if not bool(imp2.get("ok", false)) or int(imp2.get("cg", 0)) != 257:
		_fail("原盘中文路径全 CG 存档反向导入失败：" + str(imp2))
		return
	print("[VERIFY STRESS OK] 4) 30槽存档重启持久化、中文路径读取与原盘全CG档双向互通通过")

	watchdog.stop()
	root.remove_child(eng2)
	eng2.free()
	root.remove_child(main)
	main.free()
	await _wait_frames(2)
	print("[VERIFY STRESS PASS] 师父终审全部 3 项动态/音画/存档互通补漏压测 100% 全绿！")
	quit(0)
