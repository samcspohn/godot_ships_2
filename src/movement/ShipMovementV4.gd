extends Node
class_name ShipMovementV4

const SHIP_SPEED_MODIFIER: float = 2.6 # display shows knots / modifier

var debug_log: bool = false

# All per-ship tunables live in MovementParams (Moddable). Assign a
# MovementParams subresource to `params` in the ship's .tscn.
@export var params: MovementParams

var max_speed: float = 15.0  # Maximum speed in m/s (derived at runtime from params)


# Ship control variables
var throttle_level: int = 0  # -1 = reverse, 0 = stop, 1-4 = forward speeds
var throttle_settings: Array = [-0.5, 0.0, 0.25, 0.5, 0.75, 1.0]  # reverse, stop, 1/4, 1/2, 3/4, full
var rudder_input: float = 0.0  # -1.0 to 1.0
var target_rudder: float = 0.0
## Scenario anchor: helm input ignored, guns unaffected.
var locked := false

# Internal state
# var current_speed: float = 0.0
# var target_speed: float = 0.0
var engine_power: float = 0.0
var ship: RigidBody3D

# For compatibility with systems that might need thrust vector data
var thrust_vector: Vector3 = Vector3.ZERO

# Collision detection
var collision_override_timer: float = 0.0
var collision_override_duration: float = 0.5  # How long to let physics take over after collision

var ship_length: float = 0.0
var ship_draft: float = 0.0
var ship_beam: float = 0.0
var ship_height: float = 0.0

# Roll state for smooth transitions
var current_turn_roll: float = 0.0  # Current roll induced by turning

# Grounded state - ship is touching land
var is_grounded: bool = false
var grounded_position: Variant = null
var grounded_island: Node3D = null

const BASE_DRAG: float = 0.1
# Helm, engine, turn and land-contact physics: ShipMotion (ships_core_rs src/ship/motion.rs), shared with the navigator.

# Vertical waterline spring — keeps the hull bound to y = 0 while allowing
# ~1m of vertical play (heave/bob). Critically-damped-ish so the ship
# settles without sustained oscillation but still feels alive.
#   y_natural_freq:  rad/s; ω² = k/m. ω≈3 → period ≈ 2.1s.
#   y_damping_ratio: ζ; 1.0 = critical. 0.6 leaves a little bounce.
const WATERLINE_SPRING_OMEGA: float = 3.0
const WATERLINE_SPRING_DAMPING: float = 0.6
enum __NavMode {
	NAV_MODE_IDLE,
	NAV_MODE_AVOID,
	NAV_MODE_FOLLOW,
	NAV_MODE_WAYPOINT,
	NAV_MODE_TARGET
}


func _ready() -> void:
	ship = $"../.." as RigidBody3D

	if ship == null:
		push_error("ShipMovementV4: Could not find RigidBody3D parent")
		return

	if params == null:
		push_error("ShipMovementV4: 'params' (MovementParams) is not set — assign a MovementParams subresource in the ship scene.")
		return
	params = params.instantiate(ship as Ship) as MovementParams

	_detect_ship_dimensions()

	# Set moderate damping to minimize unwanted physics effects without preventing top speed
	ship.linear_damp = BASE_DRAG
	# ship.angular_damp = 100 / (ship.mass * 1e-6) # convert to 1000 tons
	ship.angular_damp = 0.5

	var mat = PhysicsMaterial.new()
	mat.friction = 0.2
	# mat.bounce = -0.1
	ship.physics_material_override = mat
	# Vertical motion is controlled by a soft spring around y=0 (see
	# _apply_waterline_spring). Gravity stays on — the righting moment
	# code reads ship.get_gravity() to size its torques — and the spring
	# explicitly cancels gravity at y=0 so equilibrium sits on the waterline.
	ship.axis_lock_linear_y = false
	# ship.axis_lock_angular_z = true
	# ship.axis_lock_angular_y = true
	# ship.axis_lock_angular_x = true
	ship.angular_damp_mode = RigidBody3D.DAMP_MODE_REPLACE

	# Convert max speed from knots to m/s (live, reflects current dynamic_mod)
	max_speed = _p().max_speed_knots * 0.514444 * SHIP_SPEED_MODIFIER

	# Enable contact monitoring to use get_colliding_bodies()
	ship.contact_monitor = true
	ship.max_contacts_reported = 4

