extends RigidBody3D
class_name Ship

# const HullCollisionGenerator = preload("res://src/ship/hull_collision_generator.gd")

# Map boundary constants (matching minimap.gd world_rect)
const MAP_BOUNDARY: float = 17500.0

# F7 A/B: Rust ShipSync vs the GDScript parsers below.
static var native_sync: bool = false

enum ShipClass {
	BB,
	CA,
	DD,
	CV
}
var initialized: bool = false

## Translucent teal silhouette shown in 3-D for enemy ships detected only by
## radar/hydro (not surface-spotted).  Built client-side as a sibling node so
## it is unaffected by the ship root's `visible = false` while unspotted.
const RADAR_GHOST_MATERIAL: StandardMaterial3D = preload("res://src/ship/radar_ghost_material.tres")
var radar_ghost: Node3D = null

# Child components
@onready var movement_controller: ShipMovementV4 = $Modules/MovementController
@onready var artillery_controller: ArtilleryController = $Modules/ArtilleryController
@onready var secondary_controller: SecondaryController_ = $Modules/SecondaryController
@onready var torpedo_controller: TorpedoController
@onready var aviation_controller: AviationController
@onready var aaa_controller: AAAController = $Modules/AAAController
@onready var health_controller: HPManager = $Modules/HPManager
@onready var consumable_manager: ConsumableManager = $Modules/ConsumableManager
@onready var fire_manager: FireManager = $Modules/FireManager
@onready var flood_manager: FloodManager = $Modules/FloodManager
@onready var upgrades: Upgrades = $Modules/Upgrades
@onready var skills: SkillsManager = $Modules/Skills
@onready var concealment: Concealment = $Modules/Concealment
# var torpedo_launcher: TorpedoLauncher
var stats: Stats
var control
var team: TeamEntity
var visible_to_enemy: bool = false
## Client only: the server has placed this ship at least once (live sync or
## LKP). Until then it sits at the origin and must not be reasoned about.
var client_positioned: bool = false
var det_los: bool = false
var det_hydro: bool = false
var det_radar: bool = false
var det_air: bool = false
## Set true on the client when the server sends a hydro LKP update for this
## ship, false when the server sends a clear packet (ship left hydro range).
var hydro_detected: bool = false
## Set true on the client when the server sends a radar LKP update for this
## ship, false when the server sends a clear packet (ship left radar range).
var radar_detected: bool = false
## Set true on the client when the server sends an air-spot LKP update for
## this ship, false when the server sends a clear packet (LOS from every
## spotting plane broke, or it left air_radius).
var air_detected: bool = false
var armor_system: ArmorSystemV2
@export var citadel: ArmorPart
@export var hull: StaticBody3D
var armor_parts: Array[ArmorPart] = []
var aabb: AABB
var static_mods: Array = [] # applied on _init and when reset_static_mods signal is emitted
var dynamic_mods: Array = [] # checked every frame for changes, affects _params

var peer_id: int = -1 # our unique peer ID assigned by server

# Contact data from last physics frame (each entry: {point: Vector3, collider: Object})
var last_contacts: Array[Dictionary] = []

var frustum_planes: Array[Plane] = []
var beam: float = 0.0
@export var ship_name: String = ""
@export var short_name: String = ""
@export var ship_class: ShipClass = ShipClass.CA
@export_range(1, 11) var tier: int = 1

## Total skill points available to spend on commander skills. Until XP
## progression exists, every ship just gets a flat budget.
@export var max_skill_points: int = 25

# var server_position: Vector3
# var server_rotation: Basis
# @export var fires: Array[Fire] = []

# Armor system configuration
@export_file("*.glb") var ship_model_glb_path: String


signal reset_mods # resets static and dynamic to base
signal reset_dynamic_mods

## If true, generate convex hull collision from mesh data instead of using box collider
@export var use_hull_collision: bool = false
## If true, split hull into multiple convex segments for better accuracy
@export var use_segmented_hull: bool = false
## If true, enforce port/starboard symmetry by mirroring vertices across centerline
@export var use_mirror_symmetry: bool = true

var update_static_mods: bool = false
var update_dynamic_mods: bool = false
var _precision_registered: bool = false

## Set to true to re-apply all mods from the templates once a second (dev only). PERFORMANCE EXPENSIVE
const DEBUG_LIVE_MOD_RECALC: bool = true
## Sims run the editor binary, a debug build; --no-live-mods keeps them off the per-second rebuild.
static var _live_mod_recalc: bool = DEBUG_LIVE_MOD_RECALC and OS.is_debug_build() and not CmdArgs.has("--no-live-mods")
var _debug_recalc_timer: float = 0.0

var super_structure: Node3D = null

var id: int = -1

func _integrate_forces(state: PhysicsDirectBodyState3D) -> void:
	last_contacts.clear()
	for i in range(state.get_contact_count()):
		last_contacts.append({
			"point": state.get_contact_local_position(i),
			"collider": state.get_contact_collider_object(i)
		})

func add_static_mod(mod_func):
	static_mods.append(mod_func)
	update_static_mods = true
	#_update_static_mods()

func remove_static_mod(mod_func):
	static_mods.erase(mod_func)
	update_static_mods = true
	#_update_static_mods()

func add_dynamic_mod(mod_func):
	dynamic_mods.append(mod_func)
	update_dynamic_mods = true

func remove_dynamic_mod(mod_func):
	dynamic_mods.erase(mod_func)
	update_dynamic_mods = true

func is_alive():
	return health_controller.is_alive()

func _enable_weapons():
	if !initialized:
		await Engine.get_main_loop().process_frame
	for g: Gun in artillery_controller.guns:
		g.disabled = false
	for c in secondary_controller.sub_controllers:
		for g: Gun in c.guns:
			g.disabled = false
	if torpedo_controller:
		for tl in torpedo_controller.launchers:
			tl.disabled = false

