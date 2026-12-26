extends Control

# 《家族计画 ～追忆～》Godot 4.3 无状态哑终端主舞台
# 严格遵守架构蓝图与师父四大裁决红线：
# 1. 零业务状态副本（No Double State）：全部剧本/变量/Flag/语言/Surface 真相源在 Rust GdKizunaEngine；
# 2. 1280x720 (16:9) 居中 960x720 (4:3, 1.5x 映射原版 640x480 左上角原点)，两侧各 160px (12.5%) 黑边放 3~4 枚安全区入口；
# 3. 预分配固定 ImageTexture 调用 update() 严禁每帧新建；大画布卷屏传整图走 Shader UV 移位；
# 4. 64 热区三态严格拆分「按下 Hover -> 区内抬手 Click -> 滑出取消」，CG 鉴赏避让热区连点看差分；
# 5. 拦截 DEVICE_ID_EMULATION 伪鼠标事件、Auto/Skip/隐UI 按下即停并消费抬起、双指全隐 UI、上滑唤履历。

const VIEW_W := 640
const VIEW_H := 480
const STAGE_OFFSET_X := 160.0
const STAGE_SCALE := 1.5

var engine: Node = null
var audio: KazokuAudioManager = null
var modal_ui: KazokuModalUi = null
var ui_font: Font = null

# 舞台渲染节点（严格 Z-Index 隔离）
var _stage_shake_root: Control
var _stage_rect: TextureRect
var _stage_mat: ShaderMaterial
var _movie_player: VideoStreamPlayer

# 预分配复用纹理（防 GPU RID 泄漏）
var _img_from: Image
var _img_to: Image
var _img_mask: Image
var _tex_from: ImageTexture
var _tex_to: ImageTexture
var _tex_mask: ImageTexture
var _tex_scroll: ImageTexture = null
var _scroll_surf_id: int = -1
var _scroll_surf_gen: int = -1

# 转场状态（仅表现层插值时钟）
var _trans_active: bool = false
var _trans_is_cpu: bool = false
var _trans_dur_ms: float = 0.0
var _trans_elapsed_ms: float = 0.0

# 震动表现层状态（与常规画布隔离）
var _shake_remaining: int = 0
var _shake_amp: Vector2 = Vector2.ZERO
var _shake_interval: float = 0.05
var _shake_accum: float = 0.0

# 对话框层（Z=30）
var _dialogue_layer: Control
var _dialogue_bg: TextureRect
var _dialogue_bg_tex: ImageTexture = null
var _dialogue_lines_root: Control
var _wait_cursor_rect: TextureRect
var _cursor_frames_text: Array[ImageTexture] = []
var _cursor_frames_auto: Array[ImageTexture] = []
var _cursor_anim_timer: Timer = null
var _cursor_frame_idx: int = 0

# 分支选项层（Z=40）
var _choice_layer: Control

# 两侧黑边安全区 HUD（Z=50，单侧仅放 2~3 枚大触控入口）
var _side_hud: Control
var _hud_btn_auto: Button
var _hud_btn_skip: Button
var _hud_btn_lang: Button
var _hud_btn_menu: Button
var _hud_btn_log: Button
var _hud_btn_hide: Button

# 表现层瞬态交互辅助
var _ui_hidden: bool = false
var _dialogue_has_text: bool = false
var _key_skip_held: bool = false
var _movie_paused_by_os: bool = false
var _movie_started_ms: int = 0
var _movie_press_valid: bool = false
var _stage_touch_down: bool = false
var _stage_mouse_down: bool = false
var _consume_next_up: bool = false
var _active_touches: Dictionary = {}
var _two_finger_gesture: bool = false
var _swipe_start_pos: Vector2 = Vector2.ZERO
var _swipe_tracking: bool = false
var _cg_diff_click_guard: bool = false
var _last_safe_area: Rect2i = Rect2i()
var _safe_area_poll_accum: float = 0.0

# 命令行启动参数（--script / --label / --byoa / --save-dir）
var _cli_script: String = ""
var _cli_label: int = -1
var _cli_byoa: String = ""
var _cli_save_dir: String = ""

func _ready() -> void:
	_parse_cmdline()
	_load_ui_font()
	_build_scene_tree()
	if get_viewport() != null:
		get_viewport().size_changed.connect(_apply_safe_area_insets)
	_init_engine_and_mount()

func _parse_cmdline() -> void:
	var args := OS.get_cmdline_user_args()
	if args.is_empty():
		args = OS.get_cmdline_args()
	var i := 0
	while i < args.size():
		var a := str(args[i])
		if a == "--script" and i + 1 < args.size():
			_cli_script = str(args[i + 1])
			i += 2
		elif a == "--label" and i + 1 < args.size():
			_cli_label = int(args[i + 1])
			i += 2
		elif a == "--byoa" and i + 1 < args.size():
			_cli_byoa = str(args[i + 1])
			i += 2
		elif a == "--save-dir" and i + 1 < args.size():
			_cli_save_dir = str(args[i + 1])
			i += 2
		else:
			i += 1

func _load_ui_font() -> void:
	var res_path := "res://assets/fonts/cjk_ui.ttf"
	if ResourceLoader.exists(res_path):
		ui_font = load(res_path)