## Returns the effective (modded) movement parameters.
func _p() -> MovementParams:
	return params.dynamic_mod as MovementParams

func get_params() -> MovementParams:
	return params.dynamic_mod as MovementParams

func get_base_params() -> MovementParams:
	return params.base as MovementParams

func _detect_ship_dimensions() -> void:
	var hull_aabb: AABB = AABB()
	var found_aabb: bool = false

	# Check if parent has aabb property (Ship class)
	if ship and ship.get("aabb") != null:
		hull_aabb = ship.aabb
		if hull_aabb.size != Vector3.ZERO:
			found_aabb = true

	# Fallback: search for hull meshes and calculate AABB
	if not found_aabb:
		hull_aabb = _calculate_hull_aabb_from_meshes(ship)
		if hull_aabb.size != Vector3.ZERO:
			found_aabb = true

	if found_aabb:
		ship_length = hull_aabb.size.z
		ship_beam = hull_aabb.size.x
		ship_height = hull_aabb.size.y
		# Draft is distance from origin (waterline) to bottom of hull
		ship_draft = -hull_aabb.position.y

		print("ShipMovementV4: Length=%.1f, Beam=%.1f, Height=%.1f, Draft=%.1f" % [ship_length, ship_beam, ship_height, ship_draft])
	else:
		push_warning("ShipMovementV4: Could not detect ship dimensions, using defaults")

func get_contacts() -> Array[Dictionary]:
	return ship.last_contacts if ship else []

# Land contact for ShipMotion: the planar push direction while touching land.
var _land_away: Vector2 = Vector2.ZERO

func _check_land_collision() -> bool:
	for dict in get_contacts():
		var body = dict["collider"]
		if body.collision_layer & 1:
			var away: Vector3 = ship.position - dict["point"]
			_land_away = Vector2(away.x, away.z)
			grounded_position = dict["point"]
			grounded_island = dict["collider"]
			return true
	grounded_position = null
	grounded_island = null
	return false

func _calculate_hull_aabb_from_meshes(root: Node) -> AABB:
	var result: Dictionary = {"aabb": AABB(), "found": false}
	_collect_mesh_aabb_recursive(root, result)
	return result["aabb"]

func _collect_mesh_aabb_recursive(node: Node, result: Dictionary) -> void:
	var node_name_lower = node.name.to_lower()
	var is_hull_mesh = (
		node_name_lower.contains("hull") or
		node_name_lower.contains("bow") or
		node_name_lower.contains("stern") or
		node_name_lower.contains("casemate") or
		node_name_lower.contains("citadel")
	)
	if node is MeshInstance3D and is_hull_mesh and not node.get_children().any(func(c): return c is ArmorPart):
		var mesh_instance = node as MeshInstance3D
		var mesh_aabb = mesh_instance.get_aabb()
		var transformed_aabb = mesh_instance.transform * mesh_aabb

		if not result["found"]:
			result["aabb"] = transformed_aabb
			result["found"] = true
		else:
			result["aabb"] = result["aabb"].merge(transformed_aabb)

	for child in node.get_children():
		_collect_mesh_aabb_recursive(child, result)

func set_movement_input(input_array: Array) -> void:
	# Expect [throttle, rudder]
	if input_array.size() >= 2 and not locked:
		throttle_level = clamp(int(input_array[0]), -1, 4)
		target_rudder = clamp(float(input_array[1]), -1.0, 1.0)



