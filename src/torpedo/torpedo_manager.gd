extends Node
class_name _TorpedoManager
var nextId: int = 0;
var torpedos: Array[TorpedoData] = [];
var ids_reuse: Array[int] = []
var bulletId: int = 0
#var shell_resource_path = "res://Shells/"
# @onready var particles: GPUParticles3D
@onready var multi_mesh: MultiMeshInstance3D
var ray_query = PhysicsRayQueryParameters3D.new()
var _pd_shape_query := PhysicsShapeQueryParameters3D.new()
const TORPEDO_SPEED_MULTIPLIER = 4.0
var transforms = PackedFloat32Array()
var camera: Camera3D = null



# Torpedo indicators UI
var _torpedo_indicators: Control = null

var server: GameServer = null

class TorpedoData:
	var position: Vector3
	var start_position: Vector3
	var direction: Vector3
	var _range: float
	var t: float
	var params: TorpedoParams
	var owner: Ship
	var visible_to_enemy: bool = false
	var launcher: TorpedoLauncher
	var armed: bool = false
	var ships_passed: Array[Ship] = []
	## How far the firing bot's intercept lay at launch; INF unknown.
	var aim_d: float = INF
	var salvo: int = -1

	func initialize(pos: Vector3, dir: Vector3, _params: TorpedoParams, _t: float, _owner: Ship, __range: float, tl: TorpedoLauncher, _armed: bool = false) -> void:
		self.position = pos
		self.start_position = pos
		self.direction = dir.normalized()
		self.t = _t
		self.params = _params
		self.owner = _owner
		self._range = __range
		self.launcher = tl
		self.armed = _armed
		self.ships_passed = []


func _ready():
	# Auto-register all bullet resources in the directory
	#register_all_bullet_resources()
	#particles = $GPUParticles3D
	multi_mesh = $MultiMeshInstance3D
	if OS.get_cmdline_args().find("--server") != -1:
		print("running server")
		set_process(false)
		ray_query.collide_with_areas = true
		ray_query.collide_with_bodies = true
		ray_query.collision_mask = 1 | (1 << 1)

		# Pre-allocate the proximity shape used to detect enemy ships for
		# potential-damage accounting.  500 m sphere, OBB broadphase layer.
		var pd_sphere := SphereShape3D.new()
		pd_sphere.radius = 500.0
		_pd_shape_query.shape = pd_sphere
		_pd_shape_query.collision_mask = PrecisionPhysicsWorld.OBB_COLLISION_LAYER
		_pd_shape_query.collide_with_bodies = true
		_pd_shape_query.collide_with_areas = false

		(func():
			# Wait for server node to be ready
			while get_tree().root.get_node_or_null("/root/Server") == null:
				await get_tree().process_frame
			server = get_tree().root.get_node("/root/Server") as GameServer
		).call_deferred()
	else:
		set_physics_process(false)
		transforms.resize(12)
		torpedos.resize(1)
		# Initialize torpedo indicators overlay
		_setup_torpedo_indicators()

func clear_all():
	"""Clear all torpedoes and reset state for server scene reload."""
	for idx in torpedos.size():
		var p = torpedos[idx]
		if p == null:
			continue
		if is_instance_valid(WaveManager):
			WaveManager.end_trail(p)
		# Zero out the multi-mesh transform so it stops rendering
		_clear_torpedo_transform(idx)
	torpedos.clear()
	torpedos.resize(1)
	ids_reuse.clear()
	nextId = 0
	bulletId = 0
	server = null
	# Reset multi-mesh transforms array
	transforms = PackedFloat32Array()
	if not OS.get_cmdline_args().has("--server"):
		transforms.resize(12)
	print("TorpedoManager: cleared all torpedoes and visuals")

func reacquire_server():
	"""Re-fetch the server reference after a scene reload."""
	(func():
		while get_tree().root.get_node_or_null("/root/Server") == null:
			await get_tree().process_frame
		server = get_tree().root.get_node("/root/Server") as GameServer
		print("TorpedoManager: reacquired server reference")
	).call_deferred()


# Returns the next power of 2 that is >= value
func next_pow_of_2(value: int) -> int:
	if value <= 0:
		return 1

	# Bit manipulation to find next power of 2
	var result = value
	result -= 1
	result |= result >> 1
	result |= result >> 2
	result |= result >> 4
	result |= result >> 8
	result |= result >> 16
	result += 1
	return result

