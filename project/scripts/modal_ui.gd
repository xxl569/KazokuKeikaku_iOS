extends Control
class_name KazokuModalUi

# 《家族计画 ～追忆～》全局高 Z-Index 全屏模态层（替代 PC 原版全部 Win32 控件与 PopupMenu 131）
# 严格遵守：
# - Z=80 高不透明度全屏遮罩拦截全部底层点击/滚轮/热区穿透；
# - Z=100 系统菜单 / 27槽存读档 / 3页设置（含7角色独立语音开关）/ 512行回看 / 帮助页；
# - Z=120 纯原生风格确认框（严禁叠贴原版含文字贴图防重影）；
# - Z=140 Toast 与 BYOA 外置资产指引页。

signal modal_visibility_changed(is_open: bool)
signal action_requested(action_name: String, payload: Variant)

var _engine: Node = null
var _audio: KazokuAudioManager = null
var _font: Font = null

var _backdrop: ColorRect
var _panel_root: Control
var _confirm_root: Control
var _toast_label: Label
var _byoa_root: Control

var _current_modal: String = ""
var _save_mode: String = "load" # "save" | "load"
var _save_page: int = 0 # 0..2 (3页×9槽=27槽)
var _settings_tab: int = 0 # 0=系统设置, 1=选项设置, 2=语音设置
var _confirm_callback: Callable = Callable()

# 缓存缩略图纹理并在关闭/_exit_tree显式释放防 GPU RID 泄漏
var _thumb_textures: Dictionary = {}
var _toast_timer: Timer = null

func setup(engine: Node, audio: KazokuAudioManager, ui_font: Font) -> void:
	_engine = engine
	_audio = audio
	_font = ui_font
	_build_layers()

func is_any_modal_open() -> bool:
	return _current_modal != "" or (_confirm_root != null and _confirm_root.visible) or (_byoa_root != null and _byoa_root.visible)

func _lang() -> String:
	if _engine != null and _engine.has_method("get_language"):
		return str(_engine.call("get_language"))
	return "zh"

func _t(zh: String, jp: String) -> String:
	return jp if _lang() == "jp" else zh

func _build_layers() -> void:
	mouse_filter = Control.MOUSE_FILTER_IGNORE
	set_anchors_preset(Control.PRESET_FULL_RECT)

	_backdrop = ColorRect.new()
	_backdrop.name = "ModalBackdrop"
	_backdrop.z_index = 80
	_backdrop.color = Color(0.03, 0.04, 0.07, 0.86)
	_backdrop.set_anchors_preset(Control.PRESET_FULL_RECT)
	_backdrop.mouse_filter = Control.MOUSE_FILTER_STOP
	_backdrop.visible = false
	_backdrop.gui_input.connect(_on_backdrop_input)
	add_child(_backdrop)

	_panel_root = Control.new()
	_panel_root.name = "ModalPanelRoot"
	_panel_root.z_index = 100
	_panel_root.set_anchors_preset(Control.PRESET_FULL_RECT)
	_panel_root.mouse_filter = Control.MOUSE_FILTER_IGNORE
	_panel_root.visible = false
	add_child(_panel_root)

	_confirm_root = Control.new()
	_confirm_root.name = "ConfirmDialogRoot"
	_confirm_root.z_index = 120
	_confirm_root.set_anchors_preset(Control.PRESET_FULL_RECT)
	_confirm_root.mouse_filter = Control.MOUSE_FILTER_STOP
	_confirm_root.visible = false
	add_child(_confirm_root)

	_byoa_root = Control.new()
	_byoa_root.name = "ByoaGuideRoot"
	_byoa_root.z_index = 140
	_byoa_root.set_anchors_preset(Control.PRESET_FULL_RECT)
	_byoa_root.mouse_filter = Control.MOUSE_FILTER_STOP
	_byoa_root.visible = false
	add_child(_byoa_root)

	_toast_label = Label.new()
	_toast_label.name = "ToastLabel"
	_toast_label.z_index = 145
	_toast_label.horizontal_alignment = HORIZONTAL_ALIGNMENT_CENTER
	_toast_label.vertical_alignment = VERTICAL_ALIGNMENT_CENTER
	_toast_label.position = Vector2(390, 26)
	_toast_label.size = Vector2(500, 44)
	_toast_label.visible = false
	_style_label(_toast_label, 20, Color(1, 0.96, 0.86))
	var toast_sb := _make_box_style(Color(0.08, 0.10, 0.16, 0.94), Color(0.82, 0.72, 0.45, 0.9), 2, 8)
	_toast_label.add_theme_stylebox_override("normal", toast_sb)
	add_child(_toast_label)

	_toast_timer = Timer.new()
	_toast_timer.one_shot = true
	_toast_timer.process_mode = Node.PROCESS_MODE_PAUSABLE
	_toast_timer.timeout.connect(func(): _toast_label.visible = false)
	add_child(_toast_timer)

func _on_backdrop_input(event: InputEvent) -> void:
	if event is InputEventMouseButton and event.pressed and event.button_index == MOUSE_BUTTON_RIGHT:
		if _confirm_root.visible:
			_close_confirm()
		else:
			close_modal()
		get_viewport().set_input_as_handled()

func show_toast(msg: String) -> void:
	_toast_label.text = msg
	_toast_label.visible = true
	_toast_timer.start(2.0)

