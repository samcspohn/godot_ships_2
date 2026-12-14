class_name TorpedoLauncher
extends Turret

func get_params() -> TorpedoLauncherParams:
	return controller.get_params()

func get_torp() -> TorpedoParams:
	return controller.get_torp_params()

func to_bytes(full: bool) -> PackedByteArray:
	var writer = StreamPeerBuffer.new()
	writer.put_float(rotation.y)

	if full:
		writer.put_u8(1 if can_fire else 0)
		writer.put_u8(1 if _valid_target else 0)
		writer.put_float(reload)

	return writer.get_data_array()

func from_bytes(b: PackedByteArray, full: bool) -> void:
	var reader = StreamPeerBuffer.new()
	reader.data_array = b
	var rot_y = reader.get_float()
	if rot_y != rotation.y:
		rotation.y = rot_y
	# rotation.y = reader.get_float()
	if full:
		can_fire = reader.get_u8() == 1
		_valid_target = reader.get_u8() == 1
		reload = reader.get_float()

func _ready() -> void:
	# Set up muzzles
	update_barrels()

	super._ready()

# Function to update barrels based on editor properties
func update_barrels() -> void:
	# Clear existing muzzles array
	muzzles.clear()

	# Set up muzzles from existing barrels
	for t in get_child(0).get_children():
		# if t.name.contains("Tube"):
		muzzles.append(t)

	muzzles.sort_custom(func(a, b):
		return a.position.x < b.position.x
	)

# @rpc("any_peer", "call_remote")
# func _set_reload(r):
# 	reload = r

func _physics_process(delta: float) -> void:
	if _Utils.authority():
		if !disabled && reload < 1.0:
			reload = min(reload + delta / get_params().reload_time, 1.0)

# Implement on server
func _aim(aim_point: Vector3, delta: float, return_to_base: bool = false) -> float:
	if disabled:
		return INF

	var desired_local_angle = super._aim(aim_point, delta, return_to_base)

	if abs(desired_local_angle) < 0.01 and _valid_target:
		can_fire = true
	else:
		can_fire = false
	return desired_local_angle

@rpc("any_peer", "call_remote")
func fire() -> void:
	if _Utils.authority():
		if !disabled and reload >= 1.0 and can_fire:
			# Fire torpedo
			reload = 0.0
			can_fire = false
			var offset:Vector3 = -muzzles[0].global_basis.x * 0.012 * (float(muzzles.size() -1) / 2.0)
			var salvo := TorpStats.open(_ship, self, muzzles.size(), get_torp().speed * TorpedoManager.TORPEDO_SPEED_MULTIPLIER, get_params()._range)
			for m in muzzles:
				#var dispersion_point = dispersion_calculator.calculate_dispersion_point(_aim_point, self.global_position)
				#var aim = ProjectilePhysicsWithDrag.calculate_launch_vector(m.global_position, dispersion_point, my_params.shell.speed, my_params.shell.drag)
				#if aim[0] != null:
				var t = ProjectileManager.get_current_time()
				var velocity = -m.global_basis.z + offset
				var _id = (TorpedoManager as _TorpedoManager).fireTorpedo(velocity, m.global_position, get_torp(), t, _ship, get_params()._range, self)
				TorpedoManager.torpedos[_id].salvo = salvo
				var bc := _ship.get_node_or_null("Modules/BotController")
				if bc != null and bc.behavior != null and bc.behavior.torpedo_target_position.is_finite():
					TorpedoManager.torpedos[_id].aim_d = m.global_position.distance_to(bc.behavior.torpedo_target_position)
				elif _aim_point.is_finite():
					TorpedoManager.torpedos[_id].aim_d = Vector2(m.global_position.x, m.global_position.z).distance_to(Vector2(_aim_point.x, _aim_point.z))
				(TorpedoManager as _TorpedoManager).notify_fired(_id, m.global_position, velocity, t, get_torp(), _ship, false)
				offset += muzzles[0].global_basis.x * 0.012
			_ship.stats.torpedoes_fired += muzzles.size()
			if SkillStance.duel_trace.has(_ship.ship_name):
				var bc := _ship.get_node_or_null("Modules/BotController")
				var aim: Vector3 = bc.behavior.torpedo_target_position if bc != null and bc.behavior != null else Vector3.INF
				print("TORP ", JSON.stringify({"t": SimClock.now(), "pos": [muzzles[0].global_position.x, muzzles[0].global_position.z],
					"dirs": muzzles.map(func(m): return [-m.global_basis.z.x, -m.global_basis.z.z]),
					"spread": muzzles[0].global_basis.x.x * 0.012, "speed": get_torp().speed * TorpedoManager.TORPEDO_SPEED_MULTIPLIER,
					"aim": [aim.x, aim.z], "lead_target": [_aim_point.x, _aim_point.z]}))
			reload = 0