func _disable_weapons():
	if !initialized:
		await Engine.get_main_loop().process_frame
	for g: Gun in artillery_controller.guns:
		g.disabled = true
	for c in secondary_controller.sub_controllers:
		for g: Gun in c.guns:
			g.disabled = true
	if torpedo_controller:
		for tl in torpedo_controller.launchers:
			tl.disabled = true



## True while a mod layer holds values written by a mod callable, i.e. while it
## still differs from the layer below it. When a layer is already clean there is
## nothing to restore, so the (per-Moddable) reset signal is skipped entirely.
var _static_layer_modded: bool = false
var _dynamic_layer_modded: bool = false

func _update_static_mods(): # called when changed
	var static_changed: bool = _static_layer_modded or not static_mods.is_empty()
	if _static_layer_modded:
		reset_mods.emit()
		_static_layer_modded = false
	for mod in static_mods:
		mod.call(self)
		_static_layer_modded = true
	update_static_mods = false
	# dynamic_mod is rebuilt from the freshly-modded static_mod, so it always
	# needs refreshing when the static layer moved.
	_update_dynamic_mods(static_changed)

func _update_dynamic_mods(static_changed: bool = false): # called when updated by signal
	if static_changed or _dynamic_layer_modded:
		reset_dynamic_mods.emit()
		_dynamic_layer_modded = false
	for mod in dynamic_mods:
		mod.call(self)
		_dynamic_layer_modded = true
	update_dynamic_mods = false

func remove_physics_recurs(node: Node) -> void:
	for child in node.get_children():
		remove_physics_recurs(child)
	if node is PhysicsBody3D or node is CollisionObject3D:
		node.queue_free()

func _ready() -> void:
	# Set up zero-friction physics material for frictionless ship collisions
	var physics_material = PhysicsMaterial.new()
	physics_material.friction = 0.0
	physics_material.bounce = 0.1
	self.physics_material_override = physics_material

	# Get references to child components
	# movement_controller = $Modules/MovementController
	# artillery_controller = $Modules/ArtilleryController
	# health_controller = $Modules/HPManager
	torpedo_controller = get_node_or_null("Modules/TorpedoController")
	aviation_controller = get_node_or_null("Modules/AviationController")
	# consumable_manager = $Modules/ConsumableManager
	consumable_manager.ship = self
	# fire_manager = $Modules/FireManager
	fire_manager._ship = self
	flood_manager._ship = self
	upgrades._ship = self
	skills._ship = self
	stats = Stats.new()
	stats.name = "Stats"
	stats._ship = self
	$Modules.add_child(stats)

	register_for_wake.call_deferred()

	# for f in fires:
	# 	f._ship = self
	# Initialize armor system
	initialize_armor_system()
	if citadel == null:
		for part in armor_parts:
			if part.type == ArmorPart.Type.CASEMATE:
				citadel = part
				break

	# Generate hull collision if enabled, otherwise use existing box collider
	if use_hull_collision:
		_setup_hull_collision()

	# Calculate beam from collision shape
	var collision_shape_node = self.get_node_or_null("CollisionShape3D")
	if collision_shape_node and collision_shape_node.shape is BoxShape3D:
		beam = (collision_shape_node.shape as BoxShape3D).size.x
	else:
		# Estimate beam from AABB if using hull collision
		beam = aabb.size.x if aabb.size.x > 0 else 50.0
	print("beam: ", beam)

	# Register with PrecisionPhysicsWorld for origin-local precision raycasting.
	# Must happen after armor_parts and aabb are fully populated.
	# All ships register — even those in SubViewports (e.g. shell_replay) —
	# so that _process_hit can use the precision world for inner armor-layer
	# iteration.  The broadphase OBB cast in process_travel already has a
	# space_state identity check that prevents it from looking for OBBs in the
	# wrong physics world.
	if PrecisionPhysicsWorld != null:
		PrecisionPhysicsWorld.register_ship(self)
		_precision_registered = true

	initialized = true
	if !(_Utils.authority()):
		set_physics_process(false)
		self.freeze = true
		_build_radar_ghost()
		if _Utils.is_multiplayer_active():
			initialized_client.rpc_id(1)

	else:
		set_process(false)


	self.collision_layer = 1 << 2
	self.collision_mask = 1 | 1 << 2

	# Clean up precision world registration and the radar ghost when the ship
	# leaves the tree.
	if _precision_registered or radar_ghost != null:
		tree_exiting.connect(_on_tree_exiting)

func register_for_wake():
		if WaveManager != null:
			WaveManager.register_ship(self, movement_controller.ship_length * 0.45, movement_controller.ship_beam * 0.5, movement_controller.ship_draft)

func _on_tree_exiting() -> void:
	if is_instance_valid(radar_ghost):
		radar_ghost.queue_free()
		radar_ghost = null
	if _precision_registered and PrecisionPhysicsWorld != null:
		PrecisionPhysicsWorld.unregister_ship(self)
		_precision_registered = false

## Build a translucent silhouette from the ship's visual meshes.  Added as a
## sibling (not a child) so the ship root's `visible = false` while unspotted
## does not also hide the ghost.  Meshes are shared; only new MeshInstance3D
## nodes and a single shared material override are allocated.
func _build_radar_ghost() -> void:
	var parent := get_parent()
	if parent == null:
		return
	radar_ghost = Node3D.new()
	radar_ghost.name = name + "_RadarGhost"
	radar_ghost.visible = false
	var meshes: Array[MeshInstance3D] = []
	_collect_mesh_instances(self, meshes)
	for mi in meshes:
		var ghost_mi := MeshInstance3D.new()
		ghost_mi.mesh = mi.mesh
		ghost_mi.transform = _node_to_ship_transform(mi)
		ghost_mi.material_override = RADAR_GHOST_MATERIAL
		ghost_mi.cast_shadow = GeometryInstance3D.SHADOW_CASTING_SETTING_OFF
		radar_ghost.add_child(ghost_mi)
	parent.add_child(radar_ghost)