func close_modal() -> void:
	_clear_children(_panel_root)
	_clear_thumbs()
	_close_confirm()
	_current_modal = ""
	_panel_root.visible = false
	_backdrop.visible = _byoa_root.visible
	modal_visibility_changed.emit(is_any_modal_open())

func _close_confirm() -> void:
	_clear_children(_confirm_root)
	_confirm_root.visible = false
	_confirm_callback = Callable()

func refresh_if_open() -> void:
	if _current_modal == "":
		return
	match _current_modal:
		"system_menu": open_system_menu()
		"save": open_save_load("save")
		"load": open_save_load("load")
		"settings": open_settings(_settings_tab)
		"backlog": open_backlog()
		"help": open_help()

# === 1. 右键 12 项系统菜单（1:1 复刻 PE Menu 131 + 移动端中/日热切） ===

func open_system_menu() -> void:
	_open_modal_shell("system_menu")
	var status: Dictionary = _get_status()
	var save_en: bool = bool(status.get("save_enabled", false))
	var scr: String = str(status.get("script", ""))
	var ws = status.get("wait_state", "")
	var story_pb_ok: bool = not (scr in ["TITLE.ISF", "CGMODE.ISF", "BGMMODE.ISF", "SEXMODE.ISF"])
	if ws is Dictionary and (ws.has("Hotspot") or ws.has("Choice") or ws.has("Movie") or ws.has("SystemDialog")):
		story_pb_ok = false
	var is_zh: bool = _lang() == "zh"

	var box := _make_centered_panel(Vector2(660, 560), _t("系统菜单", "システムメニュー"))
	var grid := GridContainer.new()
	grid.columns = 2
	grid.add_theme_constant_override("h_separation", 18)
	grid.add_theme_constant_override("v_separation", 12)
	grid.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	grid.size_flags_vertical = Control.SIZE_EXPAND_FILL
	box.add_child(grid)

	var items := [
		[_t("保存进度 (SAVE)", "セーブ (SAVE)"), "open_save", save_en],
		[_t("读取进度 (LOAD)", "ロード (LOAD)"), "open_load", true],
		[_t("既读回看 (Backlog)", "既読テキスト (Backlog)"), "open_backlog", true],
		[_t("属性设置 (Settings)", "プロパティ (設定)"), "open_settings", true],
		[_t("强制快进 (Ctrl)", "早送り (Ctrl)"), "toggle_skip_all", story_pb_ok],
		[_t("仅既读快进 (Shift)", "既読のみ早送り (Shift)"), "toggle_skip_read", story_pb_ok],
		[_t("自动播放 (Auto)", "オートクリック (Auto)"), "toggle_auto", story_pb_ok],
		[_t("隐藏文本框 (Esc)", "ウィンドウ消去 (Esc)"), "hide_ui", true],
		[_t("语言热切：" + ("中文 -> 日本語" if is_zh else "日本語 -> 简体中文"), "言語切替：" + ("日本語 -> 简体中文" if not is_zh else "中文 -> 日本語")), "toggle_language", true],
		[_t("全屏切换 (Alt+Enter)", "フルスクリーン切替"), "toggle_fullscreen", not OS.has_feature("ios")],
		[_t("操作帮助 (F1)", "ヘルプ (F1)"), "open_help", true],
		[_t("返回标题画面", "タイトルに戻る"), "confirm_title", true],
		[_t("结束游戏", "ゲーム終了"), "confirm_quit", not OS.has_feature("ios")],
		[_t("继续游戏 / 关闭", "ゲームに戻る"), "close", true],
	]
	for it in items:
		var btn := _make_button(str(it[0]), 19, 46)
		btn.disabled = not bool(it[2])
		var act := str(it[1])
		btn.pressed.connect(func():
			match act:
				"open_save": open_save_load("save")
				"open_load": open_save_load("load")
				"open_backlog": open_backlog()
				"open_settings": open_settings(0)
				"open_help": open_help()
				"close": close_modal()
				"confirm_title":
					_show_confirm(_t("确定要返回标题画面吗？未保存的进度将会丢失。", "タイトル画面に戻りますか？"), func():
						close_modal()
						action_requested.emit("return_to_title", null)
					)
				"confirm_quit":
					_show_confirm(_t("确定要结束游戏吗？", "ゲームを終了しますか？"), func():
						action_requested.emit("quit_game", null)
					)
				_:
					close_modal()
					action_requested.emit(act, null)
		)
		grid.add_child(btn)

# === 2. 27 槽（3页×9槽）带 Rust CPU 160×120 纯净缩略图存读档面板 ===

