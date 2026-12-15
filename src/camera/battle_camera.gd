extends Camera3D

class_name BattleCamera
signal processed
# Ship to follow
@export var _ship: Ship
var follow_ship: Ship = null
var player_controller: PlayerController
#@export var ship_movement: ShipMovement
#@export var hp_manager: HPManager  # Add reference to hit points
@export var projectile_speed: float = 800.0 # Realistic speed for naval artillery (m/s)
@export var projectile_drag_coefficient: float = 0.0 # 380mm shell drag
@export var aim_assist_enabled: bool = true
@export var aim_assist_min_height: float = 15.0
@export var aim_assist_height_margin: float = 5.0
@export var aim_assist_blend_mult: float = 2.5
@export var aim_assist_stationary_speed: float = 2.0

# Camera mode
enum CameraMode {THIRD_PERSON, SNIPER, FREE_LOOK}
var last_non_free_look_mode: int = CameraMode.THIRD_PERSON
var current_mode: int = CameraMode.THIRD_PERSON
enum AimMode { SNIPER, AERIAL}
var current_aim_mode: int = AimMode.SNIPER

# Camera properties
var camera_offset: Vector3 = Vector3(0, 50, 0) # Height offset above ship
#var sniper_range: float = 1.0

# Target locking
var locked_target: Ship = null
var target_lock_enabled: bool = false
# Auto lock-on
@export var auto_lock_enabled: bool = true
@export var auto_lock_base_fraction: float = 0.02  # Zone half-extent at default_fov
@export var auto_lock_hysteresis_mult: float = 3.5  # Lock-off zone = lock-on zone * this
@export var auto_lock_delay: float = 0.25           # Seconds a candidate must stay in zone before locking
@export var auto_lock_ref_distance: float = 20000.0  # World distance at which zone is at base size
# @export var auto_lock_max_dist_scale: float = 5.0   # Maximum zone scale for very close targets
var _auto_lock_candidate: Ship = null
var _auto_lock_timer: float = 0.0

# Zoom properties - Scaled for a 250m ship
@export var min_zoom_distance: float = 7.0 # Close to the ship
@export var max_zoom_distance: float = 500.0 # Far enough to see full ship and surroundings
@export var zoom_speed: float = 20.0 # Faster zoom for large distances
@export var sniper_threshold: float = 7.0 # Enter sniper mode when closer than this
var current_zoom: float = 200.0 # Default zoom
var just_changed_mode: bool = false

# Sniper mode properties
@export var default_fov: float = 40.0
@export var min_fov: float = 2.0 # Very narrow for extreme distance aiming
@export var max_fov: float = 40.0 # Wide enough for general aiming
var last_fov: float = 10.0
@export var fov_zoom_speed: float = 0.07
var current_fov: float = default_fov

# Mouse settings
@export var mouse_sensitivity: float = 0.3
@export var invert_y: bool = false
var free_look: bool = false

# Target information
var time_to_target: float = 0.0
var distance_to_target: float = 0.0
var terrain_hit: bool = false
var penetration_power: float = 0.0
var aim_position: Vector3 = Vector3.ZERO
var max_range_reached: bool = false

# Ship status indicators
var ship_speed: float = 0.0

# Add these variables near the top with other variable declarations
var tracked_ships = {} # Dictionary to store ships and their UI elements
var ship_ui_elements = {} # Dictionary to store UI elements for each ship

# var aim: Node3D
var ui # Will be CameraUIScene instance
var third_person_view: ThirdPersonViewV2
var free_look_view: ThirdPersonViewV2
var sniper_view: AimView
var aerial_view: AerialView
var aviation_view: AviationView
var current_view: CameraView # Current active view
var last_view: CameraView # Last active view before switching to free look
var ray_exclude: Array = [] # Nodes to exclude from raycasting

# Zoom smoothing for Godot 4.5
var zoom_accumulator: float = 0.0
var zoom_smoothing: float = 1.0 # Adjust this value to control smoothing

var audio_listener: AudioListener3D

const SPECTATE_ZOOM: float = 3.0
var spectating: bool = false
var _spectate_team: int = -1
const FREE_SPEED: float = 400.0
var spectate_free: bool = false
var _free_rot: Vector2
var _free_vel: Vector3

func set_angle(angle: float):
	current_view.rot_h = angle

func _get_sniper_type_view() -> CameraView:
	if player_controller and player_controller.current_weapon_controller is AviationController:
		return aviation_view
	return sniper_view

# Swaps the active sniper-mode view between AimView and AviationView when the
# player switches armaments, preserving the current aim direction.
func _sync_sniper_view_for_weapon():
	if current_mode != CameraMode.SNIPER or current_aim_mode != AimMode.SNIPER:
		return
	var desired_view = _get_sniper_type_view()
	if current_view == desired_view:
		return

	var prev_h = current_view.rot_h + current_view.locked_rot_h
	var prev_v = current_view.rot_v + current_view.locked_rot_v
	if target_lock_enabled:
		desired_view.locked_ship = locked_target
		desired_view.set_vh(locked_target.global_position)
		desired_view.set_locked_rot_preserve(prev_h, prev_v)
	else:
		desired_view.set_vh(aim_position)
	current_view = desired_view
	transition_time = TRANSITION_DURATION