func transform_to_packed_float32array(transform: Transform3D) -> PackedFloat32Array:
	# Create a PackedFloat32Array with 12 elements (3x4 matrix)
	var array = PackedFloat32Array()
	array.resize(12)

	# Extract basis (3x3 rotation matrix)
	array[0] = transform.basis.x.x
	array[1] = transform.basis.x.y
	array[2] = transform.basis.x.z
	array[3] = transform.basis.y.x
	array[4] = transform.basis.y.y
	array[5] = transform.basis.y.z
	array[6] = transform.basis.z.x
	array[7] = transform.basis.z.y
	array[8] = transform.basis.z.z

	# Extract origin (translation)
	array[9] = transform.origin.x
	array[10] = transform.origin.y
	array[11] = transform.origin.z

	return array

func update_transform_pos(idx, pos):
	# Basis (3x3 rotation/scale matrix)
	var offset = idx * 12
	transforms[offset + 3] = pos.x
	transforms[offset + 7] = pos.y
	transforms[offset + 11] = pos.z

func update_transform_scale(idx, scale: float):
	# Calculate offset in the transforms array for this instance
	var offset = idx * 12

	# Get current x-basis direction and normalize it
	var x_basis = Vector3(transforms[offset + 0], transforms[offset + 1], transforms[offset + 2])
	if x_basis.length_squared() > 0.0001:  # Avoid normalizing zero vectors
		x_basis = x_basis.normalized() * scale
	else:
		x_basis = Vector3(scale, 0, 0)  # Default x-axis if current basis is effectively zero

	# Get current y-basis direction and normalize it
	var y_basis = Vector3(transforms[offset + 4], transforms[offset + 5], transforms[offset + 6])
	if y_basis.length_squared() > 0.0001:
		y_basis = y_basis.normalized() * scale
	else:
		y_basis = Vector3(0, scale, 0)  # Default y-axis if current basis is effectively zero

	# Store the new scaled basis vectors
	transforms[offset + 0] = x_basis.x
	transforms[offset + 1] = x_basis.y
	transforms[offset + 2] = x_basis.z

	transforms[offset + 4] = y_basis.x
	transforms[offset + 5] = y_basis.y
	transforms[offset + 6] = y_basis.z

	# We don't modify z-basis as per billboard requirements

func _setup_torpedo_indicators() -> void:
	var canvas_layer = CanvasLayer.new()
	canvas_layer.name = "TorpedoIndicatorLayer"
	canvas_layer.layer = 100
	# Prevent any ship-death processing-disable from cascading here.
	canvas_layer.process_mode = Node.PROCESS_MODE_ALWAYS
	add_child(canvas_layer)

	var indicators = preload("res://src/torpedo/torpedo_indicators.gd").new()
	indicators.name = "TorpedoIndicators"
	indicators.torpedo_manager = self
	# Always process so _time_elapsed and self-driven queue_redraw() keep running.
	indicators.process_mode = Node.PROCESS_MODE_ALWAYS
	canvas_layer.add_child(indicators)
	_torpedo_indicators = indicators

func _process(_delta: float) -> void:
	var current_time = ProjectileManager.get_current_time()

	if camera == null:
		return
	# var distance_factor = 0.0003 * deg_to_rad(camera.fov) # How much to compensate for distance
	var id = 0

	for p in self.torpedos:
		if p == null:
			id += 1
			continue

		var t = (current_time - p.t) * TORPEDO_SPEED_MULTIPLIER
		#p.position = ProjectilePhysicsWithDrag.calculate_position_at_time(p.start_position, p.launch_velocity, t, p.params.drag)
		#var prev_pos = p.position
		p.position = p.direction * p.params.speed * t + p.start_position
		p.position.y = max(p.position.y - t * 10, -2.0)
		update_transform_pos(id, p.position)

		# # Client-side arming check (mirrors server _physics_process logic)
		# if not p.armed:
		# 	if p.start_position.distance_to(p.position) > p.params.arming_distance:
		# 		p.armed = true

		## Calculate distance-based scale to counter perspective shrinking
		#var distance = camera.global_position.distance_to(p.position)
		#var base_scale = p.params.size # Normal scale at close range
		#var max_scale_factor = INF # Cap the maximum scale increase
		#var scale_factor = min(base_scale * (1 + distance * distance_factor), max_scale_factor)
		#update_transform_scale(id, scale_factor)

		if is_instance_valid(WaveManager):
			WaveManager.trail_point(p, p.position)

		id += 1
		#var offset = p.position - p.trail_pos
		#if (p.position - p.start_position).length_squared() < 80:
			#continue
		#var offset_length = offset.length()
		# const step_size = 20
		#var vel = offset.normalized()
		#offset = vel * step_size

		# var trans = Transform3D.IDENTITY.translated(p.position)
		#while :
		# particles.emit_particle(trans, (p.position - prev_pos).normalized() , Color.WHITE,Color.WHITE, 5)
		#trans = trans.translated(p.position)
		#p.trail_pos += offset
		#offset_length -= step_size

	self.multi_mesh.multimesh.instance_count = int(transforms.size() / 12.0)
	self.multi_mesh.multimesh.visible_instance_count = self.multi_mesh.multimesh.instance_count
	self.multi_mesh.multimesh.buffer = transforms

	# Update torpedo indicators
	if _torpedo_indicators:
		_torpedo_indicators.queue_redraw()


