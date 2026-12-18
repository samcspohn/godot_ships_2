extends WeaponController
class_name SecondaryController_

@export var sub_controllers: Array[SecSubController] = []
# var shell_index: int = 1 # default HE
# var _ship: Ship
var target: Ship

# ui elements
# var select_held: bool = false
# var button: Button
# var switch_progress: ProgressBar

# var held_duration: float = 0.0
# var switched_shell: bool = false
# var button_key: int = -1

var target_mod: TargetMod
var manual_target_mod: TargetMod = TargetMod.new()
var target_mods: Dictionary[Ship, TargetMod] = {}
var enabled: bool = true

var aim_point: Variant = null # for manual control
var fire_held: bool = false

var target_offset: Vector3 = Vector3.ZERO
var just_switched_mode: bool = false
# var _found_target: bool = false
# var not_all_returned_to_base: bool
var dispersion_calculator: Dictionary[Ship, DispersionCalculator] = {}
var man_dispersion_calculator: DispersionCalculator = DispersionCalculator.new()
var priority_target_dispersion: DispersionCalculator = DispersionCalculator.new()
var weapons: Array[Turret]:
	get:
		var all_weapons: Array[Turret] = []
		for sc in sub_controllers:
			for g in sc.guns:
				all_weapons.append(g as Turret)
		return all_weapons

var active: bool
var _battery := SecondaryBattery.new()
var _server: GameServer = null

func _build_tooltip_text(_shell_index: int) -> String:
	var shell_label := "AP" if _shell_index == 0 else "HE"
	var lines := [
		"Secondary Battery (%s)" % shell_label,
		"----------------------------------",
	]
	for sc in sub_controllers:
		var gp := sc.get_params() as GunParams
		var sp: ShellParams = gp.shell1 if _shell_index == 0 else gp.shell2
		var sub_controller_gun_count := sc.guns.size()
		lines.append("%d x %.0f mm" % [sub_controller_gun_count, sp.caliber])
		lines.append("  Reload: %.1f s" % gp.reload_time)
		lines.append("  Range: %.1f km" % (gp._range / 1000.0))
		lines.append("  Damage: %d  Velocity: %.0f m/s" % [int(sp.damage), sp.speed])
		if sp.type == ShellParams.ShellType.HE:
			lines.append("  Fire chance: %.1f%%  Overmatch: %d mm" % [sp.fire_chance * 100.0, sp.overmatch])
		else:
			lines.append("  Arming: %d mm  Fuze: %.3f s" % [sp.arming_threshold, sp.fuze_delay])
		lines.append("")
	return "\n".join(PackedStringArray(lines))


func get_aim_ui() -> Dictionary:
	var time_to_target = -1
	var penetration_power = -1
	var terrain_hit = false
	if aim_point == null:
		return {
			"terrain_hit": terrain_hit,
			"penetration_power": penetration_power,
			"time_to_target": time_to_target
		}
	var ship_position = _ship.global_position + Vector3(0.0, _ship.movement_controller.ship_draft * 0.5, 0.0)
	var _aim_point = aim_point as Vector3

	var max_range = -1
	for sec in sub_controllers:
		var gun_params: GunParams = sec.get_params()
		if gun_params._range > max_range:
			max_range = gun_params._range

	if Vector2(_aim_point.x, _aim_point.z).distance_to(Vector2(ship_position.x, ship_position.z)) > max_range:
		return {
			"terrain_hit": terrain_hit,
			"penetration_power": penetration_power,
			"time_to_target": time_to_target
		}

	if aim_point != null:
		for sec in sub_controllers:
			var shell_params = sec.get_shell_params()
			var pp = -1
			var th = false
			var tt = -1


			var launch_result = ProjectilePhysicsWithDragV2.calculate_launch_vector(
				ship_position,
				aim_point,
				shell_params
			)
			var launch_vector = launch_result[0]

			if launch_vector:
				tt = launch_result[1] / ProjectileManager.get_shell_time_multiplier()
				var can_shoot: Gun.ShootOver = Gun.sim_can_shoot_over_terrain_static(
					ship_position,
					launch_vector,
					launch_result[1],
					shell_params,
					_ship
					)

				th = not can_shoot.can_shoot_over_terrain
				var shell = sec.get_shell_params()
				if shell.type == ShellParams.ShellType.HE:
					pp = shell.overmatch
				else:
					var velocity_at_impact_vec = ProjectilePhysicsWithDragV2.calculate_velocity_at_time(
						launch_vector,
						launch_result[1],
						shell_params
					)
					var velocity_at_impact = velocity_at_impact_vec.length()
					var raw_pen = NativeArmorInteraction.calculate_de_marre_penetration(
						shell.mass,
						velocity_at_impact,
						shell.caliber)
					# var raw_pen = 1.0

					# Calculate impact angle (angle from vertical)
					var impact_angle = velocity_at_impact_vec.normalized().angle_to(Vector3.UP)

					# Calculate effective penetration against vertical armor
					# Effective penetration = raw penetration * cos(impact_angle)
					pp = raw_pen * sin(impact_angle) * (shell as ShellParams).penetration_modifier

			if pp > penetration_power:
				penetration_power = pp
				time_to_target = tt
				terrain_hit = th

			# return terrain hit, penetration power, time to target
	return {
		"terrain_hit": terrain_hit,
		"penetration_power": penetration_power,
		"time_to_target": time_to_target
	}