func recurs_collision_bodies(node: Node) -> Array:
	"""Recursively find all collision bodies in the node tree, excluding specified nodes."""
	var bodies = []
	if node is CollisionObject3D:
		bodies.append(node)
	for child in node.get_children():
		bodies += recurs_collision_bodies(child)
	return bodies

func _ready():
	# Initial setup
	current_fov = default_fov
	fov = current_fov
	audio_listener = get_node("AudioListener3D")

	# Register with Debug autoload
	if has_node("/root/Debug"):
		get_node("/root/Debug").register_camera(self)

	# Load the UI scene instead of creating it programmatically
	var ui_scene = preload("res://src/ui/camera_ui.tscn")
	ui = ui_scene.instantiate()
	ui.camera_controller = self
	ui.player_controller = player_controller
	add_child(ui)

	# # Setup gun reload bars after camera controller is assigned
	# ui.call_deferred("setup_gun_reload_bars")

	# Initialize UI for the ship after it's added to the scene tree
	if _ship:
		follow_ship = _ship
		ui.call_deferred("initialize_for_ship")

	third_person_view = ThirdPersonViewV2.new()
	third_person_view.ship = _ship
	third_person_view.follow_ship = follow_ship
	third_person_view.player_controller = player_controller

	free_look_view = ThirdPersonViewV2.new()
	free_look_view.ship = _ship
	free_look_view.follow_ship = follow_ship
	free_look_view.player_controller = player_controller

	sniper_view = AimView.new()
	sniper_view.ship = _ship
	sniper_view.follow_ship = follow_ship
	sniper_view.player_controller = player_controller

	aerial_view = AerialView.new()
	aerial_view.ship = _ship
	aerial_view.follow_ship = follow_ship
	aerial_view.player_controller = player_controller

	aviation_view = AviationView.new()
	aviation_view.ship = _ship
	aviation_view.follow_ship = follow_ship
	aviation_view.player_controller = player_controller

	get_parent().add_child(third_person_view)
	get_parent().add_child(free_look_view)
	get_parent().add_child(sniper_view)
	get_parent().add_child(aerial_view)
	get_parent().add_child(aviation_view)
	#get_tree().root.add_child(aim)
	current_view = third_person_view
	ProjectileManager.set_camera(self)
	TorpedoManager.camera = self
	# processed.connect(ProjectileManager.__process)
	# processed.connect(TorpedoManager.__process)
	# processed.connect(ui.__process)

	# Make sure we have necessary references
	if not _ship:
		push_error("ArtilleryCamera requires a _ship node!")
	# Capture mouse
	#Input.set_mouse_mode(Input.MOUSE_MODE_CAPTURED)

func _input(event):
	if spectating and _spectate_input(event):
		return
	# Handle mouse movement for rotation
	if event is InputEventMouseMotion:
		_handle_mouse_motion(event)

	# Handle zoom with mouse wheel
	elif event is InputEventMouseButton:
		if event.button_index == MOUSE_BUTTON_WHEEL_UP and event.pressed:
			zoom_accumulator -= zoom_speed
		elif event.button_index == MOUSE_BUTTON_WHEEL_DOWN and event.pressed:
			zoom_accumulator += zoom_speed
		elif event.pressed and event.button_index == MOUSE_BUTTON_MIDDLE and current_mode == CameraMode.SNIPER:
			var active_sniper_view = _get_sniper_type_view()
			if current_aim_mode == AimMode.SNIPER:
				current_aim_mode = AimMode.AERIAL
				if active_sniper_view != aviation_view: # zoom units are incompatible with aviation_view's ground distance
					aerial_view.current_zoom = active_sniper_view.current_zoom * aerial_view.zoom_mod
					aerial_view.current_fov = active_sniper_view.current_fov * aerial_view.zoom_mod
				if !target_lock_enabled:
					aerial_view.set_vh(aim_position)
				else:
					aerial_view.set_vh(locked_target.global_position)
					aerial_view.set_locked_rot(aim_position)
				current_view = aerial_view
			else:
				current_aim_mode = AimMode.SNIPER
				if active_sniper_view != aviation_view:
					active_sniper_view.current_zoom = aerial_view.current_zoom / aerial_view.zoom_mod
					active_sniper_view.current_fov = aerial_view.current_fov / aerial_view.zoom_mod
				if !target_lock_enabled:
					active_sniper_view.set_vh(aim_position)
				else:
					active_sniper_view.set_vh(locked_target.global_position)
					active_sniper_view.set_locked_rot(aim_position)
				current_view = active_sniper_view

	# Toggle camera mode with Shift key
	elif event is InputEventKey:
		if event.pressed and event.keycode == KEY_SHIFT:
			toggle_camera_mode()
		# Toggle target lock with X key
		if event.pressed and event.keycode == KEY_X:
			toggle_target_lock()
		# Set follow_ship to ship closest to screen center with Ctrl+J
		if event.pressed and event.keycode == KEY_J and event.ctrl_pressed:
			var closest_ship = find_ship_closest_to_screen_center()
			if closest_ship:
				follow_ship = closest_ship

	# if not free_look:
	# 	third_person_view.input(event)