func open_save_load(mode: String) -> void:
	_save_mode = mode
	_open_modal_shell(mode)
	var title := _t("保存进度（共 27 槽）", "セーブ（全27スロット）") if mode == "save" else _t("读取进度（共 27 槽）", "ロード（全27スロット）")
	var box := _make_centered_panel(Vector2(1140, 650), title)

	var top_bar := HBoxContainer.new()
	top_bar.add_theme_constant_override("separation", 12)
	box.add_child(top_bar)
	for p in range(3):
		var pbtn := _make_button(_t("第 %d 页 (%d-%d)" % [p + 1, p * 9 + 1, p * 9 + 9], "ページ %d (%d-%d)" % [p + 1, p * 9 + 1, p * 9 + 9]), 18, 38)
		if p == _save_page:
			pbtn.add_theme_stylebox_override("normal", _make_box_style(Color(0.28, 0.42, 0.65, 1.0), Color(0.95, 0.85, 0.55), 2, 6))
		var idx := p
		pbtn.pressed.connect(func():
			_save_page = idx
			open_save_load(_save_mode)
		)
		top_bar.add_child(pbtn)

	var spacer := Control.new()
	spacer.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	top_bar.add_child(spacer)

	var mode_sw := _make_button(_t("切至读档" if mode == "save" else "切至存档", "ロードへ" if mode == "save" else "セーブへ"), 17, 38)
	var save_en := bool(_get_status().get("save_enabled", false))
	if mode == "load" and not save_en:
		mode_sw.disabled = true
	mode_sw.pressed.connect(func(): open_save_load("load" if mode == "save" else "save"))
	top_bar.add_child(mode_sw)

	var close_btn := _make_button(_t("返回", "戻る"), 18, 38)
	close_btn.custom_minimum_size.x = 100
	close_btn.pressed.connect(close_modal)
	top_bar.add_child(close_btn)

	var grid := GridContainer.new()
	grid.columns = 3
	grid.add_theme_constant_override("h_separation", 14)
	grid.add_theme_constant_override("v_separation", 14)
	grid.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	grid.size_flags_vertical = Control.SIZE_EXPAND_FILL
	box.add_child(grid)

	var slots: Array = []
	if _engine != null:
		var parsed = JSON.parse_string(str(_engine.call("get_save_slots_json")))
		if parsed is Array:
			slots = parsed

	_clear_thumbs()
	for offset in range(9):
		var slot_idx := _save_page * 9 + offset
		var info: Dictionary = slots[slot_idx] if slot_idx < slots.size() else {"slot": slot_idx, "occupied": false}
		var occupied: bool = bool(info.get("occupied", false))

		var card := Button.new()
		card.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		card.size_flags_vertical = Control.SIZE_EXPAND_FILL
		card.custom_minimum_size = Vector2(340, 152)
		card.add_theme_stylebox_override("normal", _make_box_style(Color(0.11, 0.14, 0.21, 0.96), Color(0.45, 0.52, 0.68, 0.8), 1, 8))
		card.add_theme_stylebox_override("hover", _make_box_style(Color(0.18, 0.24, 0.36, 0.98), Color(0.92, 0.82, 0.48, 1.0), 2, 8))
		card.disabled = (mode == "load" and not occupied)

		var hb := HBoxContainer.new()
		hb.set_anchors_preset(Control.PRESET_FULL_RECT)
		hb.add_theme_constant_override("separation", 10)
		hb.mouse_filter = Control.MOUSE_FILTER_IGNORE
		var margin := MarginContainer.new()
		margin.set_anchors_preset(Control.PRESET_FULL_RECT)
		margin.mouse_filter = Control.MOUSE_FILTER_IGNORE
		for side in ["margin_left", "margin_right", "margin_top", "margin_bottom"]:
			margin.add_theme_constant_override(side, 8)
		card.add_child(margin)
		margin.add_child(hb)

		var thumb_rect := TextureRect.new()
		thumb_rect.custom_minimum_size = Vector2(160, 120)
		thumb_rect.expand_mode = TextureRect.EXPAND_IGNORE_SIZE
		thumb_rect.stretch_mode = TextureRect.STRETCH_KEEP_ASPECT_CENTERED
		thumb_rect.mouse_filter = Control.MOUSE_FILTER_IGNORE
		if occupied and _engine != null:
			var png_bytes: PackedByteArray = _engine.call("get_slot_thumb_png", slot_idx)
			if not png_bytes.is_empty():
				var img := Image.new()
				if img.load_png_from_buffer(png_bytes) == OK:
					var tex := ImageTexture.create_from_image(img)
					_thumb_textures[slot_idx] = tex
					thumb_rect.texture = tex
		var thumb_bg := ColorRect.new()
		thumb_bg.custom_minimum_size = Vector2(160, 120)
		thumb_bg.color = Color(0.05, 0.06, 0.09, 1.0)
		thumb_bg.mouse_filter = Control.MOUSE_FILTER_IGNORE
		thumb_bg.add_child(thumb_rect)
		thumb_rect.set_anchors_preset(Control.PRESET_FULL_RECT)
		hb.add_child(thumb_bg)

		var vb := VBoxContainer.new()
		vb.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		vb.size_flags_vertical = Control.SIZE_EXPAND_FILL
		vb.mouse_filter = Control.MOUSE_FILTER_IGNORE
		hb.add_child(vb)

		var lbl_no := Label.new()
		lbl_no.text = "No.%02d" % (slot_idx + 1)
		_style_label(lbl_no, 18, Color(0.95, 0.84, 0.48))
		lbl_no.mouse_filter = Control.MOUSE_FILTER_IGNORE
		vb.add_child(lbl_no)

		var lbl_time := Label.new()
		lbl_time.text = str(info.get("timestamp", "")) if occupied else _t("---- 空槽位 ----", "---- 空き ----")
		_style_label(lbl_time, 15, Color(0.75, 0.80, 0.90))
		lbl_time.mouse_filter = Control.MOUSE_FILTER_IGNORE
		vb.add_child(lbl_time)

		var lbl_title := Label.new()
		lbl_title.text = str(info.get("title", "")) if occupied else ""
		lbl_title.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
		lbl_title.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		lbl_title.size_flags_vertical = Control.SIZE_EXPAND_FILL
		_style_label(lbl_title, 16, Color(0.96, 0.96, 0.98))
		lbl_title.mouse_filter = Control.MOUSE_FILTER_IGNORE
		vb.add_child(lbl_title)

		var s_idx := slot_idx
		card.pressed.connect(func():
			if _save_mode == "save":
				if occupied:
					_show_confirm(_t("确定要覆盖 No.%02d 的存档吗？" % (s_idx + 1), "No.%02d に上書きセーブしますか？" % (s_idx + 1)), func():
						_do_save_slot(s_idx)
					)
				else:
					_do_save_slot(s_idx)
			else:
				_show_confirm(_t("确定要读取 No.%02d 的存档吗？" % (s_idx + 1), "No.%02d をロードしますか？" % (s_idx + 1)), func():
					close_modal()
					action_requested.emit("load_slot", s_idx)
				)
		)
		grid.add_child(card)