func _physics_process(delta: float) -> void:
	if !(_Utils.authority()):
		return
	# ship.angular_damp = 0.3

	var touching := _check_land_collision()
	max_speed = _p().max_speed_knots * 0.514444 * SHIP_SPEED_MODIFIER

	_apply_righting_moment(delta)
	_apply_waterline_spring(delta)

	var forward = -ship.global_transform.basis.z.normalized()
	var current_speed: float = clamp(ship.linear_velocity.dot(forward), -max_speed, max_speed)
	var right = ship.global_transform.basis.x
	var p := _p()
	var out: PackedFloat32Array = ShipMotion.step(
		PackedFloat32Array([max_speed, p.turning_circle_radius, p.rudder_response_time, p.acceleration_time,
			p.turn_speed_loss, p.slow_speed_turn_tightening, ship_length, BASE_DRAG]),
		Vector3(rudder_input, engine_power, 1.0 if is_grounded else 0.0),
		Vector2(forward.x, forward.z), Vector2(ship.linear_velocity.x, ship.linear_velocity.z),
		target_rudder, throttle_settings[throttle_level + 1], touching, _land_away, delta)
	rudder_input = out[0]
	engine_power = out[1]
	is_grounded = out[2] > 0.5
	if out[3] > 0.5:
		var av: Vector3 = ship.angular_velocity
		av.y = out[4]
		ship.angular_velocity = av
	ship.linear_damp = BASE_DRAG * out[7]
	ship.apply_central_force(Vector3(out[5], 0.0, out[6]) * ship.mass)
	if touching:
		ship.apply_central_impulse(Vector3(out[8], 0.0, out[9]) * ship.mass)

	# Apply turn-induced roll
	_apply_turn_roll(delta, current_speed, right)

	ship.rotation.z = clamp(ship.rotation.z, -deg_to_rad(_p().max_turn_roll_angle + 2.0), deg_to_rad(_p().max_turn_roll_angle + 2.0))
	ship.rotation.x = clamp(ship.rotation.x, -deg_to_rad(0), deg_to_rad(0))

	if debug_log and ship.name == "player" and Engine.get_physics_frames() % 16 == 0:
		print("Ship 1 Debug Info:")
		print("Current Speed:", get_current_speed_kmh(), "km/h")
		print("Current Speed (Knots):", get_current_speed_knots(), "knots")
		print("Actual Turning Radius:", get_actual_turning_radius(), "m")
		print("Throttle Percentage:", get_throttle_percentage(), "%")

# Utility functions for debugging and external access
func get_current_speed_kmh() -> float:
	return ship.linear_velocity.length() * 3.6

func get_current_speed_ms() -> float:
	return ship.linear_velocity.length()

func get_current_speed_knots() -> float:
	return ship.linear_velocity.length() * 1.9444

func get_actual_turning_radius() -> float:
	# Calculate the actual turning radius based on current speed and angular velocity
	if abs(ship.angular_velocity.y) < 0.001:
		return 0.0  # Not turning
	return abs(ship.linear_velocity.length()) / abs(ship.angular_velocity.y)

func get_throttle_percentage() -> float:
	if throttle_level >= -1 and throttle_level <= 4:
		return throttle_settings[throttle_level + 1] * 100.0
	return 0.0


## Applies anisotropic drag - ships resist sideways motion much more than forward motion
## because the hull is long and narrow. This prevents excessive drift during turns.
func _apply_hull_drag(_delta: float) -> void:
	var forward = -ship.global_transform.basis.z.normalized()
	var flat_right = forward.cross(Vector3.UP).normalized()

	# Decompose velocity into forward and lateral components
	var velocity = ship.linear_velocity
	var _forward_speed = velocity.dot(forward)
	var lateral_speed = velocity.dot(flat_right)

	# Apply extra drag force only to the lateral (sideways) component
	# The base linear_damp already handles uniform drag, so we add the difference
	# F_drag = -lateral_drag_multiplier * linear_damp * lateral_velocity
	var extra_lateral_drag = _p().lateral_drag_multiplier * ship.linear_damp
	var lateral_drag_force = -flat_right * lateral_speed * extra_lateral_drag * ship.mass
	ship.apply_central_force(lateral_drag_force)