var transition_time := 0.0
const TRANSITION_DURATION = 0.1
func _process(delta):
	if spectating:
		_spectate_tick()
		if spectate_free:
			_spectate_free_tick(delta)
			return
		if not is_instance_valid(follow_ship):
			return

	var cam_to_ship = self.global_transform.origin - follow_ship.global_transform.origin
	var cam_to_ship_normalized = cam_to_ship.normalized()
	var cam_to_ship_distance = cam_to_ship.length()

	# audio_listener.global_position = follow_ship.global_transform.origin + cam_to_ship_normalized * clamp(cam_to_ship_distance * 0.6, 80.0, 350.0)
	audio_listener.global_position = global_position

	# Apply accumulated zoom smoothly
	if abs(zoom_accumulator) > 0.01:
		var zoom_delta = zoom_accumulator * zoom_smoothing
		_zoom_camera(zoom_delta)
		zoom_accumulator -= zoom_delta
	# Update camera position and rotation
	if not spectating:
		_update_target_lock()
		_auto_update_target_lock(delta)
		_sync_sniper_view_for_weapon()

	# Update Debug autoload with current follow ship
	if has_node("/root/Debug"):
		get_node("/root/Debug").set_follow_ship(follow_ship, _ship)

	#if last_non_free_look_mode == CameraMode.THIRD_PERSON:
		#third_person_view._update_camera_transform()
	#else:
		#sniper_view._update_camera_transform()


	# Calculate ship speed
	if _ship:
		var velocity = _ship.linear_velocity
		ship_speed = velocity.length() * 1.94384 / ShipMovementV4.SHIP_SPEED_MODIFIER # Convert m/s to knots

	if Input.is_mouse_button_pressed(MOUSE_BUTTON_RIGHT):
		current_mode = CameraMode.FREE_LOOK
		if not free_look:
			if last_non_free_look_mode == CameraMode.THIRD_PERSON:
				last_view = third_person_view
				free_look_view.rot_h = third_person_view.rot_h + third_person_view.locked_rot_h
				free_look_view.rot_v = third_person_view.rot_v + third_person_view.locked_rot_v
			elif last_non_free_look_mode == CameraMode.SNIPER:
				if current_aim_mode == AimMode.AERIAL:
					last_view = aerial_view
					free_look_view.rot_h = aerial_view.rot_h + aerial_view.locked_rot_h
					free_look_view.rot_v = aerial_view.rot_v + aerial_view.locked_rot_v
				else:
					last_view = _get_sniper_type_view()
					if last_view == aviation_view:
						# aviation_view's camera sits out at the aim point, not near the
						# ship, so its rot_h/rot_v don't correspond to free_look_view's
						# ship-relative pitch/yaw. Derive free_look_view's rotation from
						# the same real-world aim point instead, same as every other
						# set_vh() call.
						free_look_view.set_vh(aviation_view.get_aim_point())
					else:
						free_look_view.rot_h = last_view.rot_h + last_view.locked_rot_h
						free_look_view.rot_v = last_view.rot_v + last_view.locked_rot_v
			transition_time = TRANSITION_DURATION
			current_view = free_look_view
		free_look = true
	else:
		current_mode = last_non_free_look_mode
		if last_view:
			transition_time = TRANSITION_DURATION
			current_view = last_view
			last_view = null
		free_look = false

	ui.locked_target = locked_target
	ui.target_lock_enabled = target_lock_enabled
	ui.aim_position = aim_position
	ui.ship_speed = ship_speed
	ui.distance_to_target = distance_to_target
	ui.time_to_target = time_to_target
	ui.terrain_hit = terrain_hit
	ui.penetration_power = penetration_power
	ui.max_range_reached = max_range_reached

	_update_camera_transform(delta)

	# self.make_current()
	#ProjectileManager1.__process(delta)
	processed.emit(delta)

func _physics_process(delta):
	if not spectating:
		_calculate_target_info()

func _zoom_camera(zoom_amount):
	current_view.zoom_camera(zoom_amount)



func _handle_mouse_motion(event):
	# Only handle mouse motion if captured
	if Input.get_mouse_mode() != Input.MOUSE_MODE_CAPTURED:
		return

	current_view.handle_mouse_event(event)


var _t = Time.get_unix_time_from_system()
func _print(m):
	if _t + 0.3 < Time.get_unix_time_from_system():
		print(m)

func _update_t():
	if _t + 0.3 < Time.get_unix_time_from_system():
		_t = Time.get_unix_time_from_system()

func calculate_ground_intersection(origin_position: Vector3, h_rad: float, v_rad: float) -> Vector3:
	#origin_position.y + 0.5
	# Create direction vector from angles
	var direction = Vector3(
		sin(h_rad), # x component
		sin(v_rad), # y component
		cos(h_rad) # z component
	).normalized()

	# If direction is parallel to ground or pointing up, no intersection
	if direction.y >= -0.0001:
		# Return a fallback position at maximum visible distance
		return origin_position + Vector3(sin(h_rad), 0, cos(h_rad)) * 10000.0

	# Calculate intersection parameter t using plane equation:
	# For plane at y=0: t = -origin.y / direction.y
	var t = - origin_position.y / direction.y

	# Calculate intersection point
	return origin_position + direction * t