func _physics_process(_delta: float) -> void:
	var current_time = ProjectileManager.get_current_time()
	var space_state = get_tree().root.get_world_3d().direct_space_state
	var id = 0
	var collision: Dictionary = {}
	if server == null:
		return
	for p in self.torpedos:
		if p == null:
			id += 1
			continue
		var t = (current_time - p.t) * TORPEDO_SPEED_MULTIPLIER
		ray_query.from = p.position - p.direction.normalized() * 2.0
		#p.position = ProjectilePhysicsWithDrag.calculate_position_at_time(p.start_position, p.launch_velocity, t, p.params.drag)
		p.position = p.direction * p.params.speed * t + p.start_position
		p.position.y = max(p.position.y - t * 10, -2.0)
		if !p.armed:
			if p.start_position.distance_to(p.position) > p.params.arming_distance:
				p.armed = true
				notify_armed(id)

		if !p.visible_to_enemy:
			if server != null:
				var enemy_ships = server.get_team_ships(0 if p.owner.team.team_id == 1 else 1)
				for ship in enemy_ships:
					var cp := ship.concealment.params.p() as ConcealmentParams
					var eff_range: float = max(p.params.detection_range * cp.torpedo_detection_multiplier, cp.torpedo_detection_range_override)
					if p.position.distance_squared_to(ship.global_position) < eff_range * eff_range:
						p.visible_to_enemy = true
						for player in server._get_team_ships(0 if p.owner.team.team_id == 1 else 1):
							if not player.team.is_bot:
								fireTorpedoClient.rpc_id(player.peer_id, p.position, p.direction, current_time, id, p.params.speed, p.params.damage, p.owner.get_path(), p.armed)
						notify_detected(id)
						if p.armed:
							notify_armed(id) # Update indicators for enemy teams
						break

		if p.salvo >= 0:
			TorpStats.track(p.salvo, p.position, p.visible_to_enemy)
		if p.position.distance_to(p.start_position) > p._range:
			# Out of range
			if p.salvo >= 0:
				TorpStats.close(p.salvo, "expire")
			self.destroyTorpedo(id, p.position)
			id += 1
			continue

		ray_query.to = p.position

		# Proximity check: find enemy ships within 500 m using the OBB broadphase.
		_pd_shape_query.transform = Transform3D(Basis.IDENTITY, p.position)
		var pd_results: Array = space_state.intersect_shape(_pd_shape_query)
		for result in pd_results:
			var hit_ship: Ship = PrecisionPhysicsWorld.get_ship_from_obb(result.get("collider"))
			if hit_ship == null or p.ships_passed.has(hit_ship) or !hit_ship.is_alive():
				continue
			if hit_ship.team == null or p.owner.team == null:
				continue
			if hit_ship.team.team_id == p.owner.team.team_id:
				continue
			hit_ship.stats.add_potential(p.params.damage, p.owner)
			p.ships_passed.append(hit_ship)

		# Perform the raycast
		collision = space_state.intersect_ray(ray_query)

		if not collision.is_empty():
			#global_position = collision.position
			var ship = null
			var armor_part = null
			if collision.has("collider"):
				armor_part = collision.collider
				if armor_part is ArmorPart:
					ship = armor_part.ship

			if ship != null:
				if ship == p.owner:
					# Ignore self-hit
					id += 1
					continue
				var hp: HPManager = ship.health_controller
				if hp.is_alive() and ship.team.team_id != p.owner.team.team_id and p.armed:
					var damage = p.params.damage
					var dmg_sunk
					# deal damage to casemate directly
					if armor_part is ArmorPart:

						if armor_part.type == ArmorPart.Type.CASEMATE or armor_part.type == ArmorPart.Type.CITADEL:
							damage *= (1.0 - hp.params.p().torpedo_protection)
							var target_part: ArmorPart = ship.citadel if ship.citadel != null else armor_part
							dmg_sunk = hp.apply_damage(damage, p.params.damage, target_part, true, HPManager.DAMAGE_TYPE.TORPEDO, HPManager.DAMAGE_LEVEL.HEAVY, p.owner, 1.0)
						else:
							dmg_sunk = hp.apply_damage(damage, p.params.damage, armor_part, true, HPManager.DAMAGE_TYPE.TORPEDO, HPManager.DAMAGE_LEVEL.MEDIUM, p.owner, 1.0)

						# 	damage *= (1.0 - hp.params.p().torpedo_protection)
						# 	armor_part = ship.citadel
					# var dmg_sunk = hp.apply_damage(damage, p.params.damage, armor_part, true, 1)

					# Track torpedo damage dealt
					track_torpedo_damage_dealt(p.owner, dmg_sunk[0], collision.position)
					p.owner.stats.damage_ship(ship, dmg_sunk[0])
					ship.stats.torpedo_hits_taken += 1
					ship.stats.torpedo_taken += dmg_sunk[0]
					# Apply flooding damage
					apply_flood_damage(p, ship, collision.position)
					if p.salvo >= 0:
						TorpStats.close(p.salvo, "hit", ship, dmg_sunk[0])
				elif p.salvo >= 0:
					TorpStats.close(p.salvo, "other")
			elif is_instance_valid(p.owner):
				if p.salvo >= 0:
					TorpStats.close(p.salvo, "ground", null, 0.0, collision.position)
				if p.start_position.distance_to(collision.position) < p.aim_d:
					p.owner.stats.torpedoes_grounded += 1
				else:
					p.owner.stats.torpedoes_grounded_late += 1
			self.destroyTorpedo(id, collision.position)
		id += 1