func _do_save_slot(slot_idx: int) -> void:
	if _engine == null:
		return
	var dt := Time.get_datetime_dict_from_system() # 严格使用系统本地时区！
	var res_str := str(_engine.call(
		"save_slot",
		slot_idx,
		int(dt["year"]),
		int(dt["month"]),
		int(dt["day"]),
		int(dt["hour"]),
		int(dt["minute"]),
		int(dt["second"])
	))
	var res = JSON.parse_string(res_str)
	if res is Dictionary and bool(res.get("ok", false)):
		show_toast(_t("已保存至槽位 No.%02d" % (slot_idx + 1), "スロット No.%02d にセーブしました" % (slot_idx + 1)))
		open_save_load("save")
	else:
		show_toast(_t("保存失败", "セーブ失敗"))

# === 3. 3 页属性设置面板（1:1 复刻 PC 原版 PropertySheet：系统 / 选项 / 7 角色语音设置） ===

func open_settings(tab_idx: int = 0) -> void:
	_settings_tab = clampi(tab_idx, 0, 2)
	_open_modal_shell("settings")
	var box := _make_centered_panel(Vector2(1040, 620), _t("属性设置", "プロパティ設定"))

	var tab_bar := HBoxContainer.new()
	tab_bar.add_theme_constant_override("separation", 12)
	box.add_child(tab_bar)
	var tab_names := [
		_t("1. 系统设置", "1. システム設定"),
		_t("2. 选项设置", "2. オプション"),
		_t("3. 角色语音 (7人)", "3. ボイス設定 (7名)"),
	]
	for i in range(3):
		var tb := _make_button(tab_names[i], 18, 40)
		if i == _settings_tab:
			tb.add_theme_stylebox_override("normal", _make_box_style(Color(0.28, 0.42, 0.65, 1.0), Color(0.95, 0.85, 0.55), 2, 6))
		var ti := i
		tb.pressed.connect(func(): open_settings(ti))
		tab_bar.add_child(tb)

	var sp := Control.new()
	sp.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	tab_bar.add_child(sp)
	var close_btn := _make_button(_t("关闭并保存", "閉じて保存"), 18, 40)
	close_btn.custom_minimum_size.x = 140
	close_btn.pressed.connect(close_modal)
	tab_bar.add_child(close_btn)

	var scroll := ScrollContainer.new()
	scroll.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	scroll.size_flags_vertical = Control.SIZE_EXPAND_FILL
	box.add_child(scroll)

	var content := VBoxContainer.new()
	content.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	content.add_theme_constant_override("separation", 14)
	scroll.add_child(content)

	var cfg: Dictionary = _get_settings()
	if _settings_tab == 0:
		_build_settings_system_tab(content, cfg)
	elif _settings_tab == 1:
		_build_settings_dynamic_tab(content, cfg, 0)
	else:
		_build_settings_dynamic_tab(content, cfg, 1)

func _build_settings_system_tab(parent: VBoxContainer, cfg: Dictionary) -> void:
	# 语言热切行
	var lang_row := HBoxContainer.new()
	lang_row.add_theme_constant_override("separation", 16)
	parent.add_child(lang_row)
	var l_lbl := Label.new()
	l_lbl.text = _t("显示语言（实时热切）：", "表示言語（即時切替）：")
	l_lbl.custom_minimum_size.x = 260
	_style_label(l_lbl, 20, Color.WHITE)
	lang_row.add_child(l_lbl)
	for pair in [["zh", "简体中文"], ["jp", "日本語"]]:
		var lb := _make_button(pair[1], 18, 38)
		lb.custom_minimum_size.x = 140
		if _lang() == pair[0]:
			lb.add_theme_stylebox_override("normal", _make_box_style(Color(0.24, 0.52, 0.36), Color(0.85, 0.98, 0.85), 2, 6))
		var code := str(pair[0])
		lb.pressed.connect(func():
			action_requested.emit("set_language", code)
			open_settings(0)
		)
		lang_row.add_child(lb)

	# 音量滑块 + 实时试听（BGM / SE / Voice）
	_add_volume_row(parent, _t("BGM 音乐音量", "BGM 音量"), "bgm_volume", float(cfg.get("bgm_volume", 0.85)), "test_bgm")
	_add_volume_row(parent, _t("SE 音效音量", "効果音音量"), "se_volume", float(cfg.get("se_volume", 0.90)), "test_se")
	_add_volume_row(parent, _t("Voice 角色语音音量", "ボイス音量"), "voice_volume", float(cfg.get("voice_volume", 1.0)), "test_voice")

	# 文字显示速度
	var spd_row := HBoxContainer.new()
	spd_row.add_theme_constant_override("separation", 14)
	parent.add_child(spd_row)
	var s_lbl := Label.new()
	s_lbl.text = _t("文字显示速度：", "文字表示速度：")
	s_lbl.custom_minimum_size.x = 260
	_style_label(s_lbl, 20, Color.WHITE)
	spd_row.add_child(s_lbl)
	var cur_spd := float(cfg.get("text_speed", 45.0))
	for sp_opt in [[0.0, _t("瞬间显示", "瞬間")], [90.0, _t("快", "速い")], [45.0, _t("标准", "普通")], [22.0, _t("慢", "遅い")]]:
		var sb := _make_button(str(sp_opt[1]), 18, 36)
		sb.custom_minimum_size.x = 110
		if absf(cur_spd - float(sp_opt[0])) < 1.0:
			sb.add_theme_stylebox_override("normal", _make_box_style(Color(0.28, 0.42, 0.65), Color(0.95, 0.85, 0.55), 2, 6))
		var val := float(sp_opt[0])
		sb.pressed.connect(func():
			var c := _get_settings()
			c["text_speed"] = val
			_save_settings(c)
			open_settings(0)
		)
		spd_row.add_child(sb)

	# 仅既读快进
	var sk_chk := CheckButton.new()
	sk_chk.text = _t("仅跳过已读文本", "既読テキストのみ早送り")
	sk_chk.button_pressed = bool(cfg.get("skip_read_only", true))
	_style_control_font(sk_chk, 20)
	sk_chk.toggled.connect(func(on: bool):
		var c := _get_settings()
		c["skip_read_only"] = on
		_save_settings(c)
	)
	parent.add_child(sk_chk)

