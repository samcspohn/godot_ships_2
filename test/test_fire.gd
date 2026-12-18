extends Node

var _failures: int = 0

func _check(label: String, ok: bool) -> void:
	print(("  PASS  " if ok else "  FAIL  ") + label)
	if not ok:
		_failures += 1

func _approx(a: float, b: float) -> bool:
	return abs(a - b) < 0.0001

func _ready() -> void:
	var tree := get_tree()
	await tree.process_frame
	_test_ship_scenes()
	_test_cdf()
	_test_fire_pity_and_decay()
	_test_flood_pity_and_decay()
	_test_dcp_resistance()
	print("\n%d failure(s)" % _failures)
	tree.quit(1 if _failures > 0 else 0)

func _test_ship_scenes() -> void:
	print("\n[scenes] Fire/Flood ResistanceParams + HE fire_chance + torpedo flood_chance")
	var ships := [
		"Bismarck3", "DesMoines", "GrafZeppelin", "H42", "H44", "H45",
		"MLK-16-130", "MLK-24-130", "Montana", "Montana_t11",
		"SP1", "SP1_t11", "Shimakaze", "Yamato"
	]
	for sname in ships:
		var ps: PackedScene = load("res://assets/Ships/%s.tscn" % sname)
		var inst := ps.instantiate()
		var fm: FireManager = inst.get_node("Modules/FireManager")
		var flm: FloodManager = inst.get_node("Modules/FloodManager")
		var ok_fire := fm.rparams is ResistanceParams and fm.rparams.resistance > 0.0 and fm.rparams.resistance < 1.0
		var ok_flood := flm.rparams is ResistanceParams and flm.rparams.resistance > 0.0 and flm.rparams.resistance < 1.0
		_check("%s fire_res=%.4f flood_res=%.4f" % [sname, fm.rparams.resistance, flm.rparams.resistance], ok_fire and ok_flood)
		var ac = inst.get_node("Modules/ArtilleryController")
		if ac.params != null:
			for sh: ShellParams in [ac.params.shell1, ac.params.shell2]:
				if sh != null and sh.type == ShellParams.ShellType.HE:
					_check("%s main HE fire_chance=%.3f in (0,1]" % [sname, sh.fire_chance], sh.fire_chance > 0.0 and sh.fire_chance <= 1.0)
		var tc = inst.get_node_or_null("Modules/TorpedoController")
		if tc != null and tc.params != null and tc.params.torpedo_params != null:
			var fc: float = tc.params.torpedo_params.flood_chance
			_check("%s torp flood_chance=%.2f in (0,5]" % [sname, fc], fc > 0.0 and fc <= 5.0)
		inst.free()

func _test_cdf() -> void:
	print("\n[cdf] curve boundaries and shape")
	_check("CDF(0.0) == 0", ResistanceParams.pity_cdf(0.0) == 0.0)
	_check("CDF(0.33) == 0", ResistanceParams.pity_cdf(0.33) == 0.0)
	_check("CDF(0.50) unlikely (%.4f < 0.05)" % ResistanceParams.pity_cdf(0.50), ResistanceParams.pity_cdf(0.50) > 0.0 and ResistanceParams.pity_cdf(0.50) < 0.05)
	_check("CDF(1.00) very likely (%.4f > 0.80)" % ResistanceParams.pity_cdf(1.00), ResistanceParams.pity_cdf(1.00) > 0.80 and ResistanceParams.pity_cdf(1.00) < 1.0)
	_check("Flood CDF(0.50) == 0", ResistanceParams.pity_cdf(0.50, FloodManager.PITY_MIN, FloodManager.PITY_MAX) == 0.0)
	_check("Flood CDF(1.50) > 0.80 (%.4f)" % ResistanceParams.pity_cdf(1.50, FloodManager.PITY_MIN, FloodManager.PITY_MAX), ResistanceParams.pity_cdf(1.50, FloodManager.PITY_MIN, FloodManager.PITY_MAX) > 0.80)
	_check("Flood CDF(2.00) == 1", ResistanceParams.pity_cdf(2.00, FloodManager.PITY_MIN, FloodManager.PITY_MAX) == 1.0)
	_check("CDF(1.33) == 1", ResistanceParams.pity_cdf(1.33) == 1.0)

