## ShipMovementV4 on a bare RigidBody3D vs the navigator's Hull (ShipMotion.simulate) over one helm script.
## godot --headless --path . --server --fixed-fps 12 -s res://tools/motion_check.gd [-- --ram <wall angle deg>]
## --ram: a land wall 800 m ahead; the ship rams it, holds full ahead against it, then backs off.
extends SceneTree

const DT := 1.0 / 12.0
const LENGTH := 190.0
const BEAM := 20.0
const WALL_Z := -900.0
const WALL_DEPTH := 200.0
# [seconds, throttle level, rudder]
const OPEN := [[20, 4, 0.0], [15, 4, 1.0], [10, 2, -1.0], [10, -1, 0.5], [8, 4, -0.3], [12, 0, 1.0]]
const RAM := [[40, 4, 0.0], [15, 4, 0.0], [20, -1, 0.0]]

var body: RigidBody3D
var mover: Node
var mp: Resource
var ticks: Array = []
var wall := PackedFloat32Array()

func _initialize() -> void:
	var args := OS.get_cmdline_user_args()
	var ram := args.find("--ram")
	mp = load("res://src/movement/movement_params.gd").new()
	mp.max_speed_knots = 33.0
	mp.acceleration_time = 30.0
	mp.turning_circle_radius = 650.0
	mp.rudder_response_time = 8.0
	mp.turn_speed_loss = 0.4
	mp.slow_speed_turn_tightening = 0.8
	mp.dynamic_mod = mp
	var bs := GDScript.new()
	bs.source_code = "extends RigidBody3D\nvar last_contacts: Array[Dictionary] = []\nfunc _integrate_forces(state):\n\tlast_contacts.clear()\n\tfor i in state.get_contact_count():\n\t\tlast_contacts.append({\"point\": state.get_contact_local_position(i), \"collider\": state.get_contact_collider_object(i)})\n"
	bs.reload()
	body = RigidBody3D.new()
	body.set_script(bs)
	body.mass = 10000000.0
	body.collision_layer = 2
	body.collision_mask = 1
	var shape := CollisionShape3D.new()
	var box := BoxShape3D.new()
	box.size = Vector3(BEAM, 10, LENGTH)
	shape.shape = box
	body.add_child(shape)
	var holder := Node.new()
	body.add_child(holder)
	var src := GDScript.new()
	src.source_code = "extends \"res://src/movement/ShipMovementV4.gd\"\nfunc _ready():\n\tpass\n"
	src.reload()
	mover = Node.new()
	mover.set_script(src)
	holder.add_child(mover)
	if ram >= 0:
		var a := deg_to_rad(float(args[ram + 1]))
		var w := StaticBody3D.new()
		w.collision_layer = 1
		var ws := CollisionShape3D.new()
		var wb := BoxShape3D.new()
		wb.size = Vector3(4000, 40, WALL_DEPTH)
		ws.shape = wb
		w.add_child(ws)
		w.position = Vector3(0, 0, WALL_Z)
		w.rotation.y = a
		root.add_child(w)
		wall = PackedFloat32Array([0.0, WALL_Z, sin(a), cos(a), WALL_DEPTH * 0.5])
	root.add_child(body)
	body.contact_monitor = true
	body.max_contacts_reported = 4
	mover.ship = body
	mover.params = mp
	mover.ship_length = LENGTH
	mover.max_speed = mp.max_speed_knots * 0.514444 * mover.SHIP_SPEED_MODIFIER
	body.linear_damp = mover.BASE_DRAG
	body.angular_damp = 0.5
	body.angular_damp_mode = RigidBody3D.DAMP_MODE_REPLACE
	body.axis_lock_linear_y = true
	body.axis_lock_angular_x = true
	body.axis_lock_angular_z = true
	body.gravity_scale = 0.0
	for seg in (RAM if ram >= 0 else OPEN):
		for i in int(seg[0] / DT):
			ticks.append([seg[1], seg[2]])
	_run.call_deferred()

func _run() -> void:
	await physics_frame
	var settings: Array = mover.throttle_settings
	var inputs := PackedFloat32Array()
	for t in ticks:
		inputs.append(t[1])
		inputs.append(settings[t[0] + 1])
	var params := PackedFloat32Array([mover.max_speed, mp.turning_circle_radius, mp.rudder_response_time, mp.acceleration_time,
		mp.turn_speed_loss, mp.slow_speed_turn_tightening, LENGTH, mover.BASE_DRAG, BEAM])
	var pred: PackedFloat32Array = ShipMotion.simulate(params, PackedFloat32Array([0, 0, 0, 0, PI, 0, 0, 0]), inputs, wall, DT)
	var worst_pos := 0.0
	var worst_hdg := 0.0
	var worst_spd := 0.0
	var hits := [0, 0]
	var first := [-1.0, -1.0]
	for i in ticks.size():
		mover.set_movement_input([ticks[i][0], ticks[i][1]])
		await physics_frame
		var p := body.global_position
		var hdg: float = wrapf(body.rotation.y + PI, -PI, PI)
		var spd: float = body.linear_velocity.dot(-body.global_transform.basis.z)
		var q := 5 * i
		var d := Vector2(p.x, p.z).distance_to(Vector2(pred[q], pred[q + 1]))
		worst_pos = maxf(worst_pos, d)
		worst_hdg = maxf(worst_hdg, absf(wrapf(hdg - pred[q + 2], -PI, PI)))
		worst_spd = maxf(worst_spd, absf(spd - pred[q + 3]))
		for k in 2:
			var g: bool = mover.is_grounded if k == 0 else pred[q + 4] > 0.5
			if g:
				hits[k] += 1
				if first[k] < 0.0:
					first[k] = (i + 1) * DT
		if i % 60 == 59 or (wall.size() > 0 and (mover.is_grounded or pred[q + 4] > 0.5)):
			print("t=%5.2f game (%8.1f, %8.1f) hdg %6.1f spd %6.2f %s | hull (%8.1f, %8.1f) hdg %6.1f spd %6.2f %s | off %.2f m" % [
				(i + 1) * DT, p.x, p.z, rad_to_deg(hdg), spd, "G" if mover.is_grounded else " ",
				pred[q], pred[q + 1], rad_to_deg(pred[q + 2]), pred[q + 3], "G" if pred[q + 4] > 0.5 else " ", d])
	if wall.size() > 0:
		print("motion_check contacts: game %d ticks from %.2f s, hull %d ticks from %.2f s" % [hits[0], first[0], hits[1], first[1]])
	print("motion_check worst: pos %.3f m  heading %.4f deg  speed %.4f m/s over %.0f s" % [worst_pos, rad_to_deg(worst_hdg), worst_spd, ticks.size() * DT])
	quit()