func _add_volume_row(parent: VBoxContainer, title: String, key: String, cur_val: float, test_act: String) -> void:
	var row := HBoxContainer.new()
	row.add_theme_constant_override("separation", 12)
	parent.add_child(row)

	var lbl := Label.new()
	lbl.text = title
	lbl.custom_minimum_size.x = 260
	_style_label(lbl, 20, Color.WHITE)
	row.add_child(lbl)

	var slider := HSlider.new()
	slider.min_value = 0.0
	slider.max_value = 1.0
	slider.step = 0.05
	slider.value = cur_val
	slider.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	slider.custom_minimum_size.y = 32
	row.add_child(slider)

	var pct := Label.new()
	pct.text = "%d%%" % int(round(cur_val * 100.0))
	pct.custom_minimum_size.x = 64
	_style_label(pct, 18, Color(0.92, 0.88, 0.72))
	row.add_child(pct)

	slider.value_changed.connect(func(v: float):
		pct.text = "%d%%" % int(round(v * 100.0))
		var c := _get_settings()
		c[key] = v
		_save_settings(c)
	)

	var tbtn := _make_button(_t("试听", "テスト"), 16, 34)
	tbtn.custom_minimum_size.x = 80
	tbtn.pressed.connect(func(): action_requested.emit(test_act, null))
	row.add_child(tbtn)

func _build_settings_dynamic_tab(parent: VBoxContainer, cfg: Dictionary, page_id: int) -> void:
	var pages: Array = []
	if _engine != null:
		var parsed = JSON.parse_string(str(_engine.call("get_dynamic_pages_json")))
		if parsed is Array:
			pages = parsed
	var dyn_flags: Dictionary = cfg.get("dynamic_flags", {})
	var dyn_vars: Dictionary = cfg.get("dynamic_vars", {})

	var matched := false
	for p in pages:
		if int(p.get("page_id", -1)) != page_id:
			continue
		matched = true
		for grp in p.get("groups", []):
			var glbl := Label.new()
			glbl.text = "【%s】" % str(grp.get("title_display", grp.get("title_jp", "")))
			_style_label(glbl, 20, Color(0.95, 0.84, 0.48))
			parent.add_child(glbl)

			for item in grp.get("items", []):
				if item.has("Check"):
					var ck: Dictionary = item["Check"]
					var fid := int(ck.get("flag_id", 0))
					var btn := CheckButton.new()
					btn.text = str(ck.get("label_display", ck.get("label_jp", "")))
					btn.button_pressed = bool(dyn_flags.get(str(fid), true))
					_style_control_font(btn, 20)
					btn.toggled.connect(func(on: bool):
						if _engine != null:
							_engine.call("set_dynamic_flag", fid, on)
					)
					parent.add_child(btn)
				elif item.has("Radio"):
					var rd: Dictionary = item["Radio"]
					var vid := int(rd.get("var_id", 0))
					var rid := int(rd.get("id", 0))
					var rbtn := _make_button(str(rd.get("label_display", rd.get("label_jp", ""))), 19, 38)
					if int(dyn_vars.get(str(vid), 0)) == rid:
						rbtn.add_theme_stylebox_override("normal", _make_box_style(Color(0.24, 0.52, 0.36), Color(0.85, 0.98, 0.85), 2, 6))
					rbtn.pressed.connect(func():
						if _engine != null:
							_engine.call("set_dynamic_var", vid, rid)
						open_settings(_settings_tab)
					)
					parent.add_child(rbtn)
				elif item.has("Slider"):
					var sl: Dictionary = item["Slider"]
					var vid := int(sl.get("var_id", 0))
					var min_v := int(sl.get("min_val", 0))
					var max_v := int(sl.get("max_val", 10))
					var cur_v := int(dyn_vars.get(str(vid), int(sl.get("default_val", 5))))
					var row := HBoxContainer.new()
					row.add_theme_constant_override("separation", 12)
					parent.add_child(row)
					var lbl := Label.new()
					lbl.text = str(sl.get("label_display", sl.get("label_jp", "")))
					lbl.custom_minimum_size.x = 240
					_style_label(lbl, 19, Color.WHITE)
					row.add_child(lbl)
					var hs := HSlider.new()
					hs.min_value = min_v
					hs.max_value = max_v
					hs.step = 1
					hs.value = cur_v
					hs.size_flags_horizontal = Control.SIZE_EXPAND_FILL
					row.add_child(hs)
					var vl := Label.new()
					vl.text = str(cur_v)
					vl.custom_minimum_size.x = 50
					_style_label(vl, 18, Color(0.95, 0.86, 0.52))
					row.add_child(vl)
					hs.value_changed.connect(func(v: float):
						vl.text = str(int(v))
						if _engine != null:
							_engine.call("set_dynamic_var", vid, int(v))
					)
	if not matched:
		var empty_lbl := Label.new()
		empty_lbl.text = _t("脚本初始化完成后自动载入全部动态配置项。", "スクリプト初期化後に設定項目が読み込まれます。")
		_style_label(empty_lbl, 19, Color(0.75, 0.8, 0.88))
		parent.add_child(empty_lbl)