func _get_angles_to_target(cam_pos, target_pos):
	# Calculate direction to target
	var direction_to_target = (target_pos - cam_pos).normalized()

	# Calculate base angle to target (without lerping for responsive movement)
	var target_angle_horizontal = atan2(direction_to_target.x, direction_to_target.z) + PI
	var target_distance = cam_pos.distance_to(target_pos)
	var height_diff = target_pos.y - cam_pos.y
	var target_angle_vertical = atan2(height_diff, sqrt(pow(direction_to_target.x, 2) + pow(direction_to_target.z, 2)) * target_distance)

	return [target_angle_horizontal, target_angle_vertical]


func _update_target_lock():
	var torpedo_active := player_controller.current_weapon_controller is TorpedoController
	if locked_target and not torpedo_active:
		if locked_target.global_position.distance_to(_ship.global_position) > player_controller.current_weapon_controller.get_max_range():
			_unlock_target()

	if target_lock_enabled and ((!torpedo_active and !locked_target.visible_to_enemy) or locked_target.health_controller.is_dead()):
		_unlock_target()

	if target_lock_enabled:
		third_person_view.set_vh(locked_target.global_position)
		sniper_view.set_vh(locked_target.global_position)
		aerial_view.set_vh(locked_target.global_position)
		aviation_view.set_vh(locked_target.global_position)

func _update_camera_transform(delta_time: float):
	if !_ship:
		return

	free_look_view.follow_ship = follow_ship
	third_person_view.follow_ship = follow_ship
	sniper_view.follow_ship = follow_ship
	aerial_view.follow_ship = follow_ship
	aviation_view.follow_ship = follow_ship

	free_look_view.update_transform()
	third_person_view.update_transform()
	sniper_view.update_transform()
	aerial_view.update_transform()
	aviation_view.update_transform()

	if transition_time <= 0.0:
		self.rotation = current_view.rotation
		self.global_position = current_view.global_position
		self.fov = current_view.current_fov
	else:
		var t = clamp(delta_time / transition_time, 0.0, 1.0)
		self.rotation.x = lerp_angle(self.rotation.x, current_view.rotation.x, t)
		self.rotation.y = lerp_angle(self.rotation.y, current_view.rotation.y, t)
		self.rotation.z = lerp_angle(self.rotation.z, current_view.rotation.z, t)
		self.global_position = lerp(self.global_position, current_view.global_position, t)
		self.fov = lerp(self.fov, current_view.current_fov, t)
		transition_time = clamp(transition_time - delta_time, 0.0, transition_time)

func get_angle_between_points(point1: Vector2, point2: Vector2, in_degrees: bool = false) -> float:
	# Calculate the difference between the points
	var delta_x = point2.x - point1.x
	var delta_y = point2.y - point1.y

	# Use atan2 to get the angle in radians
	var angle_rad = atan2(delta_y, delta_x)

	# Convert to degrees if requested
	if in_degrees:
		return rad_to_deg(angle_rad)
	else:
		return angle_rad




func set_camera_mode(mode):
	current_mode = mode

	_Debug.sphere(aim_position, 5)
	if mode == CameraMode.SNIPER:
		current_aim_mode = AimMode.SNIPER  # always enter sniper in aim view
		last_non_free_look_mode = CameraMode.SNIPER
		var active_sniper_view = _get_sniper_type_view()
		if target_lock_enabled:
			active_sniper_view.set_vh(locked_target.global_position)
			active_sniper_view.set_locked_rot(aim_position)
		else:
			active_sniper_view.set_vh(aim_position)
			aerial_view.set_vh(aim_position)  # pre-align aerial in case player toggles to it
		current_view = active_sniper_view

	elif mode == CameraMode.THIRD_PERSON:
		current_aim_mode = AimMode.SNIPER  # reset so next sniper entry starts in aim view
		last_non_free_look_mode = CameraMode.THIRD_PERSON
		if target_lock_enabled:
			third_person_view.set_vh(locked_target.global_position)
			third_person_view.set_locked_rot(aim_position)
		else:
			third_person_view.set_vh(aim_position)
		current_view = third_person_view

	transition_time = TRANSITION_DURATION
	_Debug.sphere.call_deferred(aim_position, 5, Color.GREEN)


func start_spectating(team_id: int) -> void:
	spectating = true
	_spectate_team = team_id
	if target_lock_enabled:
		_unlock_target()
	set_camera_mode(CameraMode.THIRD_PERSON)
	if ui != null:
		ui.crosshair_container.visible = false
		if ui.sniper_reticle != null:
			ui.sniper_reticle.visible = false
	_spectate_go_free()


func _spectate_go_free() -> void:
	spectate_free = true
	_free_rot = Vector2(rotation.x, rotation.y)
	_free_vel = Vector3.ZERO


func spectate_candidates() -> Array[Ship]:
	var out: Array[Ship] = []
	for s in get_node("/root/Server/GameWorld/Players").get_children():
		if s is Ship and s.is_alive() and (_spectate_team < 0 or s.team.team_id == _spectate_team):
			out.append(s)
	out.sort_custom(func(a: Ship, b: Ship) -> bool: return String(a.name) < String(b.name))
	return out