func _collect_mesh_instances(node: Node, out: Array[MeshInstance3D]) -> void:
	for child in node.get_children():
		if child is MeshInstance3D and (child as MeshInstance3D).mesh != null \
		and not _is_armor_mesh(child):
			out.append(child)
		_collect_mesh_instances(child, out)

## A mesh belongs to the armor system if it carries an ArmorPart child (added by
## enable_backface_collision_recursive).  These are internal armor/collision
## meshes and must be kept out of the visible ghost silhouette.
func _is_armor_mesh(node: MeshInstance3D) -> bool:
	for child in node.get_children():
		if child is ArmorPart:
			return true
	return false

## Keep the ghost aligned to this ship and show it only for enemy contacts that
## are radar/hydro-detected but not surface-spotted.
func _update_radar_ghost() -> void:
	if radar_ghost == null:
		return
	var show_ghost := (hydro_detected or radar_detected or air_detected) and not visible_to_enemy and is_alive()
	radar_ghost.visible = show_ghost
	if show_ghost:
		radar_ghost.global_transform = global_transform

func set_input(input_array: Array, aim_point: Vector3) -> void:
	movement_controller.set_movement_input([input_array[0], input_array[1]])
	artillery_controller.set_aim_input(aim_point)

const NET_SMOOTH_RATE: float = 15.0
const NET_SNAP_DIST_SQ: float = 100.0 * 100.0
const NET_MAX_EXTRAP_S: float = 0.25
var _net_pos: Vector3 = Vector3.ZERO
var _net_basis: Basis = Basis.IDENTITY
var _net_has_vel: bool = false
var _net_initialized: bool = false
var _net_extrap_s: float = 0.0

static var _frustum_frame: int = -1
static var _frustum_cam_id: int = 0
static var _frustum_planes: Array[Plane] = []

static func _get_cam_frustum(cam: Camera3D) -> Array[Plane]:
	var f := Engine.get_process_frames()
	var cid := cam.get_instance_id()
	if f != _frustum_frame or cid != _frustum_cam_id:
		_frustum_frame = f
		_frustum_cam_id = cid
		_frustum_planes = cam.get_frustum()
	return _frustum_planes

static func _is_aabb_in_frustum(box: AABB, planes: Array[Plane]) -> bool:
	for plane in planes:
		var neg := Vector3(
			box.position.x if plane.normal.x >= 0.0 else box.end.x,
			box.position.y if plane.normal.y >= 0.0 else box.end.y,
			box.position.z if plane.normal.z >= 0.0 else box.end.z
		)
		if plane.is_point_over(neg):
			return false
	return true

func _should_smooth_transform(cam: Camera3D, pos: Vector3, basis: Basis) -> bool:
	if cam == null:
		return false
	if control != null:
		return true
	if cam is BattleCamera and (cam.follow_ship == self or cam.locked_target == self):
		return true
	if cam.global_position.distance_squared_to(pos) < 500.0 * 500.0:
		return true
	var box := (Transform3D(basis, pos) * self.aabb).grow(50.0)
	return _is_aabb_in_frustum(box, _get_cam_frustum(cam))

func apply_net_transform(pos: Vector3, basis: Basis, lv: Vector3, has_vel: bool, age: float = 0.0) -> void:
	var target_pos := pos
	var clamped_age := clampf(age, 0.0, NET_MAX_EXTRAP_S)
	if has_vel:
		linear_velocity = lv
		if clamped_age > 0.0:
			target_pos += lv * clamped_age
			target_pos.x = clampf(target_pos.x, -MAP_BOUNDARY, MAP_BOUNDARY)
			target_pos.z = clampf(target_pos.z, -MAP_BOUNDARY, MAP_BOUNDARY)
	_net_pos = target_pos
	_net_basis = basis.orthonormalized()
	_net_has_vel = has_vel
	_net_extrap_s = clamped_age if has_vel else 0.0
	var cam: Camera3D = get_viewport().get_camera_3d() if is_inside_tree() else null
	var smooth := _should_smooth_transform(cam, target_pos, _net_basis)
	if not _net_initialized or not client_positioned or not visible or not smooth \
			or global_position.distance_squared_to(target_pos) > NET_SNAP_DIST_SQ:
		global_transform = Transform3D(_net_basis, _net_pos)
		_net_initialized = true

var registered = false
func _process(delta: float) -> void:
	_update_radar_ghost()
	if !visible:
		if registered and is_instance_valid(WaveManager):
			WaveManager.unregister_ship(self)
			registered = false
		return
	if !registered and is_instance_valid(WaveManager):
		WaveManager.register_ship(self, movement_controller.ship_length * 0.45, movement_controller.ship_beam * 0.5, movement_controller.ship_draft)
		registered = true
	if not _net_initialized:
		return
	var step_dt := 0.0
	if _net_has_vel and _net_extrap_s < NET_MAX_EXTRAP_S:
		step_dt = minf(delta, NET_MAX_EXTRAP_S - _net_extrap_s)
		_net_extrap_s += step_dt
		_net_pos += linear_velocity * step_dt
		_net_pos.x = clampf(_net_pos.x, -MAP_BOUNDARY, MAP_BOUNDARY)
		_net_pos.z = clampf(_net_pos.z, -MAP_BOUNDARY, MAP_BOUNDARY)
	var cam := get_viewport().get_camera_3d()
	if not _should_smooth_transform(cam, _net_pos, _net_basis):
		return
	var pos := global_position
	if step_dt > 0.0:
		pos += linear_velocity * step_dt
		pos.x = clampf(pos.x, -MAP_BOUNDARY, MAP_BOUNDARY)
		pos.z = clampf(pos.z, -MAP_BOUNDARY, MAP_BOUNDARY)
	var cur_basis := global_basis.orthonormalized()
	if step_dt == 0.0 and pos.distance_squared_to(_net_pos) < 1e-4 and cur_basis.is_equal_approx(_net_basis):
		return
	var alpha := 1.0 - exp(-NET_SMOOTH_RATE * delta)
	pos = pos.lerp(_net_pos, alpha)
	var basis := cur_basis.slerp(_net_basis, alpha)
	global_transform = Transform3D(basis, pos)