# === 4. 512 行既读回看（Backlog，防 0px 塌缩红线） ===

func open_backlog() -> void:
	_open_modal_shell("backlog")
	var box := _make_centered_panel(Vector2(1100, 640), _t("既读回看（最多 512 条）", "既読テキスト履歴（最大512行）"))

	var top := HBoxContainer.new()
	box.add_child(top)
	var hint := Label.new()
	hint.text = _t("滚轮 / 上下滑动翻阅历史台词，点击「语音」可重播对应语音。", "ホイール/スワイプで履歴を閲覧できます。")
	hint.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	_style_label(hint, 17, Color(0.78, 0.84, 0.92))
	top.add_child(hint)
	var cbtn := _make_button(_t("返回", "戻る"), 18, 36)
	cbtn.custom_minimum_size.x = 100
	cbtn.pressed.connect(close_modal)
	top.add_child(cbtn)

	var scroll := ScrollContainer.new()
	scroll.name = "BacklogScroll"
	scroll.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	scroll.size_flags_vertical = Control.SIZE_EXPAND_FILL
	box.add_child(scroll)

	var list_vb := VBoxContainer.new()
	list_vb.name = "BacklogList"
	list_vb.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	list_vb.add_theme_constant_override("separation", 10)
	scroll.add_child(list_vb)

	var entries: Array = []
	if _engine != null:
		var parsed = JSON.parse_string(str(_engine.call("get_backlog_json")))
		if parsed is Array:
			entries = parsed

	if entries.is_empty():
		var empty := Label.new()
		empty.text = _t("当前尚无已读对白记录。", "履歴はまだありません。")
		empty.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		empty.custom_minimum_size.y = 40
		_style_label(empty, 20, Color(0.75, 0.78, 0.85))
		list_vb.add_child(empty)
	else:
		for item in entries:
			var panel := PanelContainer.new()
			panel.size_flags_horizontal = Control.SIZE_EXPAND_FILL
			panel.add_theme_stylebox_override("panel", _make_box_style(Color(0.09, 0.11, 0.17, 0.92), Color(0.32, 0.38, 0.52, 0.55), 1, 6))
			var hb := HBoxContainer.new()
			hb.size_flags_horizontal = Control.SIZE_EXPAND_FILL
			hb.add_theme_constant_override("separation", 12)
			panel.add_child(hb)

			var text_lbl := Label.new()
			var spk := str(item.get("speaker", ""))
			var body := str(item.get("text", ""))
			text_lbl.text = ("【%s】%s" % [spk, body]) if spk != "" else body
			text_lbl.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
			text_lbl.size_flags_horizontal = Control.SIZE_EXPAND_FILL
			text_lbl.custom_minimum_size.y = 32
			_style_label(text_lbl, 20, Color(0.96, 0.96, 0.98))
			hb.add_child(text_lbl)

			var vfile = item.get("voice", null)
			if vfile != null and str(vfile) != "":
				var vbtn := _make_button(_t("语音", "再生"), 16, 32)
				vbtn.custom_minimum_size.x = 76
				var vf := str(vfile)
				vbtn.pressed.connect(func(): action_requested.emit("replay_voice", vf))
				hb.add_child(vbtn)
			list_vb.add_child(panel)

	# 自动滚动到底部最新一条
	call_deferred("_scroll_to_bottom", scroll)

func _scroll_to_bottom(scroll: ScrollContainer) -> void:
	if is_instance_valid(scroll):
		var vbar := scroll.get_v_scroll_bar()
		if vbar != null:
			scroll.scroll_vertical = int(vbar.max_value)

# === 5. 操作帮助页（替代 KIZUNAR.HLP） ===

