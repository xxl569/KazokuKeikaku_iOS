extends Node
class_name KazokuAudioManager

# 《家族计画 ～追忆～》纯表现层音频总线（零业务状态，仅托管 Godot AudioStreamOggVorbis 播放器）
# 支持：BGM 整曲无缝循环与淡出、8 路活跃 SE 池（映射原版 32 通道）、单通道 Voice 播完回调、切后台自动静音保活。

signal voice_playback_finished

var _bgm_player: AudioStreamPlayer
var _voice_player: AudioStreamPlayer
var _se_players: Array[AudioStreamPlayer] = []
var _bgm_fade_tween: Tween = null

var _bgm_enabled: bool = true
var _se_enabled: bool = true
var _voice_enabled: bool = true
var _bgm_vol: float = 0.85
var _se_vol: float = 0.90
var _voice_vol: float = 1.0
var _paused_by_os: bool = false

func _ready() -> void:
	process_mode = Node.PROCESS_MODE_PAUSABLE
	_bgm_player = AudioStreamPlayer.new()
	_bgm_player.name = "BgmPlayer"
	add_child(_bgm_player)

	_voice_player = AudioStreamPlayer.new()
	_voice_player.name = "VoicePlayer"
	_voice_player.finished.connect(func(): voice_playback_finished.emit())
	add_child(_voice_player)

	for i in range(8):
		var sp := AudioStreamPlayer.new()
		sp.name = "SePlayer_%d" % i
		add_child(sp)
		_se_players.append(sp)

	_apply_volumes()

func apply_settings(bgm_on: bool, se_on: bool, voice_on: bool, bgm_v: float, se_v: float, voice_v: float) -> void:
	_bgm_enabled = bgm_on
	_se_enabled = se_on
	_voice_enabled = voice_on
	_bgm_vol = clampf(bgm_v, 0.0, 1.0)
	_se_vol = clampf(se_v, 0.0, 1.0)
	_voice_vol = clampf(voice_v, 0.0, 1.0)
	_apply_volumes()

func _vol_to_db(enabled: bool, linear: float) -> float:
	if not enabled or linear <= 0.001 or _paused_by_os:
		return -80.0
	return linear_to_db(linear)

func _apply_volumes() -> void:
	if _bgm_player:
		_bgm_player.volume_db = _vol_to_db(_bgm_enabled, _bgm_vol)
	if _voice_player:
		_voice_player.volume_db = _vol_to_db(_voice_enabled, _voice_vol)
	var se_db := _vol_to_db(_se_enabled, _se_vol)
	for sp in _se_players:
		sp.volume_db = se_db

func play_bgm_bytes(ogg_bytes: PackedByteArray, looping: bool) -> void:
	if _bgm_fade_tween and _bgm_fade_tween.is_valid():
		_bgm_fade_tween.kill()
	if ogg_bytes.is_empty():
		return
	var stream := AudioStreamOggVorbis.load_from_buffer(ogg_bytes)
	if stream == null:
		return
	stream.loop = looping
	_bgm_player.stream = stream
	_bgm_player.volume_db = _vol_to_db(_bgm_enabled, _bgm_vol)
	_bgm_player.play()

func stop_bgm(fade_ms: int) -> void:
	if _bgm_fade_tween and _bgm_fade_tween.is_valid():
		_bgm_fade_tween.kill()
	if not _bgm_player.playing:
		return
	if fade_ms <= 30:
		_bgm_player.stop()
		return
	_bgm_fade_tween = create_tween()
	_bgm_fade_tween.tween_property(_bgm_player, "volume_db", -60.0, float(fade_ms) / 1000.0)
	_bgm_fade_tween.tween_callback(func():
		_bgm_player.stop()
		_bgm_player.volume_db = _vol_to_db(_bgm_enabled, _bgm_vol)
	)

func play_se_bytes(channel: int, ogg_bytes: PackedByteArray, looping: bool) -> void:
	if ogg_bytes.is_empty():
		return
	var idx := absi(channel) % _se_players.size()
	var stream := AudioStreamOggVorbis.load_from_buffer(ogg_bytes)
	if stream == null:
		return
	stream.loop = looping
	var sp := _se_players[idx]
	sp.stream = stream
	sp.volume_db = _vol_to_db(_se_enabled, _se_vol)
	sp.play()

func stop_se(channel: int) -> void:
	var idx := absi(channel) % _se_players.size()
	_se_players[idx].stop()

func stop_all_se() -> void:
	for sp in _se_players:
		sp.stop()

func play_voice_bytes(ogg_bytes: PackedByteArray) -> void:
	# 严格遵守防呆铁律：无语音句禁播上句语音，新句必先停旧语音
	_voice_player.stop()
	if ogg_bytes.is_empty() or not _voice_enabled:
		return
	var stream := AudioStreamOggVorbis.load_from_buffer(ogg_bytes)
	if stream == null:
		return
	stream.loop = false
	_voice_player.stream = stream
	_voice_player.volume_db = _vol_to_db(_voice_enabled, _voice_vol)
	_voice_player.play()

func stop_voice() -> void:
	_voice_player.stop()

func set_os_paused(paused: bool) -> void:
	_paused_by_os = paused
	_bgm_player.stream_paused = paused
	_voice_player.stream_paused = paused
	for sp in _se_players:
		sp.stream_paused = paused
	_apply_volumes()

func _exit_tree() -> void:
	if _bgm_fade_tween and _bgm_fade_tween.is_valid():
		_bgm_fade_tween.kill()
	if _bgm_player:
		_bgm_player.stop()
		_bgm_player.stream = null
	if _voice_player:
		_voice_player.stop()
		_voice_player.stream = null
	for sp in _se_players:
		sp.stop()
		sp.stream = null