func _physics_process(delta: float) -> void:
	if !(_Utils.authority()):
		return
	if _live_mod_recalc:
		# Dev-only hot reload: rebuilds every Moddable from its template so edits
		# to .tres stat files show up without a restart. Costs a full static +
		# dynamic mod rebuild for the whole ship, so it stays off by default —
		# with ~23 Moddables/ship and every ship's timer firing on the same frame
		# it was a multi-ms hitch once a second.
		_debug_recalc_timer += delta
		if _debug_recalc_timer >= 1.0:
			_debug_recalc_timer = 0.0
			_update_static_mods()
	# if torpedo_launcher != null:
	# 	torpedo_launcher._aim(artillery_controller.aim_point, delta)

	# Clamp ship position to map boundaries
	_clamp_to_map_bounds()

	for skill_id in skills.skills:
		skills.skills[skill_id]._proc(delta)
	if update_static_mods:
		_update_static_mods()
		# update_static_mods = false
	if update_dynamic_mods:
		_update_dynamic_mods()
		# update_dynamic_mods = false

	# Sync ship data to all clients
	# sync_ship_data()

	#_update_dynamic_mods()

func _clamp_to_map_bounds() -> void:
	var pos := global_position
	var clamped := Vector3(clampf(pos.x, -MAP_BOUNDARY, MAP_BOUNDARY), pos.y, clampf(pos.z, -MAP_BOUNDARY, MAP_BOUNDARY))
	# Velocity kept: turn rate scales with forward speed, zeroing it pins the ship.
	if clamped != pos:
		global_position = clamped

func get_aabb() -> AABB:
	return global_transform * self.aabb

@rpc("any_peer", "reliable")
func initialized_client():
	self.initialized = true


## `include_waypoints` false strips squadron routes from the aviation block (see
## AviationController.to_bytes). This record goes to both teams, so the server
## builds a friendly and an enemy copy of it - see GameServer's partial update.
func sync_ship_transform(include_waypoints: bool = true) -> PackedByteArray:
	var pb = PackedByteArray()
	var writer = StreamPeerBuffer.new()
	writer.put_float(rotation.y)
	writer.put_float(global_position.x)
	writer.put_float(global_position.z)
	# writer.put_float(health_controller.current_hp)
	# writer.put_float(health_controller.max_hp)
	writer.put_var(health_controller.to_bytes())

	if aviation_controller != null:
		writer.put_var(aviation_controller.to_bytes(include_waypoints))
	writer.put_u8(1 if visible_to_enemy else 0)
	pb = writer.get_data_array()
	return pb

func parse_ship_transform(b: PackedByteArray, age: float = 0.0) -> void:
	if native_sync:
		ShipSync.parse_ship_transform(self, b, age)
		return
	var reader = StreamPeerBuffer.new()
	reader.data_array = b
	var rot_y := reader.get_float()
	var pos_x := reader.get_float()
	var pos_z := reader.get_float()
	var rot := rotation
	rot.y = rot_y
	var xf := Transform3D(Basis.from_euler(rot, rotation_order) * Basis.from_scale(scale), position)
	var parent := get_parent_node_3d()
	if parent:
		xf = parent.global_transform * xf
	xf.origin.x = pos_x
	xf.origin.z = pos_z
	apply_net_transform(xf.origin, xf.basis, Vector3.ZERO, false, age)
	# # global_position.y = 0
	# health_controller.current_hp = reader.get_float()
	# health_controller.max_hp = reader.get_float()
	health_controller.from_bytes(reader.get_var())

	if aviation_controller != null:
		aviation_controller.from_bytes(reader.get_var())
	visible_to_enemy = reader.get_u8() == 1
	visible = true
	client_positioned = true

# Aviation-only sync for unspotted ships: the hull stays hidden (concealment)
# but its squadrons are children of the game world, not the ship, so they stay
# visible and must keep receiving state updates.
func sync_ship_aviation(include_waypoints: bool = true) -> PackedByteArray:
	return aviation_controller.to_bytes(include_waypoints)

func parse_ship_aviation(b: PackedByteArray) -> void:
	aviation_controller.from_bytes(b)


func sync_ship_data2(vs: bool, friendly: bool) -> PackedByteArray:
	var pb = PackedByteArray()
	var writer = StreamPeerBuffer.new()

	# writer.put_32(movement_controller.throttle_level)
	#writer.put_float_array(movement_controller.thrust_vector.to_array())
	# writer.put_float(movement_controller.rudder_input)
	writer.put_var(linear_velocity)
	var euler = global_basis.get_euler()
	writer.put_var(euler)
	# writer.put_var(global_basis)
	writer.put_var(global_position)
	# writer.put_float(health_controller.current_hp)
	# writer.put_float(health_controller.max_hp)
	writer.put_var(health_controller.to_bytes())

	# Consumables data
	if friendly:
		writer.put_var(consumable_manager.to_bytes())

	# Artillery data
	# writer.put_var(artillery_controller.to_bytes())
	# Guns data
	writer.put_32(artillery_controller.guns.size())
	for g in artillery_controller.guns:
		writer.put_var(g.to_bytes(false))

	# Secondary controllers data
	writer.put_u8(1 if secondary_controller.active else 0)
	if secondary_controller.active:
		writer.put_32(secondary_controller.sub_controllers.size())
		for controller in secondary_controller.sub_controllers:
			# writer.put_var(controller.to_bytes())
			writer.put_32(controller.guns.size())
			for g: Gun in controller.guns:
				writer.put_var(g.to_bytes(false))

	# Torpedo launcher data
	if torpedo_controller:
		writer.put_32(torpedo_controller.launchers.size())
		for tl in torpedo_controller.launchers:
			writer.put_var(tl.to_bytes(false))

	# aviation data. Squadron routes ride along only in the friendly view - the
	# enemy copy of this same ship never carries them (see
	# AviationController.to_bytes).
	if aviation_controller != null:
		writer.put_var(aviation_controller.to_bytes(friendly))

	writer.put_32(multiplayer.get_unique_id())

	# # Ship stats data
	# var stats_bytes = stats.to_bytes()
	# writer.put_var(stats_bytes)
	writer.put_u8(1 if vs else 0)
	if friendly:
		writer.put_u8(_det_flags())  # For minimap detection aura on friendly clients

	pb = writer.get_data_array()
	return pb