func notify_armed(id: int):
	# --- Replay hook ---
	if _Utils.authority():
		var _rr = get_node_or_null("/root/ReplayRecorder")
		if _rr != null:
			_rr.record_torpedo_armed(id)
	# --------------------
	var torpedo: TorpedoData = self.torpedos[id]
	# Use _get_team_ships (includes dead players) so a player who died still
	# receives the arm notification and sees the indicator on their screen.
	var friendly_ships = server._get_team_ships(torpedo.owner.team.team_id)
	for f in friendly_ships:
		if !f.team.is_bot:
			arm_torp.rpc_id(f.peer_id, id)
	if torpedo.visible_to_enemy:
		var enemy_ships = server._get_team_ships(0 if torpedo.owner.team.team_id == 1 else 1)
		for e in enemy_ships:
			if !e.team.is_bot:
				arm_torp.rpc_id(e.peer_id, id)
	for spectator_id in server.spectators:
		arm_torp.rpc_id(spectator_id, id)

@rpc("call_remote", "reliable", "authority")
func notify_torpedo_detected(id: int):
	if id < 0 or id >= self.torpedos.size():
		return
	var torpedo: TorpedoData = self.torpedos[id]
	if torpedo == null:
		return
	torpedo.visible_to_enemy = true

func notify_detected(id: int):
	# --- Replay hook ---
	if _Utils.authority():
		var _rr = get_node_or_null("/root/ReplayRecorder")
		if _rr != null:
			_rr.record_torpedo_detected(id)
	# --------------------
	var torpedo: TorpedoData = self.torpedos[id]
	var friendly_ships = server._get_team_ships(torpedo.owner.team.team_id)
	for ship in friendly_ships:
		if !ship.team.is_bot:
			notify_torpedo_detected.rpc_id(ship.peer_id, id)
	for spectator_id in server.spectators:
		notify_torpedo_detected.rpc_id(spectator_id, id)




@rpc("call_remote", "reliable", "authority")
func arm_torp(id: int):
	if id < 0 or id >= self.torpedos.size():
		return
	if torpedos[id] != null:
		torpedos[id].armed = true