func _build_scene_tree() -> void:
	# Z=0 纯黑左右安全区底板
	var bg := ColorRect.new()
	bg.name = "LetterboxBg"
	bg.z_index = 0
	bg.color = Color.BLACK
	bg.set_anchors_preset(Control.PRESET_FULL_RECT)
	bg.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(bg)

	# 预分配 3 张固定复用纹理（严禁每帧新建）
	_img_from = Image.create(VIEW_W, VIEW_H, false, Image.FORMAT_RGBA8)
	_img_from.fill(Color.BLACK)
	_img_to = Image.create(VIEW_W, VIEW_H, false, Image.FORMAT_RGBA8)
	_img_to.fill(Color.BLACK)
	_img_mask = Image.create(320, 240, false, Image.FORMAT_L8)
	_img_mask.fill(Color.BLACK)
	_tex_from = ImageTexture.create_from_image(_img_from)
	_tex_to = ImageTexture.create_from_image(_img_to)
	_tex_mask = ImageTexture.create_from_image(_img_mask)

	# Z=10 居中 960x720 舞台（锁死 pivot_offset=0, scale=1）
	_stage_shake_root = Control.new()
	_stage_shake_root.name = "StageShakeRoot"
	_stage_shake_root.z_index = 10
	_stage_shake_root.position = Vector2(STAGE_OFFSET_X, 0.0)
	_stage_shake_root.size = Vector2(960.0, 720.0)
	_stage_shake_root.pivot_offset = Vector2.ZERO
	_stage_shake_root.scale = Vector2.ONE
	_stage_shake_root.clip_contents = true
	_stage_shake_root.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(_stage_shake_root)

	_stage_rect = TextureRect.new()
	_stage_rect.name = "StageCanvas"
	_stage_rect.position = Vector2.ZERO
	_stage_rect.size = Vector2(960.0, 720.0)
	_stage_rect.pivot_offset = Vector2.ZERO
	_stage_rect.scale = Vector2.ONE
	_stage_rect.expand_mode = TextureRect.EXPAND_IGNORE_SIZE
	_stage_rect.stretch_mode = TextureRect.STRETCH_SCALE
	_stage_rect.texture = _tex_to
	_stage_rect.mouse_filter = Control.MOUSE_FILTER_IGNORE

	var sh := load("res://shaders/stage_transition.gdshader")
	_stage_mat = ShaderMaterial.new()
	_stage_mat.shader = sh
	_stage_mat.set_shader_parameter("tex_from", _tex_from)
	_stage_mat.set_shader_parameter("tex_to", _tex_to)
	_stage_mat.set_shader_parameter("tex_mask", _tex_mask)
	_stage_mat.set_shader_parameter("trans_mode", 0)
	_stage_mat.set_shader_parameter("progress", 1.0)
	_stage_rect.material = _stage_mat
	_stage_shake_root.add_child(_stage_rect)

	# 过场视频播放器（覆盖 960x720 舞台内）
	_movie_player = VideoStreamPlayer.new()
	_movie_player.name = "MoviePlayer"
	_movie_player.position = Vector2.ZERO
	_movie_player.size = Vector2(960.0, 720.0)
	_movie_player.expand = true
	_movie_player.visible = false
	_movie_player.finished.connect(_on_movie_finished)
	_stage_shake_root.add_child(_movie_player)

	# Z=30 ADV 对话框层（原版 KA_M.GG2 552x152 @ (44, 320) -> 1.5x 映射至 (226, 480, 828, 228)）
	_dialogue_layer = Control.new()
	_dialogue_layer.name = "DialogueLayer"
	_dialogue_layer.z_index = 30
	_dialogue_layer.position = Vector2(STAGE_OFFSET_X, 0.0)
	_dialogue_layer.size = Vector2(960.0, 720.0)
	_dialogue_layer.visible = false
	_dialogue_layer.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(_dialogue_layer)

	_dialogue_bg = TextureRect.new()
	_dialogue_bg.name = "DialogueSkin"
	_dialogue_bg.position = Vector2(44.0 * STAGE_SCALE, 320.0 * STAGE_SCALE)
	_dialogue_bg.size = Vector2(552.0 * STAGE_SCALE, 152.0 * STAGE_SCALE)
	_dialogue_bg.expand_mode = TextureRect.EXPAND_IGNORE_SIZE
	_dialogue_bg.stretch_mode = TextureRect.STRETCH_SCALE
	_dialogue_bg.mouse_filter = Control.MOUSE_FILTER_IGNORE
	_dialogue_layer.add_child(_dialogue_bg)

	_dialogue_lines_root = Control.new()
	_dialogue_lines_root.name = "DialogueLines"
	_dialogue_lines_root.set_anchors_preset(Control.PRESET_FULL_RECT)
	_dialogue_lines_root.mouse_filter = Control.MOUSE_FILTER_IGNORE
	_dialogue_layer.add_child(_dialogue_lines_root)

	_wait_cursor_rect = TextureRect.new()
	_wait_cursor_rect.name = "WaitCursorIcon"
	_wait_cursor_rect.position = Vector2((44.0 + 552.0 - 38.0) * STAGE_SCALE, (320.0 + 152.0 - 38.0) * STAGE_SCALE)
	_wait_cursor_rect.size = Vector2(36.0, 36.0)
	_wait_cursor_rect.expand_mode = TextureRect.EXPAND_IGNORE_SIZE
	_wait_cursor_rect.stretch_mode = TextureRect.STRETCH_KEEP_ASPECT_CENTERED
	_wait_cursor_rect.visible = false
	_wait_cursor_rect.mouse_filter = Control.MOUSE_FILTER_IGNORE
	_dialogue_layer.add_child(_wait_cursor_rect)

	_cursor_anim_timer = Timer.new()
	_cursor_anim_timer.wait_time = 0.13
	_cursor_anim_timer.process_mode = Node.PROCESS_MODE_PAUSABLE
	_cursor_anim_timer.timeout.connect(_on_cursor_anim_tick)
	add_child(_cursor_anim_timer)
	_cursor_anim_timer.start()

	# Z=40 分支选项层
	_choice_layer = Control.new()
	_choice_layer.name = "ChoiceLayer"
	_choice_layer.z_index = 40
	_choice_layer.position = Vector2(STAGE_OFFSET_X, 0.0)
	_choice_layer.size = Vector2(960.0, 720.0)
	_choice_layer.visible = false
	_choice_layer.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(_choice_layer)

	# Z=50 两侧 12.5% 黑边安全区精简入口（严守师父红线：单侧仅 3 枚大触控按钮，不压 4:3 舞台）
	_build_side_hud()

	# 音频与模态层
	audio = KazokuAudioManager.new()
	audio.name = "AudioManager"
	audio.voice_playback_finished.connect(func():
		if engine != null:
			engine.call("voice_finished")
	)
	add_child(audio)

	modal_ui = KazokuModalUi.new()
	modal_ui.name = "ModalUi"
	add_child(modal_ui)
	modal_ui.modal_visibility_changed.connect(_on_modal_visibility_changed)
	modal_ui.action_requested.connect(_on_modal_action)

func _build_side_hud() -> void:
	_side_hud = Control.new()
	_side_hud.name = "SideSafeAreaHud"
	_side_hud.z_index = 50
	_side_hud.set_anchors_preset(Control.PRESET_FULL_RECT)
	_side_hud.mouse_filter = Control.MOUSE_FILTER_IGNORE
	add_child(_side_hud)

	# 左侧黑边 (0..160) 放 3 枚：菜单、回看、隐UI
	var left_vb := VBoxContainer.new()
	left_vb.name = "LeftHud"
	left_vb.position = Vector2(18, 170)
	left_vb.size = Vector2(124, 380)
	left_vb.add_theme_constant_override("separation", 22)
	_side_hud.add_child(left_vb)

	_hud_btn_menu = _make_hud_btn("菜单")
	_hud_btn_menu.pressed.connect(func(): _open_system_menu_safe())
	left_vb.add_child(_hud_btn_menu)

	_hud_btn_log = _make_hud_btn("回看")
	_hud_btn_log.pressed.connect(func(): _open_backlog_safe())
	left_vb.add_child(_hud_btn_log)

	_hud_btn_hide = _make_hud_btn("隐UI")
	_hud_btn_hide.pressed.connect(func(): _toggle_ui_hidden())
	left_vb.add_child(_hud_btn_hide)

	# 右侧黑边 (1120..1280) 放 3 枚：自动、快进、中/日热切
	var right_vb := VBoxContainer.new()
	right_vb.name = "RightHud"
	right_vb.position = Vector2(1138, 170)
	right_vb.size = Vector2(124, 380)
	right_vb.add_theme_constant_override("separation", 22)
	_side_hud.add_child(right_vb)

	_hud_btn_auto = _make_hud_btn("自动")
	_hud_btn_auto.pressed.connect(func(): _toggle_auto())
	right_vb.add_child(_hud_btn_auto)

	_hud_btn_skip = _make_hud_btn("快进")
	_hud_btn_skip.pressed.connect(func(): _toggle_skip(false))
	right_vb.add_child(_hud_btn_skip)

	_hud_btn_lang = _make_hud_btn("中/日")
	_hud_btn_lang.pressed.connect(func(): _toggle_language())
	right_vb.add_child(_hud_btn_lang)

	_apply_safe_area_insets()