@rpc("authority", "call_remote")
func sync2(b: PackedByteArray, friendly: bool, age: float = 0.0):
	if native_sync:
		ShipSync.sync2(self, b, friendly, age)
		return
	if !self.initialized:
		return

	var reader = StreamPeerBuffer.new()
	reader.data_array = b

	var lv: Vector3 = reader.get_var()
	var euler: Vector3 = reader.get_var()
	var pos: Vector3 = reader.get_var()
	apply_net_transform(pos, Basis.from_euler(euler), lv, true, age)
	# server_rotation = Basis.from_euler(euler)
	# server_position = reader.get_var()
	# health_controller.current_hp = reader.get_float()
	# health_controller.max_hp = reader.get_float()
	health_controller.from_bytes(reader.get_var())
	# max hp

	# Consumables data
	if friendly:
		var cons_bytes: PackedByteArray = reader.get_var()
		consumable_manager.from_bytes(cons_bytes) # bytes is broken

	# Artillery data
	# var art_bytes: PackedByteArray = reader.get_var()
	# artillery_controller.from_bytes(art_bytes)
	# Guns data
	var gun_count: int = reader.get_32()
	for i in gun_count:
		var gun_bytes: PackedByteArray = reader.get_var()
		if i < artillery_controller.guns.size():
			artillery_controller.guns[i].from_bytes(gun_bytes, false)

	# Secondary controllers data
	var active: int = reader.get_u8()
	secondary_controller.active = active == 1
	if active:
		var sc_count: int = reader.get_32()
		for i in sc_count:
			# var sc_bytes: PackedByteArray = reader.get_var()
			# controller.from_bytes(sc_bytes)
			var sc_gun_count: int = reader.get_32()
			for j in sc_gun_count:
				var gun_bytes: PackedByteArray = reader.get_var()
				if i < secondary_controller.sub_controllers.size():
					var controller = secondary_controller.sub_controllers[i]
					if j < controller.guns.size():
						controller.guns[j].from_bytes(gun_bytes, false)

	# Torpedo launcher data
	if torpedo_controller:
		var tl_count: int = reader.get_32()
		for i in tl_count:
			var tl_bytes: PackedByteArray = reader.get_var()
			if i < torpedo_controller.launchers.size():
				torpedo_controller.launchers[i].from_bytes(tl_bytes, false)

	# aviation data
	if aviation_controller != null:
		var av_bytes: PackedByteArray = reader.get_var()
		aviation_controller.from_bytes(av_bytes)

	var p_id: int = reader.get_32()
	# var stats_bytes: PackedByteArray = reader.get_var()
	# stats.from_bytes(stats_bytes)
	self.visible_to_enemy = reader.get_u8() == 1
	self.visible = true
	client_positioned = true
	if friendly:
		_set_det_flags(reader.get_u8())  # For minimap detection aura


func sync_player_data() -> PackedByteArray:
	var pb = PackedByteArray()
	var writer = StreamPeerBuffer.new()

	writer.put_32(movement_controller.throttle_level)
	#writer.put_float_array(movement_controller.thrust_vector.to_array())
	writer.put_float(movement_controller.rudder_input)
	writer.put_var(linear_velocity)
	var euler = global_basis.get_euler()
	writer.put_var(euler)
	# writer.put_var(global_basis)
	writer.put_var(global_position)
	# writer.put_float(health_controller.current_hp)
	# writer.put_float(health_controller.max_hp)
	writer.put_var(health_controller.to_bytes())
	writer.put_float(health_controller.healable_damage * health_controller.params.p().mult)

	# Consumables data
	writer.put_var(consumable_manager.to_bytes())

	# Fire buildup / lifetime for the owning player's HUD
	writer.put_32(fire_manager.fires.size())
	writer.put_var(fire_manager.fparams.to_bytes())
	writer.put_var(fire_manager.rparams.to_bytes())

	for f: Fire in fire_manager.fires:
		writer.put_float(f.curr_buildup)
		writer.put_float(f.lifetime)

	# Flood buildup / lifetime for the owning player's HUD
	writer.put_32(flood_manager.floods.size())
	writer.put_var(flood_manager.dot_params.to_bytes())
	writer.put_var(flood_manager.rparams.to_bytes())
	for f: Flood in flood_manager.floods:
		writer.put_float(f.curr_buildup)
		writer.put_float(f.lifetime)

	# Artillery data
	writer.put_var(artillery_controller.to_bytes())
	# Guns data
	writer.put_32(artillery_controller.guns.size())
	for g in artillery_controller.guns:
		writer.put_var(g.to_bytes(true))

	# Secondary controllers data
	writer.put_32(secondary_controller.sub_controllers.size())
	for controller in secondary_controller.sub_controllers:
		writer.put_var(controller.to_bytes())
		writer.put_32(controller.guns.size())
		for g: Gun in controller.guns:
			writer.put_var(g.to_bytes(true))

	# Torpedo launcher data
	if torpedo_controller:
		writer.put_var(torpedo_controller.to_bytes())
		writer.put_32(torpedo_controller.launchers.size())
		for tl in torpedo_controller.launchers:
			writer.put_var(tl.to_bytes(true))

	# Aviation Data
	if aviation_controller != null:
		writer.put_var(aviation_controller.to_bytes())

	writer.put_var(concealment.to_bytes())

	writer.put_var(skills.to_bytes())

	writer.put_32(multiplayer.get_unique_id())

	# Ship stats data
	var stats_bytes = stats.to_bytes()
	writer.put_var(stats_bytes)

	writer.put_u8(1 if visible_to_enemy else 0)
	writer.put_u8(_det_flags())  # For own detection indicator color

	pb = writer.get_data_array()
	return pb