func _test_fire_pity_and_decay() -> void:
	print("\n[fire] resistance scaling, shooter isolation, burning ignore, decay, DCP")
	var target := Ship.new()
	var shooter_a := Ship.new()
	var shooter_b := Ship.new()
	var StatsScript := load("res://src/stats/stats.gd")
	shooter_a.stats = StatsScript.new()
	shooter_b.stats = StatsScript.new()

	var fm := FireManager.new()
	var rp := ResistanceParams.new()
	rp.resistance = 0.5
	rp.buildup_reduction_rate = 0.02
	fm.rparams = rp.instantiate(target) as ResistanceParams

	var fire := Fire.new()
	fire.manager = fm
	fire.fire_emitter = ParticleEmitter.new()
	fm.fires.append(fire)

	_check("0.30 eff does not light", not fm.apply_hit(fire, 0.60, shooter_a))
	_check("shooter_a pity == 0.30", _approx(fm.get_shooter_pity(shooter_a), 0.30))

	(fm.rparams.dynamic_mod as ResistanceParams).resistance = 0.2
	_check("shooter_b 0.25 @ 0.2 res == 0.20 pity, does not steal", not fm.apply_hit(fire, 0.25, shooter_b))
	_check("shooter_b pity == 0.20", _approx(fm.get_shooter_pity(shooter_b), 0.20))
	_check("shooter_a pity unchanged at 0.30", _approx(fm.get_shooter_pity(shooter_a), 0.30))

	fire.lifetime = 1.0
	_check("hit on burning fire ignored", not fm.apply_hit(fire, 1.0, shooter_a) and _approx(fm.get_shooter_pity(shooter_a), 0.30))
	fire.lifetime = 0.0

	(fm.rparams.dynamic_mod as ResistanceParams).resistance = 1.0
	_check("1.0 resistance blocks hit", not fm.apply_hit(fire, 1.0, shooter_a) and _approx(fm.get_shooter_pity(shooter_a), 0.30))

	(fm.rparams.dynamic_mod as ResistanceParams).resistance = 0.0
	_check("pity >= 1.33 guarantees light", fm.apply_hit(fire, 1.05, shooter_a))
	_check("shooter_a pity reset to 0 after lighting", _approx(fm.get_shooter_pity(shooter_a), 0.0))
	_check("shooter_b pity still 0.20", _approx(fm.get_shooter_pity(shooter_b), 0.20))
	_check("fire lit (lifetime == 1.0)", _approx(fire.lifetime, 1.0))

	fire.lifetime = 0.0
	(fm.rparams.dynamic_mod as ResistanceParams).resistance = 0.5
	fm.apply_hit(fire, 0.10, shooter_a)
	for i in 4:
		fm._step_pity_decay(1.0)
	_check("fire no decay while blocked", _approx(fm.get_shooter_pity(shooter_a), 0.05))
	fm._step_pity_decay(1.0)
	fm._step_pity_decay(1.0)
	_check("fire decays after block clears (0.01)", _approx(fm.get_shooter_pity(shooter_a), 0.01))

	fm.apply_hit(fire, 0.60, shooter_a)
	(fm.rparams.dynamic_mod as ResistanceParams).reduction_block_rate = 0.0
	(fm.rparams.dynamic_mod as ResistanceParams).buildup_reduction_rate *= 10.0
	fm._step_pity_decay(1.0)
	_check("fire DCP decays 10x (0.11)", _approx(fm.get_shooter_pity(shooter_a), 0.11))

	fire.fire_emitter.free()
	fire.free()
	fm.free()
	shooter_a.stats.free()
	shooter_b.stats.free()
	shooter_a.free()
	shooter_b.free()
	target.free()