func _apply_safe_area_insets() -> void:
	var safe := DisplayServer.get_display_safe_area()
	var win_sz := DisplayServer.window_get_size()
	if win_sz.x <= 0 or win_sz.y <= 0:
		return
	_last_safe_area = safe
	var left_pad := clampf(float(safe.position.x) / float(win_sz.x) * 1280.0, 0.0, 44.0)
	var right_pad := clampf(float(win_sz.x - (safe.position.x + safe.size.x)) / float(win_sz.x) * 1280.0, 0.0, 44.0)
	var left_node := _side_hud.get_node_or_null("LeftHud") as Control
	var right_node := _side_hud.get_node_or_null("RightHud") as Control
	if left_node:
		left_node.position.x = 14.0 + left_pad * 0.5
	if right_node:
		right_node.position.x = 1142.0 - right_pad * 0.5

func _make_hud_btn(label: String) -> Button:
	var b := Button.new()
	b.text = label
	b.custom_minimum_size = Vector2(116, 62)
	if ui_font != null:
		b.add_theme_font_override("font", ui_font)
	b.add_theme_font_size_override("font_size", 20)
	var sb := StyleBoxFlat.new()
	sb.bg_color = Color(0.11, 0.14, 0.22, 0.85)
	sb.border_color = Color(0.55, 0.62, 0.78, 0.7)
	sb.set_border_width_all(1)
	sb.set_corner_radius_all(10)
	b.add_theme_stylebox_override("normal", sb)
	var sb_h := sb.duplicate()
	sb_h.bg_color = Color(0.22, 0.28, 0.42, 0.95)
	sb_h.border_color = Color(0.95, 0.84, 0.48, 0.95)
	b.add_theme_stylebox_override("hover", sb_h)
	b.add_theme_stylebox_override("pressed", sb_h)
	return b

func _init_engine_and_mount() -> void:
	if not ClassDB.class_exists("GdKizunaEngine"):
		push_error("[Main] GDExtension 类 GdKizunaEngine 未注册！请检查 project/bin/kazoku_bridge.dll")
		modal_ui.setup(null, audio, ui_font)
		modal_ui.show_byoa_guide(OS.get_user_data_dir())
		return

	engine = ClassDB.instantiate("GdKizunaEngine")
	engine.name = "GdKizunaEngine"
	add_child(engine)
	modal_ui.setup(engine, audio, ui_font)
	_try_mount_byoa()

func _try_mount_byoa() -> void:
	if engine == null:
		return
	var user_dir := OS.get_user_data_dir()
	var cands := PackedStringArray()
	if _cli_byoa != "":
		cands.append(_cli_byoa)
	# iOS 铁律：user:// 即 Documents，首选 user_dir/Archive
	cands.append(user_dir)
	cands.append(user_dir.path_join("kazoku_keikaku_BYOA"))
	# Windows 本地开发与试玩路径
	var exe_dir := OS.get_executable_path().get_base_dir()
	cands.append(exe_dir.path_join("kazoku_keikaku_BYOA"))
	cands.append(exe_dir.path_join("..").path_join("kazoku_keikaku_BYOA"))
	cands.append("U:/anti/yz/projects/kazoku_keikaku_BYOA")

	var save_dir := _cli_save_dir if _cli_save_dir != "" else user_dir.path_join("saves")
	var res_str := str(engine.call("mount_and_boot", cands, save_dir))
	var res = JSON.parse_string(res_str)
	if not (res is Dictionary and bool(res.get("ok", false))):
		modal_ui.show_byoa_guide(user_dir)
		return

	modal_ui.hide_byoa_guide()
	_load_dialogue_skin_and_cursors()
	_sync_audio_from_engine()
	_refresh_hud_labels()

	if _cli_script != "":
		engine.call("jump_to_script", _cli_script, _cli_label)

func _load_dialogue_skin_and_cursors() -> void:
	var skin_dict: Dictionary = engine.call("read_image_rgba", "KA_M.GG2")
	if bool(skin_dict.get("ok", false)):
		var w := int(skin_dict["width"])
		var h := int(skin_dict["height"])
		var px: PackedByteArray = skin_dict["pixels"]
		var img := Image.create_from_data(w, h, false, Image.FORMAT_RGBA8, px)
		_dialogue_bg_tex = ImageTexture.create_from_image(img)
		_dialogue_bg.texture = _dialogue_bg_tex

	_cursor_frames_text = _load_cursor_tex_array("KA_TEXT")
	_cursor_frames_auto = _load_cursor_tex_array("KA_AUTO")

func _load_cursor_tex_array(name: String) -> Array[ImageTexture]:
	var out: Array[ImageTexture] = []
	var d: Dictionary = engine.call("read_cursor_frames", name)
	if not bool(d.get("ok", false)):
		return out
	for f in d.get("frames", []):
		var img := Image.create_from_data(int(f["width"]), int(f["height"]), false, Image.FORMAT_RGBA8, f["pixels"])
		out.append(ImageTexture.create_from_image(img))
	return out