@rpc("authority", "call_remote", "unreliable_ordered", 2)
func sync_player(b: PackedByteArray):
	if native_sync:
		ShipSync.sync_player(self, b)
		return
	if !self.initialized:
		return

	var reader = StreamPeerBuffer.new()
	reader.data_array = b

	movement_controller.throttle_level = reader.get_32()
	movement_controller.rudder_input = reader.get_float()
	var lv: Vector3 = reader.get_var()
	var euler: Vector3 = reader.get_var()
	var pos: Vector3 = reader.get_var()
	apply_net_transform(pos, Basis.from_euler(euler), lv, true, 0.0)
	# health_controller.current_hp = reader.get_float()
	# health_controller.max_hp = reader.get_float()
	health_controller.from_bytes(reader.get_var())
	health_controller.healable_damage = reader.get_float()
	# max hp

	# Consumables data
	var cons_bytes: PackedByteArray = reader.get_var()
	consumable_manager.from_bytes(cons_bytes) # bytes is broken

	# Fire buildup / lifetime for the owning player's HUD
	var fire_count: int = reader.get_32()
	fire_manager.fparams.from_bytes(reader.get_var())
	fire_manager.rparams.from_bytes(reader.get_var())

	for i in fire_count:
		var bu: float = reader.get_float()
		var lt: float = reader.get_float()
		if i < fire_manager.fires.size():
			fire_manager.fires[i].curr_buildup = bu
			fire_manager.fires[i].lifetime = lt

	# Flood buildup / lifetime for the owning player's HUD
	var flood_count: int = reader.get_32()
	flood_manager.dot_params.from_bytes(reader.get_var())
	flood_manager.rparams.from_bytes(reader.get_var())
	for i in flood_count:
		var bu: float = reader.get_float()
		var lt: float = reader.get_float()
		if i < flood_manager.floods.size():
			flood_manager.floods[i].curr_buildup = bu
			flood_manager.floods[i].lifetime = lt

	# Artillery data
	var art_bytes: PackedByteArray = reader.get_var()
	artillery_controller.from_bytes(art_bytes)

	# Guns data
	var gun_count: int = reader.get_32()
	for i in gun_count:
		var gun_bytes: PackedByteArray = reader.get_var()
		if i < artillery_controller.guns.size():
			artillery_controller.guns[i].from_bytes(gun_bytes, true)

	# Secondary controllers data
	var sc_count: int = reader.get_32()
	for i in sc_count:
		var sc_bytes: PackedByteArray = reader.get_var()
		if i < secondary_controller.sub_controllers.size():
			secondary_controller.sub_controllers[i].from_bytes(sc_bytes)
		var sc_gun_count: int = reader.get_32()
		for j in sc_gun_count:
			var gun_bytes: PackedByteArray = reader.get_var()
			if i < secondary_controller.sub_controllers.size():
				var controller = secondary_controller.sub_controllers[i]
				if j < controller.guns.size():
					controller.guns[j].from_bytes(gun_bytes, true)

	# Torpedo launcher data
	if torpedo_controller:
		torpedo_controller.from_bytes(reader.get_var())
		var tl_count: int = reader.get_32()
		for i in tl_count:
			var tl_bytes: PackedByteArray = reader.get_var()
			if i < torpedo_controller.launchers.size():
				torpedo_controller.launchers[i].from_bytes(tl_bytes, true)
	# Aviation data
	if aviation_controller != null:
		var av_bytes: PackedByteArray = reader.get_var()
		aviation_controller.from_bytes(av_bytes)

	# Concealment and skills data
	concealment.from_bytes(reader.get_var())

	skills.from_bytes(reader.get_var())

	var p_id: int = reader.get_32()
	var stats_bytes: PackedByteArray = reader.get_var()
	stats.from_bytes(stats_bytes)
	self.visible_to_enemy = reader.get_u8() == 1
	_set_det_flags(reader.get_u8())  # For own detection indicator color
	self.visible = true
	client_positioned = true


## Weapon/concealment stats for spectators, who never get sync_player.
func sync_params_data() -> PackedByteArray:
	var writer := StreamPeerBuffer.new()
	writer.put_var(artillery_controller.to_bytes())
	writer.put_32(secondary_controller.sub_controllers.size())
	for controller in secondary_controller.sub_controllers:
		writer.put_var(controller.to_bytes())
	writer.put_var(torpedo_controller.to_bytes() if torpedo_controller else PackedByteArray())
	writer.put_var(aaa_controller.get_params().to_bytes() if aaa_controller else PackedByteArray())
	writer.put_var(concealment.to_bytes())
	return writer.data_array


