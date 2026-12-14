extends SceneTree

## Stance headings near land: the ship holds its station and turns its bow onto the stance heading without touching land.
##   "$GODOT" --headless --path . --script res://test/test_stance_heading.gd
## Each case also runs the old candidate list; the search must not do worse.

const RUN_S := 180.0
const STRIDE := 9
const HOLD_M := 400.0

# tcr, rudder_t, accel_t, decel_t, max_speed, reverse_ratio, length, beam, turn_loss, drag
const HULLS := {
	"cruiser": [650.0, 8.0, 30.0, 30.0, 34.0, 0.5, 190.0, 20.0, 0.4, 0.1],
	"battleship": [900.0, 16.0, 40.0, 40.0, 30.0, 0.5, 260.0, 38.0, 0.4, 0.1],
}
# start heading (deg, 0 = toward the wall), start speed fraction, stance heading (deg), astern stance
const CASES := {
	"turn_away": [0.0, 0.95, 180.0, false],
	"parallel": [0.0, 0.95, 90.0, false],
	"into": [0.0, 0.95, 0.0, false],
	"slow_turn": [0.0, 0.3, 180.0, false],
	"astern_off": [0.0, 0.0, 0.0, true],
	"astern_in": [180.0, 0.0, 180.0, true],
}
# Bow (or stern, astern_in) to wall, metres.
const GAPS := [200.0, 500.0]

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
	print("hull       case        gap  aligned_at  hold_err  touches  contact_s  emerg_s  | old: aligned_at hold_err touches contact_s emerg_s")
	for hull in HULLS:
		for c in CASES:
			for gap in GAPS:
				_case(hull, c, gap)
	print("FAIL %d" % _fails if _fails else "PASS")
	quit(1 if _fails else 0)


func _case(hull: String, c: String, gap: float) -> void:
	var p: Array = HULLS[hull]
	var cs: Array = CASES[c]
	_body.position = Vector3(0, 0, gap + p[6] * 0.5 + _shape.size.z * 0.5)
	var map := NavigationMap.new()
	map.set_bounds(-6000, -6000, 6000, 6000)
	map.set_cell_size(50.0)
	map.build_from_collision_shapes([_body] as Array[Node3D])
	var hpa := HpaGraph.new()
	hpa.build(map, 25.0, 16)
	var r := _drive(map, hpa, p, cs, true)
	var o := _drive(map, hpa, p, cs, false)
	var ok: bool = r.emerg_s == 0.0 and r.touches <= o.touches and (r.hold_err <= o.hold_err + 10.0 or r.hold_err < 15.0)
	if not ok:
		_fails += 1
	print("%-10s %-10s %4d  %10s  %8.1f  %7d  %9.1f  %7.1f  | %10s %8.1f %7d %9.1f %7.1f  %s" % [hull, c, gap, _s(r.aligned_at), r.hold_err,
		r.touches, r.contact_s, r.emerg_s, _s(o.aligned_at), o.hold_err, o.touches, o.contact_s, o.emerg_s, "ok" if ok else "FAIL"])


func _drive(map: NavigationMap, hpa: HpaGraph, p: Array, cs: Array, search: bool) -> Dictionary:
	var nav := ShipNavigator.new()
	nav.set_map(map)
	nav.set_hpa_graph(hpa)
	nav.set_ship_params(p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7], p[8], p[9])
	nav.set_allow_ram(true)
	nav.set_search_heading(search)
	var h0 := deg_to_rad(cs[0])
	var hs := deg_to_rad(cs[2])
	var astern: bool = cs[3]
	nav.navigate_to(Vector3.ZERO, hs, HOLD_M, 0.2618, 1.0, astern, not astern)
	var v: float = p[4] * cs[1]
	nav.set_state(Vector3.ZERO, Vector3(sin(h0), 0, cos(h0)) * v, h0, 0.0, 0.0, v, 1.0 / 12.0, cs[1])
	var trace := OS.get_environment("HDG_TRACE") == "1" and search
	var r := nav.drive_check(RUN_S, trace)
	var res := {aligned_at = INF, hold_err = 0.0, touches = 0, contact_s = 0.0, emerg_s = 0.0, drift = 0.0}
	var was_touching := false
	var dt := 1.0 / 12.0
	var n := r.size() / STRIDE
	var tail := 0
	for i in range(n):
		var o := i * STRIDE
		var t := (i + 1) * dt
		var err := absf(angle_difference(r[o + 2], hs))
		if trace and i % 12 == 11:
			print("  t=%5.1f pos=(%6.0f,%6.0f) hdg=%4.0f v=%5.1f g=%d rud=%5.2f thr=%d em=%d" % [t, r[o], r[o + 1],
				rad_to_deg(r[o + 2]), r[o + 3], r[o + 4], r[o + 5], r[o + 6], r[o + 8]])
		if not is_finite(res.aligned_at) and err < deg_to_rad(10):
			res.aligned_at = t
		if t > RUN_S - 60.0:
			res.hold_err += rad_to_deg(err)
			tail += 1
		if r[o + 4] > 0.5:
			res.contact_s += dt
			if not was_touching:
				res.touches += 1
		was_touching = r[o + 4] > 0.5
		if r[o + 8] > 0.5:
			res.emerg_s += dt
		res.drift = maxf(res.drift, Vector2(r[o], r[o + 1]).length())
	res.hold_err /= maxi(tail, 1)
	return res


func _s(t: float) -> String:
	return "%.1f" % t if is_finite(t) else "-"