func _process(delta: float) -> void:
	# 兜底检测 iOS 横屏 180 度翻转（宽高不变时可能不触发 WM_SIZE_CHANGED）
	if OS.has_feature("ios"):
		_safe_area_poll_accum += delta
		if _safe_area_poll_accum >= 0.5:
			_safe_area_poll_accum = 0.0
			var cur_safe := DisplayServer.get_display_safe_area()
			if cur_safe != _last_safe_area:
				_apply_safe_area_insets()

	if engine == null or not bool(engine.call("is_mounted")):
		return

	# 任意模态弹窗打开期间自动冻结主舞台 Auto/Skip 与演出时钟
	if modal_ui.is_any_modal_open():
		return

	# PC Ctrl / Shift 按住临时快进映射（区分按住快进与按钮切换快进，且非剧情界面禁开）
	if not OS.has_feature("ios"):
		var ctrl_down := Input.is_key_pressed(KEY_CTRL)
		var shift_down := Input.is_key_pressed(KEY_SHIFT)
		if (ctrl_down or shift_down) and _is_story_playback_allowed():
			var want_read_only := not ctrl_down
			if not _key_skip_held or not bool(_get_status().get("skip_mode", false)):
				_key_skip_held = true
				engine.call("set_skip_mode", true, want_read_only)
				_refresh_hud_labels()
		elif _key_skip_held and not ctrl_down and not shift_down:
			_key_skip_held = false
			engine.call("set_skip_mode", false, true)
			_refresh_hud_labels()

	var delta_ms := int(clampf(delta * 1000.0, 1.0, 100.0))

	# 推进震动表现
	if _shake_remaining > 0:
		_shake_accum += delta
		if _shake_accum >= _shake_interval:
			_shake_accum = 0.0
			_shake_remaining -= 1
			if _shake_remaining <= 0:
				_stage_shake_root.position = Vector2(STAGE_OFFSET_X, 0.0)
			else:
				var sign_val := 1.0 if (_shake_remaining % 2 == 0) else -1.0
				_stage_shake_root.position = Vector2(
					STAGE_OFFSET_X + sign_val * _shake_amp.x * STAGE_SCALE,
					sign_val * _shake_amp.y * STAGE_SCALE
				)

	# 推进转场 Shader / Rust CPU 插帧
	if _trans_active:
		_trans_elapsed_ms += float(delta_ms)
		var p := clampf(_trans_elapsed_ms / maxf(1.0, _trans_dur_ms), 0.0, 1.0)
		if _trans_is_cpu:
			var frame_px: PackedByteArray = engine.call("render_cpu_transition_rgba", p)
			if frame_px.size() == VIEW_W * VIEW_H * 4:
				_img_to.set_data(VIEW_W, VIEW_H, false, Image.FORMAT_RGBA8, frame_px)
				_tex_to.update(_img_to)
		else:
			_stage_mat.set_shader_parameter("progress", p)
		if p >= 1.0:
			_trans_active = false
			_stage_mat.set_shader_parameter("trans_mode", 0)
			_stage_mat.set_shader_parameter("progress", 1.0)

	# 驱动 Rust VM 一帧并消费全部增量事件
	var wait_json := str(engine.call("step_tick", delta_ms, 8000))
	_consume_vm_events()
	if wait_json == "\"Halted\"":
		_handle_vm_halted()

func _consume_vm_events() -> void:
	var evs_json := str(engine.call("poll_events_json"))
	if evs_json == "[]" or evs_json == "":
		return
	var evs = JSON.parse_string(evs_json)
	if not (evs is Array):
		return

	for ev in evs:
		if ev is String:
			if ev == "DisplayFrameUpdated":
				_update_display_texture()
			elif ev == "VoiceStop":
				audio.stop_voice()
			continue
		if not (ev is Dictionary):
			continue

		if ev.has("DisplayViewportMoved"):
			var d: Dictionary = ev["DisplayViewportMoved"]
			_apply_viewport_scroll(
				int(d["surface_id"]),
				int(d["vx"]),
				int(d["vy"]),
				int(d["surf_w"]),
				int(d["surf_h"]),
				int(d.get("surf_gen", -1))
			)
		elif ev.has("TransitionStarted"):
			_start_transition(ev["TransitionStarted"])
		elif ev.has("ScreenShake"):
			var sh: Dictionary = ev["ScreenShake"]
			_shake_remaining = int(sh["count"]) * 2
			_shake_amp = Vector2(float(sh["amp_x"]), float(sh["amp_y"]))
			_shake_interval = maxf(0.016, float(sh["interval_ms"]) / 1000.0)
			_shake_accum = 0.0
		elif ev.has("TextUpdated"):
			_render_dialogue(ev["TextUpdated"])
		elif ev.has("ChoicesUpdated"):
			_render_choices(ev["ChoicesUpdated"])
		elif ev.has("BgmPlay"):
			var b: Dictionary = ev["BgmPlay"]
			audio.play_bgm_bytes(engine.call("read_bgm_ogg", str(b["name"])), bool(b["looping"]))
		elif ev.has("BgmStop"):
			audio.stop_bgm(int(ev["BgmStop"]["fade_ms"]))
		elif ev.has("BgmFade"):
			audio.stop_bgm(int(ev["BgmFade"]["fade_ms"]))
		elif ev.has("SePlay"):
			var s: Dictionary = ev["SePlay"]
			audio.play_se_bytes(int(s["channel"]), engine.call("read_se_ogg", str(s["name"])), bool(s["looping"]))
		elif ev.has("SeStop"):
			audio.stop_se(int(ev["SeStop"]["channel"]))
		elif ev.has("VoicePlay"):
			var v: Dictionary = ev["VoicePlay"]
			audio.play_voice_bytes(engine.call("read_voice_ogg", str(v["name"])))
		elif ev.has("MoviePlay"):
			_start_movie(ev["MoviePlay"])
		elif ev.has("OpenSystemDialog"):
			var dt := int(ev["OpenSystemDialog"])
			if dt == 1 or dt == 2:
				modal_ui.open_save_load("load")
		elif ev.has("LanguageChanged"):
			_refresh_hud_labels()
			modal_ui.refresh_if_open()
		elif ev.has("PlaybackModeChanged"):
			var pm: Dictionary = ev["PlaybackModeChanged"]
			if not bool(pm.get("skip_mode", false)):
				_key_skip_held = false
			_refresh_hud_labels()

func _update_display_texture() -> void:
	_trans_active = false
	_scroll_surf_id = -1
	_scroll_surf_gen = -1
	_stage_mat.set_shader_parameter("scroll_uv_offset", Vector2.ZERO)
	_stage_mat.set_shader_parameter("scroll_uv_scale", Vector2.ONE)
	_stage_mat.set_shader_parameter("trans_mode", 0)
	_stage_mat.set_shader_parameter("progress", 1.0)
	_stage_mat.set_shader_parameter("tex_to", _tex_to)
	var rgba: PackedByteArray = engine.call("get_display_rgba")
	if rgba.size() == VIEW_W * VIEW_H * 4:
		_img_to.set_data(VIEW_W, VIEW_H, false, Image.FORMAT_RGBA8, rgba)
		_tex_to.update(_img_to)

func _apply_viewport_scroll(surf_id: int, vx: int, vy: int, sw: int, sh: int, surf_gen: int = -1) -> void:
	# 师父红线：大画布（如 640x960 / 960x680 / 1280x480）上传整图走 Shader 移 UV，禁 CPU 逐帧裁切
	if sw <= VIEW_W and sh <= VIEW_H:
		_update_display_texture()
		return
	_trans_active = false
	if _scroll_surf_id != surf_id or _scroll_surf_gen != surf_gen or _tex_scroll == null:
		var info: Dictionary = engine.call("get_surface_info", surf_id)
		if bool(info.get("ok", false)):
			var simg := Image.create_from_data(int(info["width"]), int(info["height"]), false, Image.FORMAT_RGBA8, info["pixels"])
			_tex_scroll = ImageTexture.create_from_image(simg)
			_scroll_surf_id = surf_id
			_scroll_surf_gen = surf_gen
	if _tex_scroll != null:
		_stage_mat.set_shader_parameter("tex_to", _tex_scroll)
		_stage_mat.set_shader_parameter("scroll_uv_scale", Vector2(float(VIEW_W) / float(sw), float(VIEW_H) / float(sh)))
		_stage_mat.set_shader_parameter("scroll_uv_offset", Vector2(float(vx) / float(sw), float(vy) / float(sh)))
		_stage_mat.set_shader_parameter("trans_mode", 0)
		_stage_mat.set_shader_parameter("progress", 1.0)

