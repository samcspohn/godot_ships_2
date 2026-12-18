extends Node3D
class_name Fire

@onready var fire_emitter: ParticleEmitter = $FireEmitter
var _ship: Ship
var hp: HPManager
var lifetime: float = 0
var manager: FireManager = null
var _params: DOTParams:
	get:
		return manager.fparams.p() as DOTParams
	set(value):
		pass
var _owner: Ship = null

func ignite(__owner: Ship) -> void:
	_owner = __owner
	_owner.stats.damage_events.append({"type": "fire"})
	_owner.stats.fire_count += 1
	fire_emitter.start_emitting()
	_sync_activate.rpc()
	lifetime = 1.0
	if _Utils.authority():
		var zone_index := manager.fires.find(self)
		ReplayRecorder.record_fire_started(_ship, zone_index, __owner)

func _ready():
	_ship = $"../../.." as Ship
	await _ship.ready
	hp = _ship.health_controller
	var s = _ship.get_node("Hull").get_aabb().size.length() / 10.0
	fire_emitter.set_size(s)
	set_physics_process(_Utils.authority())

var _sec_clock := 0.0

func _physics_process(_delta: float) -> void:
	if _Utils.authority():
		_sec_clock += _delta
		var sec_tic := _sec_clock >= 1.0
		if sec_tic:
			_sec_clock -= 1.0
		if lifetime > 0 and sec_tic:
			_sync.rpc(lifetime)
			damage(1.0)
			var d = _params.dur
			lifetime -= 1.0 / d
			if lifetime <= 0:
				fire_emitter.stop_emitting()
				var zone_index := manager.fires.find(self)
				ReplayRecorder.record_fire_ended(_ship, zone_index)
				_sync_deactivate.rpc()

func damage(delta):
	if hp.is_alive():
		var max_hp = hp.max_hp
		var dmg_rate = _params.dmg_rate
		var dmg = max_hp * dmg_rate
		var dmg_sunk = hp.apply_damage(dmg * delta, dmg * delta, null, false, HPManager.DAMAGE_TYPE.FIRE, HPManager.DAMAGE_LEVEL.LIGHT, _owner, 1.0)
		_owner.stats.fire_damage += dmg_sunk[0]
		_owner.stats.total_damage += dmg_sunk[0]
		_ship.stats.add_potential(dmg_sunk[0], _owner)
		_owner.stats.damage_ship(_ship, dmg_sunk[0])
		if _Utils.authority() and dmg_sunk[0] > 0.0:
			ReplayRecorder.record_fire_damage(_owner, _ship, dmg_sunk[0])

@rpc("authority", "unreliable_ordered")
func _sync(l):
	lifetime = l

@rpc("authority", "reliable")
func _sync_activate():
	fire_emitter.start_emitting()

@rpc("authority", "reliable")
func _sync_deactivate():
	fire_emitter.stop_emitting()