func parse_params_data(b: PackedByteArray) -> void:
	var reader := StreamPeerBuffer.new()
	reader.data_array = b
	artillery_controller.from_bytes(reader.get_var())
	var sc_count := reader.get_32()
	for i in sc_count:
		var sc_bytes: PackedByteArray = reader.get_var()
		if i < secondary_controller.sub_controllers.size():
			secondary_controller.sub_controllers[i].from_bytes(sc_bytes)
	var tc_bytes: PackedByteArray = reader.get_var()
	if torpedo_controller and not tc_bytes.is_empty():
		torpedo_controller.from_bytes(tc_bytes)
	var aa_bytes: PackedByteArray = reader.get_var()
	if aaa_controller and not aa_bytes.is_empty():
		aaa_controller.get_params().from_bytes(aa_bytes)
	concealment.from_bytes(reader.get_var())


## Held by the enemy through any channel: LOS, a hydro/radar ping, or aircraft
## overhead. What the bots key hiding behaviour on — a ship being pinged is just
## as shootable as one in sight, even with LOS broken.
func is_detected() -> bool:
	return visible_to_enemy or det_los or det_hydro or det_radar or det_air


func _det_flags() -> int:
	return (1 if det_los else 0) | (2 if det_hydro else 0) | (4 if det_radar else 0) | (8 if det_air else 0)

func _set_det_flags(f: int) -> void:
	det_los   = (f & 1) != 0
	det_hydro = (f & 2) != 0
	det_radar = (f & 4) != 0
	det_air   = (f & 8) != 0


## Serialise a passive-detection LKP update.  Uses current rotation.y (cosmetic)
## but the caller-supplied frozen position, an active flag, and a source byte
## (1 = Hydroacoustic Search, 2 = Radar, 3 = Air) so the client can set the right flag.
## `rot` is supplied by the server rather than read off this ship: for an
## unobserved contact it is the heading frozen at last observation, not the live
## one. See GameServer._lkp_marker_rotation().
func sync_ship_lkp(pos: Vector3, rot: float, active: bool, source: int = 1) -> PackedByteArray:
	var writer := StreamPeerBuffer.new()
	writer.put_float(rot)
	writer.put_float(pos.x)
	writer.put_float(pos.z)
	writer.put_u8(1 if active else 0)
	writer.put_u8(source)
	return writer.get_data_array()

## Received by a client when the server performs a hydro LKP update for this
## ship.  Updates position and heading so the minimap shows the new contact
## without making the ship visible in 3-D.
@rpc("authority", "unreliable_ordered", "call_remote", 5)
func sync_unspotted(b: PackedByteArray) -> void:
	if not initialized:
		return
	var reader := StreamPeerBuffer.new()
	reader.data_array = b
	var lkp_rot: float = reader.get_float()
	var lkp_x: float = reader.get_float()
	var lkp_z: float = reader.get_float()
	var _active: bool = reader.get_u8() == 1
	var _source: int = reader.get_u8()  # 1 = hydro, 2 = radar, 3 = air
	match _source:
		1: hydro_detected = _active
		2: radar_detected = _active
		3: air_detected = _active
	if not visible_to_enemy:
		rotation.y = lkp_rot
		global_position.x = lkp_x
		global_position.z = lkp_z
	client_positioned = true

@rpc("any_peer", "reliable")
func _hide():
	self.visible = false
	self.visible_to_enemy = false
	_net_initialized = false

## Seeded from the first part: merging into the default AABB() would pull in the origin.
func _grow_aabb(b: AABB) -> void:
	aabb = aabb.merge(b) if aabb.has_volume() else b

## Compute the transform from a descendant node to this ship's local space.
func _node_to_ship_transform(node: Node3D) -> Transform3D:
	var xform := node.transform
	var p: Node = node.get_parent()
	while p != self and p != null:
		xform = (p as Node3D).transform * xform
		p = p.get_parent()
	return xform

func enable_backface_collision_recursive(node: Node) -> void:
	var path: String = ""
	var n = node
	while n != self:
		path = n.name + "/" + path
		n = n.get_parent()
	path = path.rstrip("/")
	if armor_system.armor_data.has(path) and node is MeshInstance3D:
		var static_body: StaticBody3D = node.find_child("StaticBody3D", false)
		var collision_shape: CollisionShape3D = static_body.find_child("CollisionShape3D", false)
		static_body.remove_child(collision_shape)
		if collision_shape.shape is ConcavePolygonShape3D:
			collision_shape.shape.backface_collision = true
		static_body.queue_free()

		var armor_part = ArmorPart.new()
		armor_part.add_child(collision_shape)
		armor_part.collision_layer = 1 << 1
		armor_part.collision_mask = 0
		armor_part.armor_system = armor_system
		armor_part.armor_path = path
		armor_part.ship = self
		node.add_child(armor_part)
		armor_parts.append(armor_part)
		_grow_aabb(_node_to_ship_transform(node) * (node as MeshInstance3D).get_aabb())
		# static_body.collision_layer = 1 << 1
		# static_body.collision_mask = 0
		#if node.name == "Hull":
			#hull = armor_part
			#print("armor_part.collision_layer: ", armor_part.collision_layer)
			#print("armor_part.collision_mask: ", armor_part.collision_mask)
		#elif node.name == "Citadel":
			#citadel = armor_part
		var hp = $"Modules/HPManager" as HPManager
		if node.name.to_lower().contains("casemate"):
			armor_part.type = ArmorPart.Type.CASEMATE
			armor_part.hp_part = hp.casemate
		elif node.name.to_lower().contains("bow"):
			armor_part.type = ArmorPart.Type.BOW
			armor_part.hp_part = hp.bow
		elif node.name.to_lower().contains("stern"):
			armor_part.type = ArmorPart.Type.STERN
			armor_part.hp_part = hp.stern
		elif node.name.to_lower().contains("superstructure"):
			armor_part.type = ArmorPart.Type.SUPERSTRUCTURE
			armor_part.hp_part = hp.superstructure
			super_structure = node
		elif node.name.to_lower().contains("citadel"):
			armor_part.type = ArmorPart.Type.CITADEL
			self.citadel = armor_part

	# handle colonly type
	if armor_system.armor_data.has(path) and node is StaticBody3D:
		var collision_shape: CollisionShape3D = node.find_child("CollisionShape3D", false)
		if collision_shape.shape is ConcavePolygonShape3D:
			collision_shape.shape.backface_collision = true

		var armor_part = ArmorPart.new()
		armor_part.add_child(collision_shape)
		armor_part.collision_layer = 1 << 1
		armor_part.collision_mask = 0
		armor_part.armor_system = armor_system
		armor_part.armor_path = path
		armor_part.ship = self
		node.get_parent().add_child(armor_part)
		armor_parts.append(armor_part)
		_grow_aabb(_node_to_ship_transform(node) * (node as StaticBody3D).get_aabb())
		# node.collision_layer = 1 << 1
		# node.collision_mask = 0
		# if node.name == "Hull":
		# 	hull = armor_part
		# 	print("armor_part.collision_layer: ", armor_part.collision_layer)
		# 	print("armor_part.collision_mask: ", armor_part.collision_mask)
		# elif node.name == "Citadel":
		# 	citadel = armor_part
		if node.name.to_lower().contains("casemate"):
			armor_part.type = ArmorPart.Type.CASEMATE
		elif node.name.to_lower().contains("bow"):
			armor_part.type = ArmorPart.Type.BOW
		elif node.name.to_lower().contains("stern"):
			armor_part.type = ArmorPart.Type.STERN
		elif node.name.to_lower().contains("superstructure"):
			armor_part.type = ArmorPart.Type.SUPERSTRUCTURE
		elif node.name.to_lower().contains("citadel"):
			armor_part.type = ArmorPart.Type.CITADEL
			self.citadel = armor_part

	for child in node.get_children():
		enable_backface_collision_recursive(child)