func _start_transition(cmd: Dictionary) -> void:
	var from_px: PackedByteArray = engine.call("get_transition_from_rgba")
	var to_px: PackedByteArray = engine.call("get_transition_to_rgba")
	if from_px.size() == VIEW_W * VIEW_H * 4:
		_img_from.set_data(VIEW_W, VIEW_H, false, Image.FORMAT_RGBA8, from_px)
		_tex_from.update(_img_from)
	if to_px.size() == VIEW_W * VIEW_H * 4:
		_img_to.set_data(VIEW_W, VIEW_H, false, Image.FORMAT_RGBA8, to_px)
		_tex_to.update(_img_to)

	_stage_mat.set_shader_parameter("tex_from", _tex_from)
	_stage_mat.set_shader_parameter("tex_to", _tex_to)
	_stage_mat.set_shader_parameter("scroll_uv_offset", Vector2.ZERO)
	_stage_mat.set_shader_parameter("scroll_uv_scale", Vector2.ONE)

	_trans_dur_ms = maxf(16.0, float(cmd.get("duration_ms", 300)))
	_trans_elapsed_ms = 0.0
	_trans_active = true
	_trans_is_cpu = str(cmd.get("backend", "")) == "RustCpuFrame"

	if _trans_is_cpu:
		_stage_mat.set_shader_parameter("trans_mode", 0)
		_stage_mat.set_shader_parameter("progress", 1.0)
		return

	var kind = cmd.get("kind", {})
	var smode := 1 # 默认 CrossFade
	if kind is String:
		if kind == "CrossFade": smode = 1
		elif kind == "VerticalWipe": smode = 5
	elif kind is Dictionary:
		if kind.has("MaskWipe"):
			smode = 2
			var mw: Dictionary = kind["MaskWipe"]
			var m_bytes: PackedByteArray = engine.call("get_transition_mask_r8")
			if m_bytes.size() == 320 * 240:
				_img_mask.set_data(320, 240, false, Image.FORMAT_L8, m_bytes)
				_tex_mask.update(_img_mask)
			_stage_mat.set_shader_parameter("mask_invert", bool(mw.get("invert", false)))
		elif kind.has("FadeToColor"):
			smode = 14
			var fc: Dictionary = kind["FadeToColor"]
			_stage_mat.set_shader_parameter("fade_color", Vector3(float(fc["r"]) / 255.0, float(fc["g"]) / 255.0, float(fc["b"]) / 255.0))
		elif kind.has("HorizontalWipe"):
			smode = 3 if bool(kind["HorizontalWipe"].get("left_to_right", true)) else 4
		elif kind.has("VerticalSlide"):
			smode = 5 if bool(kind["VerticalSlide"].get("top_to_bottom", true)) else 6
		elif kind.has("HorizontalPush"):
			smode = 7 if bool(kind["HorizontalPush"].get("left_to_right", true)) else 8
		elif kind.has("VerticalPush"):
			smode = 9 if bool(kind["VerticalPush"].get("top_to_bottom", true)) else 10
		elif kind.has("HorizontalBlinds"):
			smode = 11
		elif kind.has("VerticalBlinds"):
			smode = 12
		elif kind.has("DirectionalIris"):
			smode = 13

	_stage_mat.set_shader_parameter("trans_mode", smode)
	_stage_mat.set_shader_parameter("progress", 0.0)

func _start_movie(m: Dictionary) -> void:
	var path := str(m.get("resolved_path", ""))
	if path == "" or not FileAccess.file_exists(path):
		engine.call("movie_finished")
		return
	var stream := VideoStreamTheora.new()
	stream.file = path
	_movie_player.stream = stream
	_movie_player.paused = false
	_movie_paused_by_os = false
	_movie_started_ms = Time.get_ticks_msec()
	_movie_press_valid = false
	_movie_player.visible = true
	_movie_player.play()

func _stop_movie_visual_only() -> void:
	if _movie_player != null:
		_movie_player.stop()
		_movie_player.paused = false
		_movie_player.visible = false
		_movie_player.stream = null
	_movie_paused_by_os = false
	_movie_started_ms = 0
	_movie_press_valid = false

func _on_movie_finished() -> void:
	_stop_movie_visual_only()
	if engine != null:
		engine.call("movie_finished")

func _render_dialogue(d: Dictionary) -> void:
	var vis := bool(d.get("visible", false))
	for c in _dialogue_lines_root.get_children():
		_dialogue_lines_root.remove_child(c)
		c.queue_free()

	var all_lines: Array = []
	all_lines.append_array(d.get("primary_lines", []))
	all_lines.append_array(d.get("secondary_lines", []))

	var has_text := false
	for line in all_lines:
		if str(line.get("text", "")) != "":
			has_text = true
			break
	_dialogue_has_text = has_text
	_dialogue_layer.visible = vis and has_text and not _ui_hidden

	if not vis or not has_text:
		_wait_cursor_rect.visible = false
		return

	# 由 Rust 精确算好的 (x, y, font_size, visible_chars) 逐行渲染，还原打字机并杜绝 RichTextLabel 漂移
	for line in all_lines:
		var lbl := Label.new()
		var full_text := str(line.get("text", ""))
		if line.has("visible_text"):
			lbl.text = str(line.get("visible_text", ""))
		else:
			var vis_chars := int(line.get("visible_chars", full_text.length()))
			lbl.text = full_text.substr(0, clampi(vis_chars, 0, full_text.length()))
		var lx := float(line.get("x", 60)) * STAGE_SCALE
		var ly := float(line.get("y", 336)) * STAGE_SCALE
		var fsz := int(round(float(line.get("font_size", 20)) * STAGE_SCALE))
		lbl.position = Vector2(lx, ly)
		lbl.size = Vector2(540.0 * STAGE_SCALE, float(fsz + 10))
		lbl.mouse_filter = Control.MOUSE_FILTER_IGNORE
		if ui_font != null:
			lbl.add_theme_font_override("font", ui_font)
		lbl.add_theme_font_size_override("font_size", fsz)
		var col_d: Dictionary = line.get("color", {"r": 255, "g": 255, "b": 255})
		var sh_d: Dictionary = line.get("shadow_color", {"r": 8, "g": 12, "b": 72})
		lbl.add_theme_color_override("font_color", Color(float(col_d["r"]) / 255.0, float(col_d["g"]) / 255.0, float(col_d["b"]) / 255.0))
		lbl.add_theme_color_override("font_shadow_color", Color(float(sh_d["r"]) / 255.0, float(sh_d["g"]) / 255.0, float(sh_d["b"]) / 255.0, 0.92))
		lbl.add_theme_constant_override("shadow_offset_x", 3)
		lbl.add_theme_constant_override("shadow_offset_y", 2)
		_dialogue_lines_root.add_child(lbl)

	_wait_cursor_rect.visible = bool(d.get("waiting_click", false)) and not _ui_hidden