func spectate_cycle(step: int) -> void:
	var list := spectate_candidates()
	if list.is_empty():
		return
	var i := list.find(follow_ship)
	i = 0 if i < 0 and step > 0 else posmod(i + step, list.size())
	_spectate_follow(list[i])


func _spectate_follow(s: Ship) -> void:
	follow_ship = s
	spectate_free = false
	free_look = false
	last_view = null
	current_mode = CameraMode.THIRD_PERSON
	last_non_free_look_mode = CameraMode.THIRD_PERSON
	current_aim_mode = AimMode.SNIPER
	zoom_accumulator = 0.0
	third_person_view.current_zoom = SPECTATE_ZOOM
	third_person_view.rot_h = rotation.y
	third_person_view.rot_v = clampf(rotation.x, -0.5, 0.1)
	third_person_view.locked_rot_h = 0.0
	third_person_view.locked_rot_v = 0.0
	current_view = third_person_view
	transition_time = TRANSITION_DURATION * 3.0


func _spectate_tick() -> void:
	if spectate_free or (is_instance_valid(follow_ship) and follow_ship.is_alive()):
		return
	_spectate_go_free()


func _spectate_center() -> bool:
	var s = find_ship_closest_to_screen_center()
	if s == null or (_spectate_team >= 0 and s.team.team_id != _spectate_team):
		return false
	_spectate_follow(s)
	return true


# True = consumed; blocks sniper/lock/aim-mode input that needs a live own ship.
func _spectate_input(event: InputEvent) -> bool:
	if event is InputEventKey:
		if not event.pressed or event.echo:
			return true
		match event.keycode:
			KEY_C:
				spectate_cycle(-1 if event.shift_pressed else 1)
			KEY_SPACE:
				_spectate_center()
			KEY_F:
				if not spectate_free:
					_spectate_go_free()
				elif _spectate_center():
					pass
				elif is_instance_valid(follow_ship) and follow_ship.is_alive():
					_spectate_follow(follow_ship)
				else:
					spectate_cycle(1)
		return true
	if not spectate_free:
		return event is InputEventMouseButton and event.button_index == MOUSE_BUTTON_MIDDLE
	if event is InputEventMouseMotion and Input.get_mouse_mode() == Input.MOUSE_MODE_CAPTURED:
		_free_rot.y -= event.screen_relative.x * 0.003
		_free_rot.x = clampf(_free_rot.x - event.screen_relative.y * 0.003, -1.5, 1.5)
	return true


func _spectate_free_tick(delta: float) -> void:
	rotation = Vector3(_free_rot.x, _free_rot.y, 0.0)
	fov = default_fov
	var input := Vector3(
		float(Input.is_key_pressed(KEY_D)) - float(Input.is_key_pressed(KEY_A)),
		float(Input.is_key_pressed(KEY_E)) - float(Input.is_key_pressed(KEY_Q)),
		float(Input.is_key_pressed(KEY_S)) - float(Input.is_key_pressed(KEY_W)))
	var speed := FREE_SPEED * maxf(global_position.y / 200.0, 1.0)
	if Input.is_key_pressed(KEY_SHIFT):
		speed *= 4.0
	_free_vel = _free_vel.lerp(global_basis * input.limit_length(1.0) * speed, clampf(delta * 6.0, 0.0, 1.0))
	global_position += _free_vel * delta
	global_position.y = maxf(global_position.y, 5.0)
	audio_listener.global_position = global_position
	processed.emit(delta)


func toggle_camera_mode():
	if current_mode == CameraMode.THIRD_PERSON:
		set_camera_mode(CameraMode.SNIPER)
	else:
		set_camera_mode(CameraMode.THIRD_PERSON)

func _calculate_target_info():
	var aim = current_view if last_view == null else last_view
	var aim_direction: Vector3 = -aim.basis.z.normalized()
	var ray_origin: Vector3 = aim.global_position
	var ray_length: float = 200000.0

	if ray_exclude.size() == 0:
		ray_exclude = recurs_collision_bodies(_ship)
	var space_state = get_world_3d().direct_space_state

	if target_lock_enabled and locked_target and is_instance_valid(locked_target):
		var weapon_ctrl = player_controller.current_weapon_controller
		var gunnery_view := aim != aerial_view and aim != aviation_view
		var gunnery_weapon := not (weapon_ctrl is TorpedoController) and not (weapon_ctrl is AviationController)
		if aim_assist_enabled and gunnery_view and gunnery_weapon:
			aim_position = _aim_assist_locked_target(ray_origin, aim_direction, ray_length, weapon_ctrl, space_state)
		elif not gunnery_view or not gunnery_weapon:
			aim_position = _ray_water_or_far(ray_origin, aim_direction, ray_length)
		else:
			var ship_hit: Variant = _ray_locked_target(ray_origin, aim_direction, ray_length, space_state)
			if ship_hit != null:
				aim_position = ship_hit as Vector3
			else:
				aim_position = _ray_water_or_far(ray_origin, aim_direction, ray_length)
	else:
		# Unlocked: existing physics raycast against land/armor/water.
		var ray_params = PhysicsRayQueryParameters3D.new()
		ray_params.from = ray_origin
		ray_params.to = ray_origin + aim_direction * ray_length
		ray_params.collision_mask = 1 | (1 << 1) | (1 << 3) # land | armor | water
		ray_params.exclude = ray_exclude
		ray_params.collide_with_areas = true
		ray_params.collide_with_bodies = true

		var result = space_state.intersect_ray(ray_params)
		if result:
			aim_position = result.position
		else:
			aim_position = ray_origin + aim_direction * ray_length

	ui.minimap.aim_point = aim_position
	var dist = (aim_position - _ship.global_position)
	dist.y = 0.0
	distance_to_target = dist.length()

	player_controller.current_weapon_controller.set_aim_input(aim_position)
	var aim_data = player_controller.current_weapon_controller.get_aim_ui()
	terrain_hit = aim_data.terrain_hit
	penetration_power = aim_data.penetration_power
	time_to_target = aim_data.time_to_target