func update_transform(idx, trans):
	# Fill buffer at correct position
	var offset = idx * 12
	# Basis (3x3 rotation/scale matrix)
	transforms[offset + 0] = trans.basis.x.x
	transforms[offset + 1] = trans.basis.y.x
	transforms[offset + 2] = trans.basis.z.x
	transforms[offset + 3] = trans.origin.x
	transforms[offset + 4] = trans.basis.x.y
	transforms[offset + 5] = trans.basis.y.y
	transforms[offset + 6] = trans.basis.z.y
	transforms[offset + 7] = trans.origin.y
	transforms[offset + 8] = trans.basis.x.z
	transforms[offset + 9] = trans.basis.y.z
	transforms[offset + 10] = trans.basis.z.z
	transforms[offset + 11] = trans.origin.z

# Launcher-agnostic: any launch source (turret launcher, aircraft, etc.) can
# invoke this directly via rpc_id() to spawn the client-side display torpedo,
# without needing its own RPC plumbing.
#
# NOTE: RPC arguments must be network-safe Variant types. `TorpedoParams` is
# frequently a runtime-duplicated (mod-instanced) Resource with no valid
# resource_path, and `Ship` is a Node — neither can be encoded over the wire
# (Godot RPCs refuse Object arguments unless allow_object_decoding is enabled,
# which this project does not do). So we send only the primitive fields the
# client actually needs (speed/damage) plus the owner ship's NodePath, and
# resolve/reconstruct everything locally — the same pattern used elsewhere
# (see PlayerController.set_target_ship) for referencing a Ship across peers.
@rpc("call_remote", "reliable", "authority")
func fireTorpedoClient(pos: Vector3, vel: Vector3, t: float, id: int, speed: float, damage: float, owner_path: NodePath, armed: bool) -> void:
	var torp = TorpedoData.new()
	if id >= transforms.size() / 12:
		var np2 = next_pow_of_2(id + 1)
		transforms.resize(np2 * 12)
		self.torpedos.resize(np2)

	var vel_norm = vel.normalized()
	# Create basis with Y axis aligned to velocity
	# Use a fallback "up" vector when direction is nearly parallel to Vector3.RIGHT
	var basis = Basis()
	basis.y = vel_norm
	var cross_result = basis.y.cross(Vector3.RIGHT)
	# If cross product is too small (direction nearly parallel to RIGHT), use UP instead
	if cross_result.length_squared() < 0.001:
		cross_result = basis.y.cross(Vector3.UP)
	basis.z = cross_result.normalized()
	basis.x = basis.y.cross(basis.z).normalized()

	var trans = Transform3D(basis, pos)
	update_transform(id, trans)

	var params := TorpedoParams.new()
	params.speed = speed
	params.damage = damage
	var _owner := get_node_or_null(owner_path) as Ship

	torp.initialize(pos, vel, params, t, _owner, 0.0, null, armed)

	if self.torpedos.get(id) != null:
		push_error("Torpedo ID already exists")
	self.torpedos.set(id, torp)

#@rpc("authority","reliable")
func fireTorpedo(vel,pos, params: TorpedoParams, t, _owner: Ship, _range: float, launcher: TorpedoLauncher = null) -> int:
	var id = self.ids_reuse.pop_back()
	if id == null:
		id = self.nextId
		self.nextId += 1

	if id >= torpedos.size():
		var np2 = next_pow_of_2(id + 1)
		self.torpedos.resize(np2)

	var torp: TorpedoData = TorpedoData.new()
	torp.initialize(pos, vel, params, t, _owner, _range, launcher)
	self.torpedos.set(id, torp)
	# --- Replay hook ---
	if _Utils.authority():
		var _rr = get_node_or_null("/root/ReplayRecorder")
		if _rr != null:
			var _launcher_index: int = 0
			if _owner != null and _owner.torpedo_controller != null:
				var _launchers = _owner.torpedo_controller.launchers
				if launcher != null and _launchers != null:
					var _found: int = _launchers.find(launcher)
					if _found >= 0:
						_launcher_index = _found
			_rr.record_torpedo_fired(_owner, _launcher_index, id, pos, vel.normalized(), t, params, _range)
	# --------------------
	return id
	#for p in multiplayer.get_peers():
		#self.fireBulletClient.rpc_id(p, pos, vel, t, id, shell, end_pos, total_time)