func _on_cursor_anim_tick() -> void:
	if not _wait_cursor_rect.visible:
		return
	var status: Dictionary = _get_status()
	var frames := _cursor_frames_auto if bool(status.get("auto_mode", false)) else _cursor_frames_text
	if frames.is_empty():
		return
	_cursor_frame_idx = (_cursor_frame_idx + 1) % frames.size()
	_wait_cursor_rect.texture = frames[_cursor_frame_idx]

func _render_choices(d: Dictionary) -> void:
	var vis := bool(d.get("visible", false))
	_choice_layer.visible = vis
	for c in _choice_layer.get_children():
		_choice_layer.remove_child(c)
		c.queue_free()
	if not vis:
		return

	var items: Array = d.get("items", [])
	# 居中垂直容器：彻底避免原版对话框相对坐标导致重叠/偏左，且严格避让底框区 (y=480..708)
	var vb := VBoxContainer.new()
	vb.name = "ChoiceVBox"
	vb.alignment = BoxContainer.ALIGNMENT_CENTER
	vb.add_theme_constant_override("separation", 18)
	vb.position = Vector2(180.0, 96.0)
	vb.size = Vector2(600.0, 350.0)
	_choice_layer.add_child(vb)

	for i in range(items.size()):
		var item: Dictionary = items[i]
		var cid := int(item.get("id", i))
		var btn := Button.new()
		btn.text = str(item.get("text_display", item.get("text_jp", "")))
		btn.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		btn.custom_minimum_size = Vector2(560.0, 56.0)
		if ui_font != null:
			btn.add_theme_font_override("font", ui_font)
		btn.add_theme_font_size_override("font_size", 24)
		var sb := StyleBoxFlat.new()
		sb.bg_color = Color(0.08, 0.11, 0.19, 0.92)
		sb.border_color = Color(0.92, 0.78, 0.44, 0.94)
		sb.set_border_width_all(2)
		sb.set_corner_radius_all(10)
		btn.add_theme_stylebox_override("normal", sb)
		var sb_h := sb.duplicate()
		sb_h.bg_color = Color(0.22, 0.28, 0.46, 0.98)
		sb_h.border_color = Color(1.0, 0.92, 0.62, 1.0)
		btn.add_theme_stylebox_override("hover", sb_h)
		btn.add_theme_stylebox_override("pressed", sb_h)
		btn.pressed.connect(func():
			if engine != null:
				engine.call("select_choice", cid)
		)
		vb.add_child(btn)

# === 全局输入处理（PC 1:1 键鼠 + iOS 触控防呆 + 64 热区三态防吞态） ===

func _input(event: InputEvent) -> void:
	if engine == null or not bool(engine.call("is_mounted")):
		return

	# 防呆铁律：拦截双向派生伪事件（iOS 触摸派生伪鼠标 + Windows 鼠标派生伪触摸），杜绝同帧双发连跳/吞热区点击
	if (event is InputEventMouse or event is InputEventScreenTouch or event is InputEventScreenDrag) and event.device == InputEvent.DEVICE_ID_EMULATION:
		return

	# 模态弹窗开启时仅响应 Esc 关闭
	if modal_ui.is_any_modal_open():
		if event is InputEventKey and event.pressed and not event.echo and event.keycode == KEY_ESCAPE:
			modal_ui.close_modal()
			get_viewport().set_input_as_handled()
		return

	# 1. 触屏多指与上滑手势（iOS 原生触摸）
	if event is InputEventScreenTouch:
		_handle_screen_touch(event)
		return
	if event is InputEventScreenDrag:
		_handle_screen_drag(event)
		return

	# 2. PC 键盘快捷键（100% 复刻原版，Space 无绑定）
	if event is InputEventKey:
		_handle_key(event)
		return

	# 3. 鼠标移动与点击/滚轮
	if event is InputEventMouseMotion:
		var st_pos := _to_stage_coords(event.position)
		if st_pos.x >= 0 and st_pos.x < VIEW_W and st_pos.y >= 0 and st_pos.y < VIEW_H:
			engine.call("hotspot_hover", int(st_pos.x), int(st_pos.y))
		return

	if event is InputEventMouseButton:
		_handle_mouse_button(event)

func _handle_screen_touch(ev: InputEventScreenTouch) -> void:
	if ev.pressed:
		_active_touches[ev.index] = ev.position
		if _active_touches.size() == 2:
			_two_finger_gesture = true
			_stage_touch_down = false
			_movie_press_valid = false
			_toggle_ui_hidden()
			get_viewport().set_input_as_handled()
			return
		if _is_in_side_hud(ev.position) or _choice_layer.visible:
			_stage_touch_down = false
			_movie_press_valid = false
			return
		if _intercept_stop_modes_on_press():
			_stage_touch_down = false
			_movie_press_valid = false
			get_viewport().set_input_as_handled()
			return
		_stage_touch_down = true
		_movie_press_valid = _movie_player.visible and (Time.get_ticks_msec() - _movie_started_ms >= 350)
		_swipe_start_pos = ev.position
		_swipe_tracking = true
		var st := _to_stage_coords(ev.position)
		if st.x >= 0 and st.x < VIEW_W and st.y >= 0 and st.y < VIEW_H:
			# 师父红线：按下仅发 Hover 触发高亮，严禁同帧发 Click
			engine.call("hotspot_pointer_down", int(st.x), int(st.y))
	else:
		_active_touches.erase(ev.index)
		if _two_finger_gesture:
			if _active_touches.is_empty():
				_two_finger_gesture = false
			_stage_touch_down = false
			_movie_press_valid = false
			get_viewport().set_input_as_handled()
			return
		if _consume_next_up:
			_consume_next_up = false
			_stage_touch_down = false
			_movie_press_valid = false
			get_viewport().set_input_as_handled()
			return
		if _is_in_side_hud(ev.position) or _choice_layer.visible:
			_stage_touch_down = false
			_movie_press_valid = false
			return
		if not _stage_touch_down:
			_swipe_tracking = false
			_movie_press_valid = false
			return
		_stage_touch_down = false
		if _swipe_tracking and (_swipe_start_pos.y - ev.position.y) > 85.0:
			_swipe_tracking = false
			_movie_press_valid = false
			_open_backlog_safe()
			get_viewport().set_input_as_handled()
			return
		_swipe_tracking = false
		_dispatch_stage_pointer_up(ev.position)
		get_viewport().set_input_as_handled()

