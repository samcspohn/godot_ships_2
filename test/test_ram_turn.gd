extends SceneTree

## Ram turn: a ship at speed with land close ahead and its destination astern or abeam runs bow-on into the wall,
## backs off turning and leaves toward the destination - only when it cannot turn short of the wall.
##   "$GODOT" --headless --path . --script res://test/test_ram_turn.gd

# Destination astern, and along the wall to port.
const DESTS := {"astern": Vector3(0, 0, -4000), "port": Vector3(-4000, 0, 0)}
const RUN_S := 240.0
const STRIDE := 9

# tcr, rudder_t, accel_t, decel_t, max_speed, reverse_ratio, length, beam, turn_loss, drag
const HULLS := {
	"cruiser": [650.0, 8.0, 30.0, 30.0, 34.0, 0.5, 190.0, 20.0, 0.4, 0.1],
	"battleship": [900.0, 16.0, 40.0, 40.0, 30.0, 0.5, 260.0, 38.0, 0.4, 0.1],
}
# Bow to wall, metres.
const GAPS := [200.0, 400.0, 700.0]

var _body: StaticBody3D
var _shape: BoxShape3D
var _fails := 0


func _init() -> void:
	_body = StaticBody3D.new()
	var cs := CollisionShape3D.new()
	_shape = BoxShape3D.new()
	_shape.size = Vector3(8000, 100, 1000)
	cs.shape = _shape
	_body.add_child(cs)
	root.add_child(_body)
	process_frame.connect(_run, CONNECT_ONE_SHOT)


func _run() -> void:
	print("hull       dest    gap  ram    ram_at  bow_on  contact_s  aligned_at  emerg_s  gain_m  | no-ram: contact_s aligned_at gain_m")
	for hull in HULLS:
		for dest in DESTS:
			for gap in GAPS:
				_case(hull, dest, gap)
	print("FAIL %d" % _fails if _fails else "PASS")
	quit(1 if _fails else 0)


func _case(hull: String, dest: String, gap: float) -> void:
	var p: Array = HULLS[hull]
	_body.position = Vector3(0, 0, gap + p[6] * 0.5 + _shape.size.z * 0.5)
	var map := NavigationMap.new()
	map.set_bounds(-6000, -6000, 6000, 6000)
	map.set_cell_size(50.0)
	map.build_from_collision_shapes([_body] as Array[Node3D])
	var hpa := HpaGraph.new()
	hpa.build(map, 25.0, 16)
	var on := _drive(map, hpa, p, DESTS[dest], true)
	var off := _drive(map, hpa, p, DESTS[dest], false)
	# Touching land only as a planned bow-on ram, and never where the no-ram run turned clear of it.
	var touch_ok: bool = on.contact_s == 0.0 or on.bounce_at >= 0.0 and on.bow_on and off.contact_s > 0.0
	var ok: bool = on.emerg_s == 0.0 and on.gain >= off.gain - 50.0 and touch_ok
	if not ok:
		_fails += 1
	print("%-10s %-6s %4d  %-5s  %6s  %6s  %9.1f  %10s  %7.1f  %6.0f  | %9.1f %10s %6.0f  %s" % [hull, dest, gap, on.bounce_at >= 0.0,
		_s(on.ram_at), on.bow_on, on.contact_s, _s(on.aligned_at), on.emerg_s, on.gain, off.contact_s, _s(off.aligned_at), off.gain,
		"ok" if ok else "FAIL"])


func _drive(map: NavigationMap, hpa: HpaGraph, p: Array, dest: Vector3, bounce: bool) -> Dictionary:
	var nav := ShipNavigator.new()
	nav.set_map(map)
	nav.set_hpa_graph(hpa)
	nav.set_ship_params(p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7], p[8], p[9])
	nav.set_allow_ram(bounce)
	nav.navigate_to(dest, atan2(dest.x, dest.z))
	var v: float = p[4] * 0.95
	nav.set_state(Vector3.ZERO, Vector3(0, 0, v), 0.0, 0.0, 0.0, v, 1.0 / 12.0, 1.0)
	var r := nav.drive_check(RUN_S, (OS.get_environment("RAM_TRACE") == "1" and bounce or OS.get_environment("RAM_TRACE") == "2"))
	var res := {bounce_at = -1.0, ram_at = INF, bow_on = false, contact_s = 0.0, aligned_at = INF, emerg_s = 0.0, gain = 0.0}
	var dt := 1.0 / 12.0
	for i in range(r.size() / STRIDE):
		var o := i * STRIDE
		var t := (i + 1) * dt
		var pos := Vector2(r[o], r[o + 1])
		var heading: float = r[o + 2]
		if (OS.get_environment("RAM_TRACE") == "1" and bounce or OS.get_environment("RAM_TRACE") == "2") and i % 12 == 11:
			print("  t=%5.1f pos=(%6.0f,%6.0f) hdg=%4.0f v=%5.1f g=%d rud=%5.2f thr=%d bnc=%d em=%d" % [t, pos.x, pos.y,
				rad_to_deg(heading), r[o + 3], r[o + 4], r[o + 5], r[o + 6], r[o + 7], r[o + 8]])
		if r[o + 7] > 0.5 and res.bounce_at < 0.0:
			res.bounce_at = t
		if r[o + 4] > 0.5:
			res.contact_s += dt
			if not is_finite(res.ram_at):
				res.ram_at = t
				res.bow_on = absf(cos(heading)) >= 0.6
		if r[o + 8] > 0.5:
			res.emerg_s += dt
		var to := Vector2(dest.x, dest.z) - pos
		if not is_finite(res.aligned_at) and r[o + 3] > 2.0 and absf(angle_difference(heading, atan2(to.x, to.y))) < deg_to_rad(20):
			res.aligned_at = t
	var n := r.size() / STRIDE
	if n > 0:
		var o := (n - 1) * STRIDE
		res.gain = Vector2(dest.x, dest.z).length() - Vector2(dest.x, dest.z).distance_to(Vector2(r[o], r[o + 1]))
	return res


func _s(t: float) -> String:
	return "%.1f" % t if is_finite(t) else "-"