## Applies a righting moment to keep the ship upright (simulates metacentric stability)
func _apply_righting_moment(_delta: float) -> void:
	var current_up = ship.global_transform.basis.y
	var target_up = Vector3.UP
	var current_forward = -ship.global_transform.basis.z

	# Calculate roll angle (rotation around forward axis)
	var right_vector = current_forward.cross(Vector3.UP).normalized()
	var roll_angle = asin(clampf(current_up.dot(right_vector), -1.0, 1.0))

	# Calculate pitch angle (rotation around right axis)
	var pitch_angle = asin(clampf(-current_forward.dot(Vector3.UP), -1.0, 1.0))

	# Get local angular velocity components
	var local_angular_vel = ship.global_transform.basis.inverse() * ship.angular_velocity

	# Righting torque for roll (around local Z axis, which is forward)
	# This simulates the metacentric righting moment: GZ * displacement * g
	var roll_righting_torque = -roll_angle * _p().righting_strength * ship.mass * abs(ship.get_gravity().y)
	roll_righting_torque -= local_angular_vel.z * _p().righting_damping * ship.mass

	# Righting torque for pitch (around local X axis)
	var pitch_righting_torque = pitch_angle * _p().pitch_righting_strength * ship.mass * abs(ship.get_gravity().y) * ship_length / 2.0
	pitch_righting_torque -= local_angular_vel.x * _p().righting_damping * ship.mass

	# Apply torques in world space
	var world_roll_torque = current_forward * roll_righting_torque
	var world_pitch_torque = ship.global_transform.basis.x * pitch_righting_torque

	ship.apply_torque(world_roll_torque + world_pitch_torque)


## Applies roll induced by turning (ships lean outward due to centrifugal force)
func _apply_turn_roll(delta: float, current_speed: float, right: Vector3) -> void:
	# Calculate target roll based on turn rate and speed
	# Ships lean OUTWARD (away from turn) due to centrifugal force on the superstructure
	# The faster and tighter the turn, the more roll
	var speed_factor = clampf(current_speed / max_speed, 0.0, 1.0)
	var target_roll_deg = -rudder_input * _p().max_turn_roll_angle * speed_factor

	# Smooth transition to target roll
	current_turn_roll = move_toward(current_turn_roll, target_roll_deg, delta * _p().max_turn_roll_angle / _p().roll_response_time)

	# Apply as a torque that fights against the righting moment
	# This creates a dynamic equilibrium where the ship settles at an angle during turns
	var roll_rad = deg_to_rad(current_turn_roll)
	var forward = -ship.global_transform.basis.z

	# Apply torque around the forward axis to induce roll
	var turn_roll_torque = forward * roll_rad * _p().righting_strength * ship.mass * abs(ship.get_gravity().y) * 0.5
	ship.apply_torque(turn_roll_torque)


## Damped vertical spring binding the hull's COM to y = 0.
## Allows ~1m of heave while preventing drift away from the waterline.
## F = m * (-ω² * y - 2ζω * vy)
func _apply_waterline_spring(_delta: float) -> void:
	var y: float = ship.global_position.y
	var vy: float = ship.linear_velocity.y
	var k_per_mass: float = WATERLINE_SPRING_OMEGA * WATERLINE_SPRING_OMEGA
	var c_per_mass: float = 2.0 * WATERLINE_SPRING_DAMPING * WATERLINE_SPRING_OMEGA
	# Spring + damper, plus an explicit gravity cancellation so the
	# equilibrium point of the spring is exactly y = 0 (not g/ω² below it).
	var fy: float = ship.mass * (-k_per_mass * y - c_per_mass * vy)
	var gravity_cancel: Vector3 = -ship.get_gravity() * ship.mass
	ship.apply_central_force(Vector3.UP * fy + gravity_cancel)