func open_help() -> void:
	_open_modal_shell("help")
	var box := _make_centered_panel(Vector2(960, 560), _t("操作说明（PC 键鼠 & iOS 触控）", "操作ヘルプ（PC & iOS）"))
	var help_lbl := Label.new()
	help_lbl.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
	help_lbl.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	help_lbl.size_flags_vertical = Control.SIZE_EXPAND_FILL
	help_lbl.text = _t(
		"【PC 键鼠（1:1 复刻原版）】\n" +
		"• 左键 / Enter：推进对话、确认选项、取消快进或自动播放\n" +
		"• 右键 / Tab：打开系统菜单；在鉴赏界面中返回上一层\n" +
		"• 中键 / Esc：隐藏或恢复文本框\n" +
		"• 滚轮向上 / PageUp / Home：打开既读回看（Backlog）\n" +
		"• Ctrl：按住强制全快进  |  Shift：按住仅既读快进\n" +
		"• Alt+Enter：全屏切换  |  F1：打开本操作说明\n\n" +
		"【iOS 触控与移动端增强】\n" +
		"• 轻点画面或字幕区：推进对话 / 取消快进与自动播放\n" +
		"• 双指轻点：全隐藏 / 恢复全部 UI（含两侧黑边快捷栏）\n" +
		"• 单指上滑：快速呼出 512 行既读回看\n" +
		"• 两侧安全区入口：菜单、回看、快进/自动、隐 UI、中/日实时热切\n" +
		"• CG 鉴赏：连续点击非按钮区顺切同组差分图",
		"【PC 操作】\n" +
		"• 左クリック / Enter：メッセージ送り・決定・早送り/オート解除\n" +
		"• 右クリック / Tab：システムメニュー・キャンセル\n" +
		"• 中クリック / Esc：ウィンドウ消去切替\n" +
		"• ホイール上 / PageUp / Home：既読テキスト表示\n" +
		"• Ctrl：早送り / Shift：既読早送り / Alt+Enter：フルスクリーン\n\n" +
		"【iOS タッチ操作】\n" +
		"• タップ：送り・オート/早送り停止\n" +
		"• 二本指タップ：UI 完全非表示切替\n" +
		"• 上スワイプ：履歴表示"
	)
	_style_label(help_lbl, 19, Color(0.94, 0.96, 0.99))
	box.add_child(help_lbl)

	var cbtn := _make_button(_t("关闭", "閉じる"), 18, 42)
	cbtn.custom_minimum_size.x = 160
	cbtn.size_flags_horizontal = Control.SIZE_SHRINK_CENTER
	cbtn.pressed.connect(close_modal)
	box.add_child(cbtn)

# === 6. BYOA 首次缺失外置资产中文指引页 ===

func show_byoa_guide(user_dir: String) -> void:
	_clear_children(_byoa_root)
	_byoa_root.visible = true
	_backdrop.visible = true

	var bg := ColorRect.new()
	bg.color = Color(0.05, 0.06, 0.10, 0.96)
	bg.set_anchors_preset(Control.PRESET_FULL_RECT)
	_byoa_root.add_child(bg)

	var panel := PanelContainer.new()
	panel.position = Vector2(180, 90)
	panel.size = Vector2(920, 540)
	panel.add_theme_stylebox_override("panel", _make_box_style(Color(0.09, 0.12, 0.19, 0.98), Color(0.85, 0.72, 0.42), 2, 12))
	_byoa_root.add_child(panel)

	var m := MarginContainer.new()
	for s in ["margin_left", "margin_right", "margin_top", "margin_bottom"]:
		m.add_theme_constant_override(s, 28)
	panel.add_child(m)

	var vb := VBoxContainer.new()
	vb.add_theme_constant_override("separation", 16)
	m.add_child(vb)

	var h := Label.new()
	h.text = "《家族计画 ～追忆～》BYOA 外置资产挂载指引"
	_style_label(h, 26, Color(0.96, 0.85, 0.48))
	vb.add_child(h)

	var body := Label.new()
	body.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
	body.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	body.size_flags_vertical = Control.SIZE_EXPAND_FILL
	body.text = (
		"未检测到游戏外置资产封包（Archive/ISF、GGD、GGD2、DATA、WMSC、SE、VOICE1、VOICE2）。\n\n" +
		"请通过 iPhone「文件」App（或爱思/PC），将整理好的 BYOA 资产目录：\n" +
		"  Archive/、patch/、movie/\n" +
		"直接复制到本应用文档根目录：\n" +
		"  %s\n\n" +
		"复制完成后，切回本应用将自动重新扫描，也可点击下方按钮手动重扫挂载。" % user_dir
	)
	_style_label(body, 19, Color(0.93, 0.95, 0.98))
	vb.add_child(body)

	var retry := _make_button("重新扫描并挂载资产", 22, 54)
	retry.pressed.connect(func(): action_requested.emit("rescan_byoa", null))
	vb.add_child(retry)
	modal_visibility_changed.emit(true)

func hide_byoa_guide() -> void:
	_clear_children(_byoa_root)
	_byoa_root.visible = false
	_backdrop.visible = _current_modal != ""
	modal_visibility_changed.emit(is_any_modal_open())

# === 确认框与 UI 工具 ===