func _ray_water_plane(ray_origin: Vector3, ray_dir: Vector3) -> Variant:
	var water := Plane(Vector3.UP, 0.0)
	var p: Variant = water.intersects_ray(ray_origin, ray_dir)
	if p == null:
		return null
	if ((p as Vector3) - ray_origin).dot(ray_dir) <= 0.0:
		return null
	return p


func _ray_water_or_far(ray_origin: Vector3, ray_dir: Vector3, ray_length: float) -> Vector3:
	var p: Variant = _ray_water_plane(ray_origin, ray_dir)
	if p != null:
		return p as Vector3
	return ray_origin + ray_dir * ray_length

func _ray_locked_target(ray_origin: Vector3, ray_dir: Vector3, ray_length: float, space_state: PhysicsDirectSpaceState3D) -> Variant:
	var ray_params := PhysicsRayQueryParameters3D.new()
	ray_params.from = ray_origin
	ray_params.to = ray_origin + ray_dir * ray_length
	ray_params.collision_mask = (1 << 1) | (1 << 2)
	ray_params.exclude = ray_exclude
	ray_params.collide_with_areas = true
	ray_params.collide_with_bodies = true
	var result := space_state.intersect_ray(ray_params)
	if result and (result.collider == locked_target or (result.collider is ArmorPart and result.collider.ship == locked_target)):
		return result.position
	return null


func _compute_lead_position(target: Ship, shell: ShellParams, gun_pos: Vector3) -> Vector3:
	var target_pos := Vector3(target.global_position.x, 0.0, target.global_position.z)
	var target_vel := Vector3(target.linear_velocity.x, 0.0, target.linear_velocity.z)
	if target_vel.length_squared() < 0.0001:
		return target_pos

	var mult: float = ProjectileManager.get_shell_time_multiplier()
	var lead_result: Array = ProjectilePhysicsWithDragV2.calculate_leading_launch_vector(
		gun_pos,
		target_pos,
		target_vel / mult,
		shell
	)
	if lead_result[0] != null:
		var predicted := lead_result[2] as Vector3
		return Vector3(predicted.x, 0.0, predicted.z)
	return target_pos


func _aim_assist_locked_target(
	ray_origin: Vector3,
	ray_dir: Vector3,
	ray_length: float,
	weapon_ctrl,
	space_state: PhysicsDirectSpaceState3D
) -> Vector3:
	var water_hit: Variant = _ray_water_plane(ray_origin, ray_dir)
	var s_water: float = ((water_hit as Vector3) - ray_origin).length() if water_hit != null else INF

	var target_horiz_speed := Vector2(locked_target.linear_velocity.x, locked_target.linear_velocity.z).length()
	if target_horiz_speed < aim_assist_stationary_speed:
		var ship_hit: Variant = _ray_locked_target(ray_origin, ray_dir, ray_length, space_state)
		if ship_hit != null:
			var ship_pos_hit := ship_hit as Vector3
			if (ship_pos_hit - ray_origin).length() < s_water:
				return ship_pos_hit

	var gun_pos: Vector3 = _ship.global_position
	gun_pos.y += _ship.movement_controller.ship_draft * 0.5
	var shell := weapon_ctrl.get_shell_params() as ShellParams
	var lead_pos := _compute_lead_position(locked_target, shell, gun_pos)

	var to_lead := Vector3(lead_pos.x - gun_pos.x, 0.0, lead_pos.z - gun_pos.z)
	var to_lead_len := to_lead.length()
	if to_lead_len < 1.0:
		return water_hit as Vector3 if water_hit != null else ray_origin + ray_dir * ray_length

	var plane_normal := to_lead / to_lead_len
	var denom := ray_dir.dot(plane_normal)
	if denom <= 0.25:
		return water_hit as Vector3 if water_hit != null else ray_origin + ray_dir * ray_length

	var s_plane := (lead_pos - ray_origin).dot(plane_normal) / denom
	if s_plane <= 0.0 or s_water <= s_plane:
		return water_hit as Vector3 if water_hit != null else ray_origin + ray_dir * ray_length

	var plane_hit := ray_origin + ray_dir * s_plane
	var full_height := maxf(locked_target.get_aabb().end.y, aim_assist_min_height) + aim_assist_height_margin
	if plane_hit.y <= full_height:
		return plane_hit

	var blend_top := full_height * aim_assist_blend_mult
	var t := smoothstep(full_height, blend_top, plane_hit.y)
	var max_aim_dist := maxf(weapon_ctrl.get_max_range() * 1.2, s_plane)
	var s_fallback := minf(s_water, max_aim_dist) if water_hit != null else max_aim_dist
	return ray_origin + ray_dir * lerpf(s_plane, s_fallback, t)

