extends SceneTree

# 《家族计画 ～追忆～》标题界面真实鼠标输入全链路回归测试
# 验证：
# 1. 真实 InputEventMouseButton + 同帧伪 InputEventScreenTouch(DEVICE_ID_EMULATION) 不吞热区点击；
# 2. 标题热区 1（继续游戏 0xE5）弹出读档框，关闭后 VM 恢复 Hotspot 不死锁；
# 3. 标题热区 2（鉴赏/物置）正常翻牌进入子菜单；
# 4. 标题热区 0（开始游戏）即使抬手后同帧抖动 MouseMotion 移出热区也不吞点击，稳定进 SNR00.ISF；
# 5. 标题热区 3（结束游戏）触发 Halted 并干净退出。

const SAVE_DIR := "U:/anti/yz/scratchpad/261226/godot_title_mouse_saves"

var _main: Control = null

func _initialize() -> void:
	DirAccess.make_dir_recursive_absolute(SAVE_DIR)
	_run()

func _fail(msg: String) -> void:
	printerr("[VERIFY FAIL] ", msg)
	quit(1)

func _wait_frames(n: int) -> void:
	for _i in range(n):
		await process_frame

func _stage_to_vp(sx: float, sy: float) -> Vector2:
	return Vector2(160.0 + sx * 1.5, sy * 1.5)

func _send_mouse_click_with_emulated_touch(sx: float, sy: float, jitter_away_after_up: bool = false) -> void:
	var vp := _stage_to_vp(sx, sy)

	# 1. 移动悬停
	var mv := InputEventMouseMotion.new()
	mv.position = vp
	mv.device = 0
	_main.call("_input", mv)
	await _wait_frames(2)

	# 2. 鼠标按下 + 同帧伪触摸按下（模拟旧 bug 环境验证双重拦截）
	var down := InputEventMouseButton.new()
	down.button_index = MOUSE_BUTTON_LEFT
	down.pressed = true
	down.position = vp
	down.device = 0
	_main.call("_input", down)

	var fake_down := InputEventScreenTouch.new()
	fake_down.index = 0
	fake_down.pressed = true
	fake_down.position = vp
	fake_down.device = InputEvent.DEVICE_ID_EMULATION
	_main.call("_input", fake_down)

	await _wait_frames(2)

	# 3. 鼠标抬起 + 同帧伪触摸抬起
	var up := InputEventMouseButton.new()
	up.button_index = MOUSE_BUTTON_LEFT
	up.pressed = false
	up.position = vp
	up.device = 0
	_main.call("_input", up)

	var fake_up := InputEventScreenTouch.new()
	fake_up.index = 0
	fake_up.pressed = false
	fake_up.position = vp
	fake_up.device = InputEvent.DEVICE_ID_EMULATION
	_main.call("_input", fake_up)

	# 4. 可选：抬起后同帧鼠标抖动移出热区，验证不会覆写高优先级 Click 事件
	if jitter_away_after_up:
		var mv_out := InputEventMouseMotion.new()
		mv_out.position = _stage_to_vp(10.0, 10.0)
		mv_out.device = 0
		_main.call("_input", mv_out)

func _wait_title_hotspot(eng: Node) -> bool:
	for _i in range(100):
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		if str(st.get("script", "")) == "TITLE.ISF" and st.get("wait_state", {}) is Dictionary and st["wait_state"].has("Hotspot"):
			return true
		_main.call("_on_movie_finished")
		eng.call("advance_click")
		await _wait_frames(2)
	return false