func _show_confirm(message: String, on_yes: Callable) -> void:
	_clear_children(_confirm_root)
	_confirm_callback = on_yes
	_confirm_root.visible = true

	var dim := ColorRect.new()
	dim.color = Color(0.0, 0.0, 0.0, 0.62)
	dim.set_anchors_preset(Control.PRESET_FULL_RECT)
	_confirm_root.add_child(dim)

	var panel := PanelContainer.new()
	panel.position = Vector2(360, 230)
	panel.size = Vector2(560, 240)
	panel.add_theme_stylebox_override("panel", _make_box_style(Color(0.11, 0.14, 0.22, 0.98), Color(0.95, 0.82, 0.45), 2, 10))
	_confirm_root.add_child(panel)

	var m := MarginContainer.new()
	for s in ["margin_left", "margin_right", "margin_top", "margin_bottom"]:
		m.add_theme_constant_override(s, 24)
	panel.add_child(m)

	var vb := VBoxContainer.new()
	vb.add_theme_constant_override("separation", 22)
	m.add_child(vb)

	var lbl := Label.new()
	lbl.text = message
	lbl.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
	lbl.horizontal_alignment = HORIZONTAL_ALIGNMENT_CENTER
	lbl.vertical_alignment = VERTICAL_ALIGNMENT_CENTER
	lbl.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	lbl.size_flags_vertical = Control.SIZE_EXPAND_FILL
	_style_label(lbl, 22, Color(0.98, 0.98, 1.0))
	vb.add_child(lbl)

	var hb := HBoxContainer.new()
	hb.alignment = BoxContainer.ALIGNMENT_CENTER
	hb.add_theme_constant_override("separation", 28)
	vb.add_child(hb)

	var yes_btn := _make_button(_t("确定", "はい"), 20, 46)
	yes_btn.custom_minimum_size.x = 150
	yes_btn.pressed.connect(func():
		var cb := _confirm_callback
		_close_confirm()
		if cb.is_valid():
			cb.call()
	)
	hb.add_child(yes_btn)

	var no_btn := _make_button(_t("取消", "いいえ"), 20, 46)
	no_btn.custom_minimum_size.x = 150
	no_btn.pressed.connect(_close_confirm)
	hb.add_child(no_btn)

func _open_modal_shell(kind: String) -> void:
	_clear_children(_panel_root)
	_close_confirm()
	# 切入新模态页时自动清理残留 Toast，避免顶部提示条跨页滞留
	if _toast_label != null and kind != _current_modal:
		_toast_label.visible = false
		if _toast_timer != null:
			_toast_timer.stop()
	_current_modal = kind
	_backdrop.visible = true
	_panel_root.visible = true
	modal_visibility_changed.emit(true)

func _make_centered_panel(panel_size: Vector2, title: String) -> VBoxContainer:
	var panel := PanelContainer.new()
	panel.size = panel_size
	panel.position = (Vector2(1280, 720) - panel_size) * 0.5
	panel.add_theme_stylebox_override("panel", _make_box_style(Color(0.08, 0.10, 0.16, 0.96), Color(0.75, 0.66, 0.42, 0.9), 2, 12))
	_panel_root.add_child(panel)

	var m := MarginContainer.new()
	for s in ["margin_left", "margin_right", "margin_top", "margin_bottom"]:
		m.add_theme_constant_override(s, 22)
	panel.add_child(m)

	var vb := VBoxContainer.new()
	vb.add_theme_constant_override("separation", 14)
	m.add_child(vb)

	var title_lbl := Label.new()
	title_lbl.text = title
	_style_label(title_lbl, 24, Color(0.96, 0.86, 0.50))
	vb.add_child(title_lbl)
	return vb

func _make_button(text: String, font_sz: int, min_h: int) -> Button:
	var b := Button.new()
	b.text = text
	b.custom_minimum_size.y = min_h
	_style_control_font(b, font_sz)
	b.add_theme_stylebox_override("normal", _make_box_style(Color(0.14, 0.18, 0.27, 0.95), Color(0.45, 0.52, 0.68, 0.8), 1, 6))
	b.add_theme_stylebox_override("hover", _make_box_style(Color(0.22, 0.29, 0.44, 0.98), Color(0.95, 0.84, 0.48), 2, 6))
	b.add_theme_stylebox_override("pressed", _make_box_style(Color(0.30, 0.38, 0.56, 1.0), Color(1.0, 0.9, 0.6), 2, 6))
	b.add_theme_stylebox_override("disabled", _make_box_style(Color(0.10, 0.11, 0.14, 0.65), Color(0.28, 0.30, 0.36, 0.5), 1, 6))
	return b

func _make_box_style(bg: Color, border: Color, bw: int, radius: int) -> StyleBoxFlat:
	var sb := StyleBoxFlat.new()
	sb.bg_color = bg
	sb.border_color = border
	sb.set_border_width_all(bw)
	sb.set_corner_radius_all(radius)
	return sb

func _style_label(lbl: Label, sz: int, col: Color) -> void:
	if _font != null:
		lbl.add_theme_font_override("font", _font)
	lbl.add_theme_font_size_override("font_size", sz)
	lbl.add_theme_color_override("font_color", col)

func _style_control_font(ctrl: Control, sz: int) -> void:
	if _font != null:
		ctrl.add_theme_font_override("font", _font)
	ctrl.add_theme_font_size_override("font_size", sz)

func _get_status() -> Dictionary:
	if _engine == null:
		return {}
	var p = JSON.parse_string(str(_engine.call("get_status_json")))
	return p if p is Dictionary else {}

func _get_settings() -> Dictionary:
	if _engine == null:
		return {}
	var p = JSON.parse_string(str(_engine.call("get_settings_json")))
	return p if p is Dictionary else {}

func _save_settings(cfg: Dictionary) -> void:
	if _engine != null:
		_engine.call("update_settings_json", JSON.stringify(cfg))
		action_requested.emit("sync_audio_settings", cfg)

func _clear_children(node: Node) -> void:
	if node == null:
		return
	for c in node.get_children():
		node.remove_child(c)
		c.queue_free()

func _clear_thumbs() -> void:
	_thumb_textures.clear()

func _exit_tree() -> void:
	_clear_thumbs()
	if _toast_timer != null:
		_toast_timer.stop()