func is_position_visible_on_screen(world_position):
	var camera = get_viewport().get_camera_3d()

	# Check if position is in front of camera
	var camera_direction = - camera.global_transform.basis.z.normalized()
	var to_position = (world_position - camera.global_position).normalized()
	if camera_direction.dot(to_position) <= 0:
		return false

	# Get screen position
	var screen_position = camera.unproject_position(world_position)

	# Check if position is on screen
	var viewport_rect = get_viewport().get_visible_rect()
	return viewport_rect.has_point(screen_position)


func _unlock_target():
	target_lock_enabled = false
	locked_target = null
	sniper_view.rot_h += sniper_view.locked_rot_h
	sniper_view.rot_v += sniper_view.locked_rot_v
	aerial_view.rot_h += aerial_view.locked_rot_h
	aerial_view.rot_v += aerial_view.locked_rot_v
	aviation_view.rot_h += aviation_view.locked_rot_h
	aviation_view.rot_v += aviation_view.locked_rot_v
	sniper_view.locked_rot_h = 0.0
	sniper_view.locked_rot_v = 0.0
	aerial_view.locked_rot_h = 0.0
	aerial_view.locked_rot_v = 0.0
	aviation_view.locked_rot_h = 0.0
	aviation_view.locked_rot_v = 0.0
	sniper_view.locked_ship = null
	aerial_view.locked_ship = null
	aviation_view.locked_ship = null
	third_person_view.rot_h += third_person_view.locked_rot_h
	third_person_view.rot_v += third_person_view.locked_rot_v
	third_person_view.locked_rot_h = 0.0
	third_person_view.locked_rot_v = 0.0
	third_person_view.locked_ship = null


func _lock_on_target(target: Ship):
	locked_target = target
	target_lock_enabled = true
	# Snapshot each view's rotation before set_vh overwrites it, then use the
	# exact inverse (old - new_base) to preserve the current view with no solver drift.
	var sv_h = sniper_view.rot_h; var sv_v = sniper_view.rot_v
	sniper_view.locked_ship = target
	sniper_view.set_vh(target.global_position)
	sniper_view.set_locked_rot_preserve(sv_h, sv_v)

	var av_h = aerial_view.rot_h; var av_v = aerial_view.rot_v
	aerial_view.locked_ship = target
	aerial_view.set_vh(target.global_position)
	aerial_view.set_locked_rot_preserve(av_h, av_v)

	var avi_h = aviation_view.rot_h; var avi_v = aviation_view.rot_v
	aviation_view.locked_ship = target
	aviation_view.set_vh(target.global_position)
	aviation_view.set_locked_rot_preserve(avi_h, avi_v)

	var tp_h = third_person_view.rot_h; var tp_v = third_person_view.rot_v
	third_person_view.locked_ship = target
	third_person_view.set_vh(target.global_position)
	third_person_view.set_locked_rot_preserve(tp_h, tp_v)


func toggle_target_lock():
	if target_lock_enabled:
		_unlock_target()
		return

	var closest_target = find_lockable_target()
	if closest_target:
		_lock_on_target(closest_target)


