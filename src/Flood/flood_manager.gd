extends Node3D
class_name FloodManager

const PITY_MIN: float = 0.5
const PITY_MAX: float = 2.0

@export var dot_params: DOTParams
@export var rparams: ResistanceParams
var floods: Array[Flood] = []
var _ship: Ship
var _shooter_pity: Dictionary = {}
var _sec_clock: float = 0.0

func get_active_floods() -> int:
	var count = 0
	for f in floods:
		if f.lifetime > 0:
			count += 1
	return count

func get_shooter_pity(shooter: Ship) -> float:
	var entry: Dictionary = _shooter_pity.get(shooter.get_instance_id(), {})
	return entry.get("pity", 0.0)

func apply_hit(flood: Flood, torp_flood_chance: float, shooter: Ship) -> bool:
	if flood.lifetime > 0.0 or torp_flood_chance <= 0.0:
		return false
	var rp := rparams.p() as ResistanceParams
	var eff: float = torp_flood_chance * (1.0 - clampf(rp.resistance, 0.0, 1.0))
	if eff <= 0.0:
		return false
	var sid := shooter.get_instance_id()
	var entry: Dictionary = _shooter_pity.get(sid, {"pity": 0.0, "block_time": 0.0})
	var old_pity: float = entry["pity"]
	var new_pity: float = old_pity + eff
	var flooded := false
	if new_pity >= PITY_MAX:
		flooded = true
	elif new_pity > PITY_MIN:
		var f_old := ResistanceParams.pity_cdf(old_pity, PITY_MIN, PITY_MAX)
		var f_new := ResistanceParams.pity_cdf(new_pity, PITY_MIN, PITY_MAX)
		var step_prob := (f_new - f_old) / (1.0 - f_old)
		flooded = randf() < step_prob
	if flooded:
		_shooter_pity.erase(sid)
		flood.ignite(shooter)
		return true
	entry["pity"] = new_pity
	entry["block_time"] = maxf(entry["block_time"], torp_flood_chance * 20.0)
	_shooter_pity[sid] = entry
	return false

func _ready() -> void:
	set_physics_process(false)
	await get_parent().get_parent().ready
	dot_params = dot_params.instantiate(_ship) as DOTParams
	rparams = rparams.instantiate(_ship) as ResistanceParams
	floods.clear()
	for f: Flood in get_children():
		f.manager = self
		floods.append(f)
	floods.sort_custom(func(a: Flood, b: Flood) -> bool:
		return a.position.z < b.position.z
	)
	set_physics_process(_Utils.authority())

func _physics_process(delta: float) -> void:
	if _Utils.authority():
		_step_pity_decay(delta)

func _step_pity_decay(delta: float) -> void:
	_sec_clock += delta
	var sec_tic := _sec_clock >= 1.0
	if sec_tic:
		_sec_clock -= 1.0
	if _shooter_pity.is_empty():
		return
	var rp := rparams.p() as ResistanceParams
	for sid in _shooter_pity.keys():
		var entry: Dictionary = _shooter_pity[sid]
		var bt: float = entry["block_time"]
		var pity: float = entry["pity"]
		if rp.reduction_block_rate <= 0.0:
			bt = 0.0
		elif bt > 0.0:
			bt = maxf(bt - delta / rp.reduction_block_rate, 0.0)
		if sec_tic and bt <= 0.0:
			pity = maxf(pity - rp.buildup_reduction_rate, 0.0)
		if pity <= 0.0 and bt <= 0.0:
			_shooter_pity.erase(sid)
		else:
			entry["pity"] = pity
			entry["block_time"] = bt