func _run() -> void:
	var watchdog := Timer.new()
	watchdog.wait_time = 40.0
	watchdog.one_shot = true
	watchdog.autostart = true
	watchdog.timeout.connect(func():
		printerr("[VERIFY TIMEOUT] 超时强退 124")
		quit(124)
	)
	root.add_child(watchdog)

	var packed := load("res://scenes/main.tscn") as PackedScene
	if packed == null:
		_fail("加载 main.tscn 失败")
		return
	_main = packed.instantiate() as Control
	_main.set("_cli_byoa", "U:/anti/yz/projects/kazoku_keikaku_BYOA")
	_main.set("_cli_save_dir", SAVE_DIR)
	root.add_child(_main)
	await _wait_frames(6)

	var eng: Node = _main.get("engine")
	var modal: KazokuModalUi = _main.get("modal_ui")
	if eng == null or not bool(eng.call("is_mounted")):
		_fail("引擎未挂载")
		return

	if not await _wait_title_hotspot(eng):
		_fail("未抵达 TITLE.ISF 热区待机")
		return
	print("[VERIFY OK] 1. 抵达 TITLE.ISF")

	# 2. 点击热区 1（继续游戏 558..585, 308..455 -> 中心 571, 380）
	await _send_mouse_click_with_emulated_touch(571.0, 380.0, true)
	var opened_load := false
	for _i in range(60):
		await _wait_frames(2)
		if modal.is_any_modal_open():
			opened_load = true
			break
		eng.call("advance_click")
	if not opened_load:
		_fail("点击标题「继续游戏」后未弹出读档窗口！状态=" + str(eng.call("get_status_json")))
		return
	print("[VERIFY OK] 2. 点击「继续游戏」成功弹出读档窗口")

	# 关闭读档窗口，验证恢复到 TITLE.ISF Hotspot 不死锁
	modal.close_modal()
	await _wait_frames(8)
	var recovered := false
	for _i in range(40):
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		if str(st.get("script", "")) == "TITLE.ISF" and st.get("wait_state", {}) is Dictionary and st["wait_state"].has("Hotspot"):
			recovered = true
			break
		eng.call("advance_click")
		await _wait_frames(2)
	if not recovered:
		_fail("关闭读档窗口后未恢复标题热区循环！状态=" + str(eng.call("get_status_json")))
		return
	print("[VERIFY OK] 3. 关闭读档窗口后成功恢复标题循环")

	# 4. 点击热区 2（鉴赏/物置 528..555, 308..455 -> 中心 541, 380），验证翻牌进入鉴赏子菜单
	await _send_mouse_click_with_emulated_touch(541.0, 380.0, true)
	var entered_omake := false
	for _i in range(60):
		await _wait_frames(2)
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		# 翻牌后会跳至 L[58] (pc >= 0x0F2D)
		if str(st.get("script", "")) == "TITLE.ISF" and int(st.get("pc", 0)) >= 0x0F2D:
			entered_omake = true
			break
		eng.call("advance_click")
	if not entered_omake:
		_fail("点击标题「鉴赏/物置」后未能进入子菜单！状态=" + str(eng.call("get_status_json")))
		return
	print("[VERIFY OK] 4. 点击「鉴赏/物置」成功翻牌进入子菜单")

	# 5. 返回标题后点击热区 0（开始游戏 588..615, 308..455 -> 中心 601, 380）
	eng.call("return_to_title")
	if not await _wait_title_hotspot(eng):
		_fail("返回标题失败")
		return
	await _send_mouse_click_with_emulated_touch(601.0, 380.0, true)
	var entered_snr := false
	for _i in range(90):
		await _wait_frames(2)
		var st: Dictionary = JSON.parse_string(str(eng.call("get_status_json")))
		if str(st.get("script", "")) == "SNR00.ISF":
			entered_snr = true
			break
		eng.call("advance_click")
	if not entered_snr:
		_fail("点击标题「开始游戏」后未能进入 SNR00.ISF！状态=" + str(eng.call("get_status_json")))
		return
	print("[VERIFY OK] 5. 点击「开始游戏」成功进入 SNR00.ISF")

	# 6. 返回标题后点击热区 3（结束游戏 498..525, 308..455 -> 中心 511, 380）
	eng.call("return_to_title")
	if not await _wait_title_hotspot(eng):
		_fail("返回标题失败")
		return
	var halt_seen := false
	_main.tree_exiting.connect(func(): halt_seen = true)
	await _send_mouse_click_with_emulated_touch(511.0, 380.0, true)
	# 推进过 L[49] 的 500ms 延迟与黑屏淡出，验证 main.gd 触发退出
	for _i in range(90):
		if halt_seen:
			break
		await _wait_frames(2)
		if is_instance_valid(eng):
			eng.call("advance_click")
	if halt_seen:
		print("[VERIFY OK] 6. 点击「结束游戏」成功触发 Halted 并干净退出")
		return
	_fail("点击「结束游戏」后未能触发 Halted！状态=" + str(eng.call("get_status_json")))