func _auto_update_target_lock(delta: float):
	if not auto_lock_enabled or current_mode == CameraMode.FREE_LOOK:
		return
	# During view transitions the camera is mid-lerp and the locked target may
	# temporarily project far from screen centre. Skip the unlock check only;
	# auto-lock acquisition is still fine to run.
	var in_transition := transition_time > 0.0

	var viewport_size = get_viewport().get_visible_rect().size
	var screen_center = viewport_size * 0.5

	# Scale lock-on zone inversely with FOV: smaller FOV = larger screen fraction.
	# aviation_view zooms by dollying the camera toward/away from the aim
	# point at a constant FOV instead of narrowing the FOV like every other
	# sniper view, so the FOV-based scale below is always 1.0 for it -
	# derive an equivalent scale from that dolly distance instead, so it
	# gets the same zoomed-in zone boost the other views do.
	var fov_scale: float
	if current_view == aviation_view:
		fov_scale = aviation_view.max_zoom_distance / max(aviation_view.current_zoom, aviation_view.min_zoom_distance)
	else:
		fov_scale = default_fov / max(fov, 1.0)
	var lock_on_frac = clamp(auto_lock_base_fraction * fov_scale, auto_lock_base_fraction, 0.85)
	var lock_on_half = viewport_size * lock_on_frac * 0.5
	# lock-off uses per-target distance scaling with auto_lock_hysteresis_mult applied (see below).

	# Auto-unlock any lock whose target has left the hysteresis zone.
	# Use the same distance scaling as lock-on so the lock-off zone matches
	# the zone in which the lock was acquired.
	var torpedo_active := player_controller.current_weapon_controller is TorpedoController
	if not in_transition and not torpedo_active and target_lock_enabled and locked_target and is_instance_valid(locked_target):
		var cam = get_viewport().get_camera_3d()
		var to_target = locked_target.global_position - global_position
		if to_target.dot(-global_basis.z) <= 0.0:
			_unlock_target()
		else:
			var world_dist = locked_target.global_position.distance_to(_ship.global_position)
			var dist_scale = auto_lock_ref_distance / max(world_dist, 1.0)
			var effective_lock_off_half = lock_on_half * dist_scale * auto_lock_hysteresis_mult
			var sp = cam.unproject_position(locked_target.global_position)
			var screen_delta = (sp - screen_center).abs()
			if screen_delta.x > effective_lock_off_half.x or screen_delta.y > effective_lock_off_half.y:
				_unlock_target()

	# Auto-lock: find the closest-to-center eligible target inside the lock-on zone.
	if not target_lock_enabled:
		var best_target: Ship = null
		var best_dist: float = INF
		var cam = get_viewport().get_camera_3d()

		var my_team_id = -1
		if _ship.team and _ship.team.has_method("get_team_info"):
			my_team_id = _ship.team.get_team_info()["team_id"]

		for ship in get_node("/root/Server/GameWorld/Players").get_children():
			if ship == _ship or not (ship is Ship):
				continue
			if not ship.health_controller.is_alive() or not ship.visible_to_enemy:
				continue
			if ship.global_position.distance_to(_ship.global_position) > player_controller.current_weapon_controller.get_max_range():
				continue
			var ship_team_id = -2
			if ship.team and ship.team.has_method("get_team_info"):
				ship_team_id = ship.team.get_team_info()["team_id"]
			if my_team_id == ship_team_id:
				continue
			# Scale zone inversely with world distance: closer ships occupy more screen space.
			var world_dist = ship.global_position.distance_to(_ship.global_position)
			var dist_scale = auto_lock_ref_distance / max(world_dist, 1.0)
			var effective_half = lock_on_half * dist_scale
			# At close range effective_half can exceed the viewport — allow off-screen targets.
			# Always reject targets behind the camera since unproject_position is undefined there.
			var to_ship = ship.global_position - global_position
			if to_ship.dot(-global_basis.z) <= 0.0:
				continue
			var covers_screen = effective_half.x >= viewport_size.x * 0.5 \
								and effective_half.y >= viewport_size.y * 0.5
			if not covers_screen and not is_position_visible_on_screen(ship.global_position):
				continue
			var sp = cam.unproject_position(ship.global_position)
			var screen_delta = (sp - screen_center).abs()
			if screen_delta.x > effective_half.x or screen_delta.y > effective_half.y:
				continue
			var dist = sp.distance_to(screen_center)
			if dist < best_dist:
				best_dist = dist
				best_target = ship

		if best_target != null and best_target == _auto_lock_candidate:
			_auto_lock_timer += delta
			if _auto_lock_timer >= auto_lock_delay:
				_lock_on_target(best_target)
				_auto_lock_candidate = null
				_auto_lock_timer = 0.0
		else:
			_auto_lock_candidate = best_target
			_auto_lock_timer = 0.0

func find_ship_closest_to_screen_center():
	# Find the ship closest to the center of the screen
	var ships = get_node("/root/Server/GameWorld/Players").get_children()
	var closest_ship = null
	var closest_distance = INF

	for ship in ships:
		if not (ship is Ship):
			continue
		if ship is Ship:
			if ship.health_controller.is_dead():
				continue

		# Check if ship is visible on screen
		if is_position_visible_on_screen(ship.global_position):
			var screen_pos = get_viewport().get_camera_3d().unproject_position(ship.global_position)
			var screen_center = get_viewport().get_visible_rect().size / 2.0
			var center_distance = screen_pos.distance_to(screen_center)

			if center_distance < closest_distance:
				closest_distance = center_distance
				closest_ship = ship

	return closest_ship

func find_lockable_target():
	# Find all ships in the scene
	var potential_targets = []
	var ships = get_node("/root/Server/GameWorld/Players").get_children()

	for ship in ships:
		# Skip the player's own ship
		if ship == _ship or not (ship is Ship):
			continue

		# Check if ship is in view and within reasonable range
		if is_position_visible_on_screen(ship.global_position):
			# Check if ship is an enemy (could use team logic here)
			var my_team_id = -1
			if _ship.team and _ship.team.has_method("get_team_info"):
				my_team_id = _ship.team.get_team_info()["team_id"]

			var ship_team_id = -2
			if ship.team and ship.team.has_method("get_team_info"):
				ship_team_id = ship.team.get_team_info()["team_id"]

			# Prioritize enemy ships
			if my_team_id != ship_team_id \
			and ship.health_controller.is_alive() \
			and ship.visible_to_enemy \
			and ship.global_position.distance_to(_ship.global_position) <= player_controller.current_weapon_controller.get_max_range():
				# Calculate screen position and center distance
				var screen_pos = get_viewport().get_camera_3d().unproject_position(ship.global_position)
				var screen_center = get_viewport().get_visible_rect().size / 2.0
				var center_distance = screen_pos.distance_to(screen_center)

				potential_targets.append({
					"ship": ship,
					"distance": center_distance,
					"world_distance": _ship.global_position.distance_to(ship.global_position)
				})

	# Find closest target to screen center
	var closest_target = null
	var closest_distance = INF

	for target in potential_targets:
		if target.distance < closest_distance:
			closest_target = target.ship
			closest_distance = target.distance

	return closest_target