func _test_flood_pity_and_decay() -> void:
	print("\n[flood] resistance scaling, shooter isolation, active ignore, decay, DCP")
	var target := Ship.new()
	var shooter_a := Ship.new()
	var shooter_b := Ship.new()
	var StatsScript := load("res://src/stats/stats.gd")
	shooter_a.stats = StatsScript.new()
	shooter_b.stats = StatsScript.new()

	var flm := FloodManager.new()
	var rp := ResistanceParams.new()
	rp.resistance = 0.5
	rp.buildup_reduction_rate = 0.02
	flm.rparams = rp.instantiate(target) as ResistanceParams

	var flood := Flood.new()
	flood.manager = flm
	flood.flood_emitter = ParticleEmitter.new()
	flm.floods.append(flood)

	_check("torp 1.00 @ 0.5 res -> 0.50 pity, no flood", not flm.apply_hit(flood, 1.00, shooter_a))
	_check("flood shooter_a pity == 0.50", _approx(flm.get_shooter_pity(shooter_a), 0.50))

	_check("flood shooter_b 1.00 does not steal shooter_a", not flm.apply_hit(flood, 1.00, shooter_b))
	_check("flood shooter_b pity == 0.50", _approx(flm.get_shooter_pity(shooter_b), 0.50))

	flood.lifetime = 1.0
	_check("hit on active flood ignored", not flm.apply_hit(flood, 3.0, shooter_a) and _approx(flm.get_shooter_pity(shooter_a), 0.50))
	flood.lifetime = 0.0

	_check("torp 3.00 @ 0.5 res (+1.50 -> 2.00) guarantees flood", flm.apply_hit(flood, 3.00, shooter_a))
	_check("flood shooter_a pity reset to 0", _approx(flm.get_shooter_pity(shooter_a), 0.0))
	_check("flood shooter_b pity still 0.50", _approx(flm.get_shooter_pity(shooter_b), 0.50))
	_check("flood active (lifetime == 1.0)", _approx(flood.lifetime, 1.0))

	flood.lifetime = 0.0
	flm.apply_hit(flood, 0.25, shooter_a)
	for i in 4:
		flm._step_pity_decay(1.0)
	_check("flood no decay while blocked (4s < 5s)", _approx(flm.get_shooter_pity(shooter_a), 0.125))
	flm._step_pity_decay(1.0)
	flm._step_pity_decay(1.0)
	_check("flood decays after block clears (0.085)", _approx(flm.get_shooter_pity(shooter_a), 0.085))

	(flm.rparams.dynamic_mod as ResistanceParams).reduction_block_rate = 0.0
	(flm.rparams.dynamic_mod as ResistanceParams).buildup_reduction_rate *= 10.0
	flm._step_pity_decay(1.0)
	_check("flood DCP clears remaining pity to 0", _approx(flm.get_shooter_pity(shooter_a), 0.0))

	flood.flood_emitter.free()
	flood.free()
	flm.free()
	shooter_a.stats.free()
	shooter_b.stats.free()
	shooter_a.free()
	shooter_b.free()
	target.free()

func _test_dcp_resistance() -> void:
	print("\n[dcp] 65% incoming fire/flood chance reduction")
	var ship := Ship.new()
	var fm := FireManager.new()
	var flm := FloodManager.new()
	var fp := DOTParams.new()
	var flp := DOTParams.new()
	var frp := ResistanceParams.new()
	var flrp := ResistanceParams.new()
	frp.resistance = 0.5
	flrp.resistance = 0.56
	fm.fparams = fp.instantiate(ship) as DOTParams
	fm.rparams = frp.instantiate(ship) as ResistanceParams
	flm.dot_params = flp.instantiate(ship) as DOTParams
	flm.rparams = flrp.instantiate(ship) as ResistanceParams
	ship.fire_manager = fm
	ship.flood_manager = flm

	var cm := ConsumableManager.new()
	var dc := DamageControl.new().instantiate(ship) as DamageControl
	cm.equipped_consumables.append(dc)
	ship.consumable_manager = cm

	dc.apply_effect(ship)
	ship._update_dynamic_mods()
	var eff_fire: float = 1.0 - (fm.rparams.p() as ResistanceParams).resistance
	var eff_flood: float = 1.0 - (flm.rparams.p() as ResistanceParams).resistance
	_check("DCP fire incoming mult 0.50 * 0.35 == 0.175", _approx(eff_fire, 0.175))
	_check("DCP flood incoming mult 0.44 * 0.35 == 0.154", _approx(eff_flood, 0.154))
	dc.remove_effect(ship)

	var dc_mod1 := DamageControlMod1.new()
	dc_mod1.apply(ship)
	var bdct: Skill = load("res://src/Skills/basic_damage_control_training.gd").new()
	bdct.apply(ship)
	var fp_skill: Skill = load("res://src/Skills/fire_prevention.gd").new()
	fp_skill.apply(ship)
	ship._update_static_mods()
	dc.apply_effect(ship)
	ship._update_dynamic_mods()
	var dcp := dc.p() as DamageControl
	_check("DC Mod 1 + BDCT chance_reduction == 0.35 * 0.85 * 0.95", _approx(dcp.chance_reduction, 0.35 * 0.85 * 0.95))
	_check("DC Mod 1 + BDCT damage_reduction == 0.35 * 0.85 * 0.95", _approx(dcp.damage_reduction, 0.35 * 0.85 * 0.95))
	var eff_fire_stacked: float = 1.0 - (fm.rparams.p() as ResistanceParams).resistance
	_check("Fire Prevention + buffed DCP fire mult == 0.50 * 0.35 * 0.85 * 0.95 * 0.90", _approx(eff_fire_stacked, 0.50 * 0.35 * 0.85 * 0.95 * 0.90))

	dc.remove_effect(ship)
	ship._update_dynamic_mods()
	_check("DCP remove leaves Fire Prevention fire mult 0.50 * 0.90 == 0.45", _approx(1.0 - (fm.rparams.p() as ResistanceParams).resistance, 0.45))
	_check("DCP remove restores flood resistance 0.56", _approx((flm.rparams.p() as ResistanceParams).resistance, 0.56))

	cm.free()
	fm.free()
	flm.free()
	ship.free()