func initialize_armor_system() -> void:
	"""Initialize the armor system by loading armor data from the GLB via ArmorRegistry."""
	var resolved_glb_path = resolve_glb_path(ship_model_glb_path)
	if resolved_glb_path.is_empty():
		print("   ❌ Invalid or missing GLB path: ", ship_model_glb_path)
		return

	armor_system = ArmorSystemV2.new()
	add_child(armor_system)

	var success = armor_system.load_from_glb(resolved_glb_path)
	if not success:
		print("   ❌ Failed to load armor data for: ", resolved_glb_path)

	enable_backface_collision_recursive(self)
	print("done")

func resolve_glb_path(path: String) -> String:
	"""Resolve GLB path from UID or direct path"""
	if path.is_empty():
		return ""

	# Check if it's a UID (starts with "uid://")
	if path.begins_with("uid://"):
		# Try to resolve the UID to actual path
		var resource = load(path)
		if resource != null:
			var resource_path = resource.resource_path
			if resource_path.ends_with(".glb"):
				# print("   📂 Resolved UID to path: ", resource_path)
				return resource_path
			else:
				# print("   ⚠️ UID resolved to non-GLB resource: ", resource_path)
				return ""
		else:
			print("   ❌ Failed to resolve UID: ", path)
			return ""

	# Direct path - validate it exists and is GLB
	if path.ends_with(".glb") and FileAccess.file_exists(path):
		return path
	else:
		print("   ❌ Invalid GLB path: ", path)
		return ""

## Replaces the simple box collider with a convex hull for more accurate physics collision.
## This allows proper ship-to-ship and ship-to-ground collision detection.
func _setup_hull_collision() -> void:
	print("🚢 Setting up hull collision...")

	# Find and remove existing box collision shape
	var existing_collision = get_node_or_null("CollisionShape3D")
	if existing_collision:
		existing_collision.queue_free()
		print("   Removed existing box collider")

	# Wait a frame for the node to be freed
	await get_tree().process_frame

	if use_segmented_hull:
		# Generate segmented hull for better accuracy
		var segments = HullCollisionGenerator.generate_segmented_hull_collision(self, use_mirror_symmetry)
		for segment in segments:
			add_child(segment)
			print("   Added segment: ", segment.name)
	else:
		# Generate single convex hull
		var hull_collision = HullCollisionGenerator.generate_hull_collision(self, false, use_mirror_symmetry)
		if hull_collision:
			add_child(hull_collision)
			# print("   Added hull collision shape")
		else:
			# Fallback to box-based hull if convex generation fails
			print("   ⚠️ Convex hull generation failed, using box approximation")
			var box_collision = HullCollisionGenerator.generate_box_hull_collision(self)
			if box_collision:
				add_child(box_collision)

	# Configure collision layers
	HullCollisionGenerator.configure_ship_collision(self)
	print("   ✅ Hull collision setup complete")




func get_armor_at_hit_point(hit_node: Node3D, face_index: int) -> int:
	"""Get armor thickness at a specific hit point"""
	if armor_system == null:
		return 0

	# Convert scene node to armor data path
	var node_path = armor_system.get_node_path_from_scene(hit_node, self.name)
	return armor_system.get_face_armor_thickness(node_path, face_index)

func calculate_damage_from_hit(hit_node: Node3D, face_index: int, shell_penetration: int) -> Dictionary:
	"""Calculate damage from a shell hit"""
	if armor_system == null:
		return {"penetrated": true, "damage_ratio": 1.0, "damage_type": "no_armor"}

	var node_path = armor_system.get_node_path_from_scene(hit_node, self.name)
	return armor_system.calculate_penetration_damage(node_path, face_index, shell_penetration)

@rpc("any_peer", "reliable")
func rpc_fire_prevention_setup() -> void:
	if fire_manager.fires.size() == 4:
		fire_manager.fires[1].position = (fire_manager.fires[1].position + fire_manager.fires[2].position) / 2.0
		fire_manager.fires.remove_at(2)