func _handle_screen_drag(ev: InputEventScreenDrag) -> void:
	if _active_touches.size() == 1 and not _is_in_side_hud(ev.position) and not _choice_layer.visible:
		var st := _to_stage_coords(ev.position)
		if st.x >= 0 and st.x < VIEW_W and st.y >= 0 and st.y < VIEW_H:
			engine.call("hotspot_hover", int(st.x), int(st.y))

func _handle_mouse_button(ev: InputEventMouseButton) -> void:
	if ev.button_index == MOUSE_BUTTON_WHEEL_UP and ev.pressed:
		_open_backlog_safe()
		get_viewport().set_input_as_handled()
		return
	if ev.button_index == MOUSE_BUTTON_MIDDLE and not ev.pressed:
		_toggle_ui_hidden()
		get_viewport().set_input_as_handled()
		return
	if ev.button_index == MOUSE_BUTTON_RIGHT and ev.pressed:
		if _ui_hidden:
			_toggle_ui_hidden()
		elif _is_hotspot_wait():
			engine.call("hotspot_right_click")
		else:
			_open_system_menu_safe()
		get_viewport().set_input_as_handled()
		return
	if ev.button_index == MOUSE_BUTTON_LEFT:
		if _is_in_side_hud(ev.position) or _choice_layer.visible:
			if ev.pressed:
				_stage_mouse_down = false
				_movie_press_valid = false
			return
		if ev.pressed:
			if _intercept_stop_modes_on_press():
				_stage_mouse_down = false
				_movie_press_valid = false
				get_viewport().set_input_as_handled()
				return
			_stage_mouse_down = true
			_movie_press_valid = _movie_player.visible and (Time.get_ticks_msec() - _movie_started_ms >= 350)
			var st := _to_stage_coords(ev.position)
			if st.x >= 0 and st.x < VIEW_W and st.y >= 0 and st.y < VIEW_H:
				engine.call("hotspot_pointer_down", int(st.x), int(st.y))
		else:
			if _consume_next_up:
				_consume_next_up = false
				_stage_mouse_down = false
				_movie_press_valid = false
				get_viewport().set_input_as_handled()
				return
			if not _stage_mouse_down:
				_movie_press_valid = false
				return
			_stage_mouse_down = false
			_dispatch_stage_pointer_up(ev.position)

func _dispatch_stage_pointer_up(pos: Vector2) -> void:
	if _movie_player.visible:
		if _movie_press_valid and (Time.get_ticks_msec() - _movie_started_ms >= 350):
			_on_movie_finished()
		_movie_press_valid = false
		return
	var st := _to_stage_coords(pos)
	if _is_hotspot_wait():
		if st.x >= 0 and st.x < VIEW_W and st.y >= 0 and st.y < VIEW_H:
			var hit := int(engine.call("hotspot_pointer_up", int(st.x), int(st.y)))
			# CG 鉴赏连续点击看差分：仅当未命中脚本热区（如返回键 MODORU）时推进差分点击
			if hit < 0 and bool(_get_status().get("in_cg_mode", false)):
				engine.call("advance_click")
		return
	engine.call("advance_click")

func _handle_key(ev: InputEventKey) -> void:
	if not ev.pressed:
		if (ev.keycode == KEY_CTRL or ev.keycode == KEY_SHIFT) and _key_skip_held:
			if not Input.is_key_pressed(KEY_CTRL) and not Input.is_key_pressed(KEY_SHIFT):
				_key_skip_held = false
				engine.call("set_skip_mode", false, true)
				_refresh_hud_labels()
		return
	if ev.echo:
		return
	match ev.keycode:
		KEY_ENTER, KEY_KP_ENTER:
			if ev.alt_pressed:
				_toggle_fullscreen()
			elif _ui_hidden:
				_toggle_ui_hidden()
			elif _movie_player.visible:
				if Time.get_ticks_msec() - _movie_started_ms >= 350:
					_on_movie_finished()
			else:
				engine.call("advance_click")
			get_viewport().set_input_as_handled()
		KEY_ESCAPE:
			_toggle_ui_hidden()
			get_viewport().set_input_as_handled()
		KEY_TAB:
			_open_system_menu_safe()
			get_viewport().set_input_as_handled()
		KEY_PAGEUP, KEY_HOME:
			_open_backlog_safe()
			get_viewport().set_input_as_handled()
		KEY_F1:
			modal_ui.open_help()
			get_viewport().set_input_as_handled()
		# KEY_SPACE: 原版未绑定，严格保持无响应！

func _intercept_stop_modes_on_press() -> bool:
	if _ui_hidden:
		_toggle_ui_hidden()
		_consume_next_up = true
		return true
	var status := _get_status()
	if bool(status.get("auto_mode", false)) or bool(status.get("skip_mode", false)):
		engine.call("stop_auto_and_skip")
		_consume_next_up = true
		_refresh_hud_labels()
		return true
	return false

func _is_in_side_hud(pos: Vector2) -> bool:
	if _ui_hidden or not _side_hud.visible:
		return false
	return pos.x < STAGE_OFFSET_X or pos.x > (STAGE_OFFSET_X + 960.0)

func _to_stage_coords(pos: Vector2) -> Vector2:
	return Vector2((pos.x - STAGE_OFFSET_X) / STAGE_SCALE, pos.y / STAGE_SCALE)

func _is_hotspot_wait() -> bool:
	var ws = _get_status().get("wait_state", "")
	return ws is Dictionary and ws.has("Hotspot")

func _is_story_playback_allowed() -> bool:
	if engine == null or _movie_player.visible or _choice_layer.visible:
		return false
	var st := _get_status()
	var scr := str(st.get("script", ""))
	if scr in ["TITLE.ISF", "CGMODE.ISF", "BGMMODE.ISF", "SEXMODE.ISF"]:
		return false
	var ws = st.get("wait_state", "")
	if ws is Dictionary and (ws.has("Hotspot") or ws.has("Choice") or ws.has("Movie") or ws.has("SystemDialog")):
		return false
	if ws is String and ws == "Halted":
		return false
	return true

func _reset_transient_touch_state() -> void:
	_active_touches.clear()
	_two_finger_gesture = false
	_swipe_tracking = false
	_stage_touch_down = false
	_stage_mouse_down = false
	_consume_next_up = false
	_movie_press_valid = false

func _toggle_ui_hidden() -> void:
	_ui_hidden = not _ui_hidden
	_side_hud.visible = not _ui_hidden
	var status := _get_status()
	_dialogue_layer.visible = bool(status.get("text_visible", false)) and _dialogue_has_text and not _ui_hidden

func _toggle_auto() -> void:
	var cur := bool(_get_status().get("auto_mode", false))
	if not cur and not _is_story_playback_allowed():
		_refresh_hud_labels()
		return
	engine.call("set_auto_mode", not cur)
	_refresh_hud_labels()

func _toggle_skip(read_only: bool) -> void:
	var cur := bool(_get_status().get("skip_mode", false))
	if not cur and not _is_story_playback_allowed():
		_refresh_hud_labels()
		return
	_key_skip_held = false
	engine.call("set_skip_mode", not cur, read_only)
	_refresh_hud_labels()