func get_max_range() -> float:
	var max_range = 0.0
	for sc in sub_controllers:
		var p = sc.get_params() as GunParams
		if p._range > max_range:
			max_range = p._range
	return max_range

func get_params() -> GunParams:
	var min_reload = INF
	var selected_params: GunParams = null
	for sc in sub_controllers:
		var p = sc.params.p() as GunParams
		if p.reload_time < min_reload:
			min_reload = p.reload_time
			selected_params = p
	return selected_params

func get_shell_params() -> ShellParams:
	var params = get_params()
	return params.shell1 if next_index() == 0 else params.shell2

func ammo_guns() -> Array:
	var out := []
	for sc in sub_controllers:
		out.append_array(sc.guns)
	return out

func _ready() -> void:
	if sub_controllers.size() > 0:
		button_names = ["APs", "HEs"]
		tool_tips = [
		 	Callable(_build_tooltip_text).bind(0),
			Callable(_build_tooltip_text).bind(1)
		]

	_ship = get_parent().get_parent() as Ship
	target_mod = TargetMod.new()
	target_mod = target_mod.instantiate(_ship) as TargetMod

	manual_target_mod.grouping = 1.3
	manual_target_mod.h_spread = 0.6
	manual_target_mod.v_spread = 0.6
	manual_target_mod = manual_target_mod.instantiate(_ship) as TargetMod

	for sc in sub_controllers:
		sc.init(_ship)
		sc.controller = self
	_battery.setup(self, _ship, sub_controllers)
	if _Utils.authority():
		set_physics_process(true)
		set_process(false)
	else:
		set_physics_process(false)
		set_process(true)

func to_dict() -> Dictionary:
	var sub_list = []
	for sc in sub_controllers:
		sub_list.append(sc.to_dict())
	return {
		"sc": sub_list,
	}
func from_dict(d: Dictionary) -> void:
	var sub_list = d.get("sc", [])
	for i in range(sub_list.size()):
		if i < sub_controllers.size() and sub_list[i]:
			sub_controllers[i].from_dict(sub_list[i])

func set_aim_input(target_point: Variant):
	aim_point = target_point
	if aim_point == null and target_point != null:
		just_switched_mode = true
	if target_point == null:
		just_switched_mode = true
	aim_point = target_point

@rpc("any_peer", "reliable", "call_remote")
func fire_all():
	for g in _battery.manual_guns():
		if g.reload >= 1 and g.can_fire:
			_fire_manual(g)

@rpc("any_peer", "reliable", "call_remote")
func fire_next_ready():
	if fires_full_salvo():
		fire_all()
		return
	for g in _battery.manual_guns():
		if g.reload >= 1 and g.can_fire:
			_fire_manual(g)
			return

@rpc("any_peer", "call_remote", "reliable")
func set_fire_held(held: bool) -> void:
	fire_held = held

## Whether any secondary has an auto target.
func shooting() -> bool:
	return _battery.shooting()

func _physics_process(delta: float) -> void:
	if !(_Utils.authority()):
		return
	if _server == null:
		_server = get_tree().root.get_node_or_null("Server")
		if _server == null:
			return
	if not _ship.team:
		return
	var enemies = _server.get_valid_targets(_ship.team.team_id) if enabled and Engine.get_physics_frames() % 5 == _ship.id % 5 else null
	active = _battery.tick(delta, enabled, target, target_offset, aim_point, fire_held, just_switched_mode, enemies,
		ProjectileManager.get_shell_time_multiplier())
	just_switched_mode = false

func _fire_auto(g: Gun, e: Ship) -> void:
	if e == target:
		g.dispersion_calculator = priority_target_dispersion
		g.fire(target_mod.dynamic_mod)
		return
	if !dispersion_calculator.has(e):
		dispersion_calculator[e] = DispersionCalculator.new()
	g.dispersion_calculator = dispersion_calculator[e]
	g.fire()

func _fire_manual(g: Gun) -> void:
	g.dispersion_calculator = man_dispersion_calculator
	g.fire(manual_target_mod)

# @rpc("authority", "reliable", "call_remote")
# func select_shell_c(new_type: int):
# 	if shell_index == new_type:
# 		return
# 	shell_index = new_type

# @rpc("any_peer", "reliable", "call_remote")
# func select_shell(new_type: int) -> void:

# 	if shell_index == new_type:
# 		return
# 	shell_index = new_type
# 	select_shell_c.rpc_id(multiplayer.get_remote_sender_id(), new_type)
# 	# for sc in sub_controllers:
# 	# 	#sc.shell_index = shell_index
# 	# 	for g in sc.guns:
# 	# 		g.reload = 0.0