# Launcher-agnostic: notifies the firing ship's team so they can spawn the
# client-side display torpedo. Called once per torpedo after fireTorpedo().
# Any launch source (turret launcher, aircraft, etc.) can use this directly
# instead of implementing its own per-node client RPC.
func notify_fired(id: int, pos: Vector3, vel: Vector3, t: float, params: TorpedoParams, _owner: Ship, armed: bool = false) -> void:
	for ship in server._get_team_ships(_owner.team.team_id):
		if not ship.team.is_bot:
			fireTorpedoClient.rpc_id(ship.peer_id, pos, vel, t, id, params.speed, params.damage, _owner.get_path(), armed)
	for spectator_id in server.spectators:
		fireTorpedoClient.rpc_id(spectator_id, pos, vel, t, id, params.speed, params.damage, _owner.get_path(), armed)


func _clear_torpedo_transform(idx: int) -> void:
	"""Helper to clear a torpedo's transform to make it invisible."""
	if idx >= 0 and idx < transforms.size() / 12:
		var zero_basis = Basis()
		zero_basis.x = Vector3.ZERO
		zero_basis.y = Vector3.ZERO
		zero_basis.z = Vector3.ZERO
		var zero_transform = Transform3D(zero_basis, Vector3.ZERO)
		update_transform(idx, zero_transform)
		self.multi_mesh.multimesh.set_instance_transform(idx, zero_transform)

@rpc("call_remote", "reliable")
func destroyTorpedo_c(id, pos: Vector3) -> void:
	# Check array bounds first to handle race conditions where destroy arrives before fire
	if id < 0 or id >= self.torpedos.size():
		# Destroy arrived before fire RPC - this can happen due to different RPC channels
		# Just clear the transform in case it was partially set up
		_clear_torpedo_transform(id)
		return

	var torp: TorpedoData = self.torpedos.get(id)
	if torp == null:
		# Torpedo already destroyed or never created - clear transform just in case
		_clear_torpedo_transform(id)
		return

	var radius = torp.params.damage * 8 / 20000.0

	if is_instance_valid(WaveManager):
		WaveManager.end_trail(torp)
		WaveManager.add_muzzle_blast(Vector3(pos.x, 0.0, pos.z), radius)

	HitEffects.he_explosion_effect(pos, radius, Vector3.UP)
	HitEffects.sparks_effect(pos, radius, Vector3.UP)
	HitEffects.splash_effect(pos, radius)

	self.torpedos.set(id, null)
	_clear_torpedo_transform(id)

	#var expl: CSGSphere3D = preload("uid://bg8ewplv43885").instantiate()
	#get_tree().root.add_child(expl)
	#expl.global_position = pos
	#expl.radius = radius

#@rpc("authority", "reliable")
func destroyTorpedo(id, position) -> void:
	# var bullet: ProjectileData = self.projectiles.get(id)
	# --- Replay hook ---
	if _Utils.authority():
		var _rr = get_node_or_null("/root/ReplayRecorder")
		if _rr != null:
			_rr.record_torpedo_destroyed(id, position, null)
	# --------------------
	self.torpedos.set(id, null)
	#self.projectiles.erase(id)
	self.ids_reuse.append(id)
	destroyTorpedo_c.rpc(id, position)

func track_torpedo_damage_dealt(owner_ship: Ship, damage: float, position: Vector3):
	"""Track torpedo damage dealt using the ship's stats module"""
	if not owner_ship or not is_instance_valid(owner_ship):
		return

	# Add damage to the ship's stats module
	if owner_ship.stats:
		owner_ship.stats.torpedo_count += 1
		owner_ship.stats.torpedo_damage += damage
		owner_ship.stats.total_damage += damage
		owner_ship.stats.damage_events.append({
			"type": "torp",
			"damage": damage,
			"position": position
		})

func apply_flood_damage(torpedo: TorpedoData, ship: Ship, hit_position: Vector3) -> void:
	"""Apply flooding buildup to the ship when hit by a torpedo"""
	if torpedo == null or ship == null:
		return

	var flood_buildup: float = torpedo.params.flood_buildup
	if flood_buildup <= 0:
		return

	# Get flood manager from ship
	var flood_manager = ship.flood_manager
	if flood_manager == null:
		return

	# Find closest flood point
	var floods = flood_manager.floods
	var closest_flood: Flood = null
	var closest_flood_dist: float = 1e9

	for f in floods:
		if f == null:
			continue
		var flood_pos: Vector3 = f.global_position
		var dist: float = flood_pos.distance_squared_to(hit_position)
		if dist < closest_flood_dist:
			closest_flood_dist = dist
			closest_flood = f

	if closest_flood != null:
		closest_flood._apply_build_up(flood_buildup, torpedo.owner)
