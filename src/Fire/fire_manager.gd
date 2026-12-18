extends Node3D
class_name FireManager

@export var fparams: DOTParams
@export var rparams: ResistanceParams
var fires: Array[Fire] = []
var _ship: Ship
var _shooter_pity: Dictionary = {}
var _sec_clock: float = 0.0

func get_active_fires() -> int:
	var count = 0
	for fire in fires:
		if fire.lifetime > 0:
			count += 1
	return count

func get_shooter_pity(shooter: Ship) -> float:
	var entry: Dictionary = _shooter_pity.get(shooter.get_instance_id(), {})
	return entry.get("pity", 0.0)

func apply_hit(fire: Fire, shell_fire_chance: float, shooter: Ship) -> bool:
	if fire.lifetime > 0.0 or shell_fire_chance <= 0.0:
		return false
	var rp := rparams.p() as ResistanceParams
	var eff: float = shell_fire_chance * (1.0 - clampf(rp.resistance, 0.0, 1.0))
	if eff <= 0.0:
		return false
	var sid := shooter.get_instance_id()
	var entry: Dictionary = _shooter_pity.get(sid, {"pity": 0.0, "block_time": 0.0})
	var old_pity: float = entry["pity"]
	var new_pity: float = old_pity + eff
	var lit := false
	if new_pity >= ResistanceParams.PITY_MAX:
		lit = true
	elif new_pity > ResistanceParams.PITY_MIN:
		var f_old := ResistanceParams.pity_cdf(old_pity)
		var f_new := ResistanceParams.pity_cdf(new_pity)
		var step_prob := (f_new - f_old) / (1.0 - f_old)
		lit = randf() < step_prob
	if lit:
		_shooter_pity.erase(sid)
		fire.ignite(shooter)
		return true
	entry["pity"] = new_pity
	entry["block_time"] = maxf(entry["block_time"], shell_fire_chance * 50.0)
	_shooter_pity[sid] = entry
	return false

func _ready() -> void:
	set_physics_process(false)
	await get_parent().get_parent().ready
	fparams = fparams.instantiate(_ship) as DOTParams
	rparams = rparams.instantiate(_ship) as ResistanceParams
	fires.clear()
	for f: Fire in get_children():
		f.manager = self
		fires.append(f)
	fires.sort_custom(func(a: Fire, b: Fire) -> bool:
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