func _toggle_language() -> void:
	var next_lang := "jp" if str(engine.call("get_language")) == "zh" else "zh"
	engine.call("set_language", next_lang)
	_refresh_hud_labels()
	modal_ui.show_toast("已切换为简体中文" if next_lang == "zh" else "日本語に切り替えました")

func _toggle_fullscreen() -> void:
	if OS.has_feature("ios"):
		return
	var cur := DisplayServer.window_get_mode()
	if cur == DisplayServer.WINDOW_MODE_FULLSCREEN:
		DisplayServer.window_set_mode(DisplayServer.WINDOW_MODE_WINDOWED)
	else:
		DisplayServer.window_set_mode(DisplayServer.WINDOW_MODE_FULLSCREEN)

func _open_system_menu_safe() -> void:
	engine.call("stop_auto_and_skip")
	modal_ui.open_system_menu()

func _open_backlog_safe() -> void:
	engine.call("stop_auto_and_skip")
	modal_ui.open_backlog()

func _on_modal_visibility_changed(is_open: bool) -> void:
	if engine == null:
		return
	if _movie_player != null and _movie_player.visible:
		_movie_player.paused = is_open or _movie_paused_by_os
	if is_open:
		_reset_transient_touch_state()
		_key_skip_held = false
		engine.call("stop_auto_and_skip")
		_refresh_hud_labels()
	else:
		# 关闭由脚本 0xE5/0xA6 触发的系统弹窗（如标题“继续游戏”读档框）后，唤醒 VM 返回标题循环
		engine.call("dismiss_system_dialog")
		_refresh_hud_labels()

func _handle_vm_halted() -> void:
	_stop_movie_visual_only()
	if OS.has_feature("ios"):
		audio.stop_voice()
		audio.stop_all_se()
		engine.call("return_to_title")
		_refresh_hud_labels()
		modal_ui.show_toast("已返回标题画面" if str(engine.call("get_language")) == "zh" else "タイトルへ戻りました")
	else:
		get_tree().quit()

func _on_modal_action(act: String, payload: Variant) -> void:
	if engine == null:
		return
	match act:
		"toggle_skip_all": _toggle_skip(false)
		"toggle_skip_read": _toggle_skip(true)
		"toggle_auto": _toggle_auto()
		"hide_ui": _toggle_ui_hidden()
		"toggle_language": _toggle_language()
		"set_language":
			engine.call("set_language", str(payload))
			_refresh_hud_labels()
		"toggle_fullscreen": _toggle_fullscreen()
		"return_to_title":
			_stop_movie_visual_only()
			audio.stop_voice()
			audio.stop_all_se()
			engine.call("return_to_title")
			_refresh_hud_labels()
		"quit_game":
			engine.call("flush_persistent_state")
			if OS.has_feature("ios"):
				_stop_movie_visual_only()
				audio.stop_voice()
				audio.stop_all_se()
				engine.call("return_to_title")
				_refresh_hud_labels()
			else:
				get_tree().quit()
		"load_slot":
			_stop_movie_visual_only()
			audio.stop_voice()
			audio.stop_all_se()
			engine.call("load_slot", int(payload))
			_refresh_hud_labels()
		"sync_audio_settings":
			_sync_audio_from_engine()
		"test_bgm":
			audio.play_bgm_bytes(engine.call("read_bgm_ogg", "02.OGG"), false)
		"test_se":
			audio.play_se_bytes(0, engine.call("read_se_ogg", "SE001.OGG"), false)
		"test_voice":
			audio.play_voice_bytes(engine.call("read_voice_ogg", "ONK0001.OGG"))
		"replay_voice":
			audio.play_voice_bytes(engine.call("read_voice_ogg", str(payload)))
		"rescan_byoa":
			_try_mount_byoa()

func _sync_audio_from_engine() -> void:
	if engine == null:
		return
	var cfg = JSON.parse_string(str(engine.call("get_settings_json")))
	if cfg is Dictionary:
		audio.apply_settings(
			true, true, true,
			float(cfg.get("bgm_volume", 0.85)),
			float(cfg.get("se_volume", 0.90)),
			float(cfg.get("voice_volume", 1.0))
		)

func _refresh_hud_labels() -> void:
	if engine == null:
		return
	var jp := str(engine.call("get_language")) == "jp"
	var st := _get_status()
	_hud_btn_menu.text = "メニュー" if jp else "菜单"
	_hud_btn_log.text = "履歴" if jp else "回看"
	_hud_btn_hide.text = "枠消" if jp else "隐UI"
	_hud_btn_auto.text = ("自動●" if bool(st.get("auto_mode", false)) else "自動") if jp else ("自动●" if bool(st.get("auto_mode", false)) else "自动")
	_hud_btn_skip.text = ("早送●" if bool(st.get("skip_mode", false)) else "早送") if jp else ("快进●" if bool(st.get("skip_mode", false)) else "快进")
	_hud_btn_lang.text = "日本語" if jp else "简体"

func _get_status() -> Dictionary:
	if engine == null:
		return {}
	var p = JSON.parse_string(str(engine.call("get_status_json")))
	return p if p is Dictionary else {}

func _notification(what: int) -> void:
	match what:
		NOTIFICATION_WM_SIZE_CHANGED:
			_apply_safe_area_insets()
		NOTIFICATION_APPLICATION_PAUSED, NOTIFICATION_APPLICATION_FOCUS_OUT:
			_reset_transient_touch_state()
			if audio != null:
				audio.set_os_paused(true)
			if _movie_player != null and _movie_player.visible:
				_movie_paused_by_os = true
				_movie_player.paused = true
			if engine != null:
				_key_skip_held = false
				engine.call("stop_auto_and_skip")
				engine.call("flush_persistent_state")
				_refresh_hud_labels()
		NOTIFICATION_APPLICATION_RESUMED, NOTIFICATION_APPLICATION_FOCUS_IN:
			_apply_safe_area_insets()
			if audio != null:
				audio.set_os_paused(false)
			if _movie_paused_by_os:
				_movie_paused_by_os = false
				if _movie_player != null and _movie_player.visible and not modal_ui.is_any_modal_open():
					_movie_player.paused = false
			if engine != null and not bool(engine.call("is_mounted")):
				_try_mount_byoa()
		NOTIFICATION_OS_MEMORY_WARNING:
			if engine != null:
				engine.call("on_memory_warning")
			_tex_scroll = null
			_scroll_surf_id = -1
			_scroll_surf_gen = -1

func _exit_tree() -> void:
	if engine != null and bool(engine.call("is_mounted")):
		engine.call("flush_persistent_state")
	_stop_movie_visual_only()
	if _cursor_anim_timer != null:
		_cursor_anim_timer.stop()
	_cursor_frames_text.clear()
	_cursor_frames_auto.clear()
	_dialogue_bg_tex = null
	_tex_scroll = null
	_tex_from = null
	_tex_to = null
	_tex_mask = null
