class_name GunneryBake
extends Node3D

## Offline bake of BotGunnery lattices:
##   make bake                       (all hulls under assets/Ships, skipping up-to-date)
##   make bake ARGS="--force Yamato"   (or res://assets/Ships/Yamato.tscn)
##   ARGS may add --threads=N and --no-smt.
##
## One process, one native call for every stale hull's buckets; each hull still
## gets a staging file so unchanged hulls are merged without re-baking.
##
## Runs inside one physics frame: headless boots get exactly one.

const SHIPS_DIR := "res://assets/Ships"
const STAGE_DIR := "user://gunnery_stage"
const COARSE_PENS := [30, 60, 100, 150, 200, 260, 330, 420, 520, 650, 800, 1000, 1300, 1700]
const BISECT_MM: float = 2.0
const HULL_SPACING_M: float = 3000.0
const RANGE_STEP_M: float = 250.0

## Survey space for the probe rig's live walks: the target's broadphase box and
## nothing else. The bake itself does not use it.
static var _survey_space: RID = RID()
static var _survey_obbs: Dictionary = {}
static var _survey_shapes: Array = []

var _hulls: Array = []
var _to_bake: Array = []
var _force: bool = false
var _smt: bool = true
var _threads: int = 0
var _t_loaded: int = 0
var _done: bool = false
var _t0: int = Time.get_ticks_msec()


func _ready() -> void:
	var paths: Array = []
	for a in OS.get_cmdline_user_args():
		if a == "--force":
			_force = true
		elif a == "--no-smt":
			_smt = false
		elif a.begins_with("--threads="):
			_threads = int(a.get_slice("=", 1))
		elif a == "--merge":
			_done = true
			merge()
			get_tree().quit()
			return
		else:
			var resolved := ShipDirectory.resolve_scene_path(String(a))
			if not resolved.is_empty():
				paths.append(resolved)
	# Every hull is loaded so the reference shell and speeds do not depend on
	# which hulls are being baked; only `paths` are written.
	var all := _all_hull_scenes()
	for p in all:
		var ship := _spawn(p, Vector3(_hulls.size() * HULL_SPACING_M, 0.0, 0.0))
		if ship != null:
			_hulls.append(ship)
			if paths.is_empty() or paths.has(p):
				_to_bake.append(ship)
	_t_loaded = Time.get_ticks_msec()
	set_physics_process(true)


func _spawn(path: String, at: Vector3) -> Ship:
	var ps = load(path)
	if ps == null or not (ps is PackedScene):
		return null
	var inst = (ps as PackedScene).instantiate()
	if not (inst is Ship):
		inst.free()
		return null
	add_child(inst)
	inst.freeze = true
	inst.global_position = at
	inst.set_physics_process(false)
	return inst


static func _all_hull_scenes() -> Array:
	var loop := Engine.get_main_loop()
	if loop is SceneTree:
		var reg := (loop as SceneTree).root.get_node_or_null("ShipDirectory")
		if reg != null:
			var reg_paths: Array = reg.get_all_scene_paths()
			reg_paths.sort()
			return reg_paths
	var out: Array = []
	var dir := DirAccess.open(SHIPS_DIR)
	if dir == null:
		return out
	for f in dir.get_files():
		if f.ends_with(".tscn"):
			out.append(SHIPS_DIR + "/" + f)
	out.sort()
	return out


func _physics_process(_delta: float) -> void:
	if _done:
		return
	_done = true
	if _hulls.is_empty():
		print("bake: no hull scenes")
		get_tree().quit(1)
		return
	for h in _hulls:
		_force_turrets(h)
	var shells := _collect_shells()
	var ref := _reference_shell(shells)
	if ref == null:
		print("bake: no AP shell to use as reference")
		get_tree().quit(1)
		return
	var v_ref := _reference_speeds(shells)
	var om_max: float = 0.0
	for sh in shells:
		if (sh as ShellParams).type == ShellParams.ShellType.AP:
			om_max = maxf(om_max, float(sh.overmatch))
	print("bake: %d hulls, %d shells, reference %.0fmm %.0fkg, descent buckets %d" % [
		_hulls.size(), shells.size(), ref.caliber, ref.mass, v_ref.size()])
	var cols: PackedStringArray = []
	for i in v_ref.size():
		cols.append("%.1fdeg:%.0f" % [GunneryModel.descent_center(i), v_ref[i]])
	print("bake: reference speeds " + " ".join(cols))
	print("bake: hulls loaded at %.1f s" % ((_t_loaded - _t0) / 1000.0))
	_bounce_classes = bounce_classes(shells)
	print("bake: bounce classes %s deg" % [Array(_bounce_classes).map(func(x): return snappedf(rad_to_deg(x), 0.1))])
	_bake_all(_to_bake, ref, v_ref, om_max)
	merge()
	print("bake: done in %.1f s" % ((Time.get_ticks_msec() - _t0) / 1000.0))
	get_tree().quit()


## Turret armour is set up deferred, which never runs in a one-frame boot.
static func _force_turrets(n: Node) -> void:
	if n is Turret and (n as Turret).armor_system == null:
		(n as Turret).initialize_armor_system()
	for c in n.get_children():
		_force_turrets(c)


## Every shell aboard the loaded hulls; main-battery shells first.
func _collect_shells() -> Array:
	var seen := {}
	var out: Array = []
	for main in [true, false]:
		for h in _hulls:
			var params: Array = []
			if main and h.artillery_controller != null:
				params.append(h.artillery_controller.get_params())
			if not main and h.secondary_controller != null:
				for sc in h.secondary_controller.sub_controllers:
					params.append(sc.get_params())
			for gp in params:
				if gp == null:
					continue
				for sh in [gp.shell1, gp.shell2]:
					if sh != null and not seen.has(sh.get_instance_id()):
						seen[sh.get_instance_id()] = true
						sh.set_meta("bake_main", main)
						out.append(sh)
	return out


var _bounce_classes := PackedFloat32Array()

## Every AP shell's auto_bounce, distinct, ascending: the classes each profile is swept at.
static func bounce_classes(shells: Array) -> PackedFloat32Array:
	var out := PackedFloat32Array()
	for sh in shells:
		if (sh as ShellParams).type != ShellParams.ShellType.AP:
			continue
		var a: float = sh.auto_bounce
		if not Array(out).any(func(x): return absf(x - a) < 0.001):
			out.append(a)
	out.sort()
	return out


## The main-battery AP shell of median calibre: its T/D deflection and fuse
## stand in for every shell.
static func _reference_shell(shells: Array) -> ShellParams:
	var ap: Array = []
	for sh in shells:
		if (sh as ShellParams).type == ShellParams.ShellType.AP and sh.caliber > 0.0 \
				and sh.get_meta("bake_main", false):
			ap.append(sh)
	if ap.is_empty():
		for sh in shells:
			if (sh as ShellParams).type == ShellParams.ShellType.AP and sh.caliber > 0.0:
				ap.append(sh)
	if ap.is_empty():
		return null
	ap.sort_custom(func(a, b): return a.caliber < b.caliber)
	return ap[ap.size() / 2]


## Median striking speed per descent bucket over every shell's real trajectory.
static func _reference_speeds(shells: Array) -> PackedFloat32Array:
	var edges := GunneryModel.descent_edges()
	var samples: Array = []
	for i in edges.size():
		samples.append([])
	for sh in shells:
		var r: float = RANGE_STEP_M
		while r <= GunneryModel.RANGE_TOP_M:
			var l: Array = ProjectilePhysicsWithDragV2.calculate_launch_vector(
				Vector3(0.0, GunneryModel.GUN_HEIGHT_M, 0.0), Vector3(r, 0.0, 0.0), sh)
			if l.is_empty() or not l[0]:
				break
			var v: Vector3 = ProjectilePhysicsWithDragV2.calculate_velocity_at_time(l[0], l[1], sh)
			var di := GunneryModel.descent_index(rad_to_deg(atan2(-v.y, Vector2(v.x, v.z).length())))
			if di >= 0:
				samples[di].append(v.length())
			r += RANGE_STEP_M
	var out := PackedFloat32Array()
	out.resize(edges.size())
	for i in edges.size():
		var s: Array = samples[i]
		if s.is_empty():
			out[i] = -1.0
			continue
		s.sort()
		out[i] = s[s.size() / 2]
	for i in edges.size():
		if out[i] > 0.0:
			continue
		var best := -1.0
		var best_d := 1 << 30
		for j in edges.size():
			if out[j] > 0.0 and absi(j - i) < best_d:
				best_d = absi(j - i)
				best = out[j]
		out[i] = best if best > 0.0 else 500.0
	return out


static func stage_path(scene_path: String) -> String:
	return "%s/%s.bin" % [STAGE_DIR, scene_path.md5_text()]


## A stage file holds the hull's blob ALREADY compressed, so merging never
## recompresses an unchanged hull: `store_var(header) | compressed blob`.
static func _read_stage(path: String) -> Dictionary:
	var f := FileAccess.open(path, FileAccess.READ)
	if f == null:
		return {}
	var h = f.get_var()
	if not (h is Dictionary) or int(h.get("version", -1)) != BotGunnery.SOLVER_VERSION:
		return {}
	h["data"] = f.get_buffer(f.get_length() - f.get_position())
	return h if h["data"].size() == int(h.get("csize", -1)) else {}


static func _write_stage(path: String, table: Dictionary) -> bool:
	var e := GunneryDb.pack(table)
	var f := FileAccess.open(path, FileAccess.WRITE)
	if f == null:
		return false
	f.store_var({"version": BotGunnery.SOLVER_VERSION, "hull": String(table["hull"]),
		"md5": String(e["md5"]), "rsize": int(e["rsize"]), "csize": (e["data"] as PackedByteArray).size()})
	f.store_buffer(e["data"])
	f.close()
	return true


static func _up_to_date(path: String, md5: String) -> bool:
	var h := _read_stage(path)
	return not h.is_empty() and String(h.get("md5", "")) == md5


## Pack every staged hull into the single db. Stale-version stages are dropped.
static func merge() -> void:
	DirAccess.make_dir_recursive_absolute(STAGE_DIR)
	var dir := DirAccess.open(STAGE_DIR)
	var entries := {}
	if dir != null:
		var files := dir.get_files()
		files.sort()
		for f in files:
			if not f.ends_with(".bin"):
				continue
			var h := _read_stage("%s/%s" % [STAGE_DIR, f])
			if not h.is_empty():
				entries[String(h["hull"])] = h
	if entries.is_empty():
		print("bake: nothing staged, db not written")
		return
	if not GunneryDb.write_blobs(entries, BotGunnery.SOLVER_VERSION):
		print("bake: cannot write %s" % GunneryDb.SHIPPED)
		return
	var n := FileAccess.open(GunneryDb.SHIPPED, FileAccess.READ).get_length()
	print("bake: %s  %d hulls  %d bytes" % [GunneryDb.SHIPPED, entries.size(), n])


## The expected-damage summary scores every shooter with one kernel.
func _bake_all(hulls: Array, ref: ShellParams, v_ref: PackedFloat32Array, om_max: float) -> void:
	DirAccess.make_dir_recursive_absolute(STAGE_DIR)
	var pm = ProjectileManager.get_raw()
	var todo: Array[Node3D] = []
	var md5s: Array = []
	for hull in hulls:
		var path := stage_path(hull.scene_file_path)
		var md5 := BotGunnery.hull_md5(hull)
		if not _force and _up_to_date(path, md5):
			print("bake: %s up to date" % hull.scene_file_path)
		elif pm.armor_part_count(hull) == 0:
			print("bake: %s has no armour registered" % hull.scene_file_path)
		else:
			todo.append(hull)
			md5s.append(md5)
	if todo.is_empty():
		return

	var t0 := Time.get_ticks_msec()
	var job_hull := PackedInt32Array()
	var job_bid := PackedInt32Array()
	var job_dir := PackedVector3Array()
	var job_vref := PackedFloat32Array()
	var job_nxny := PackedInt32Array()
	var job_rect := PackedVector4Array()
	var points := PackedVector3Array()
	var pt_off := PackedInt32Array([0])
	var edges := PackedFloat32Array()
	var edge_off := PackedInt32Array([0])
	var ev_jobs := PackedByteArray()
	var job_refine: Array = []
	for h in todo.size():
		for ai in GunneryModel.aspect_edges().size():
			for di in GunneryModel.descent_edges().size():
				var geo := GunneryModel.build_lattice(todo[h], ai, di)
				if geo.is_empty():
					continue
				job_hull.append(h)
				job_bid.append(BotGunnery.bucket_id(ai, di))
				ev_jobs.append(int(BotGunnery.ev_bucket_index(di) == di))
				job_dir.append(geo["dir"])
				job_vref.append(v_ref[di])
				job_nxny.append_array([geo["nx"], geo["ny"]])
				job_rect.append(geo["rect"])
				points.append_array(geo["points"])
				pt_off.append(points.size())
				edges.append_array(geo["edges"])
				edge_off.append(edges.size())
				job_refine.append(geo["refine"])
	var t_geo := Time.get_ticks_msec()
	var res: Dictionary = pm.survey_bake(todo, ref, job_hull, job_dir, job_vref, job_nxny, job_rect,
		points, pt_off, edges, edge_off, {"coarse_pens": PackedFloat32Array(COARSE_PENS),
		"bisect_mm": BISECT_MM, "merge_mm": BotGunnery.PEN_QUANTUM_MM, "bounce_classes": _bounce_classes, "om_max": om_max, "threads": _threads, "smt": _smt,
		"ev_jobs": ev_jobs, "job_refine": job_refine, "ev_payouts": GunneryModel.full_payouts(), "ev_levels": GunneryModel.full_levels(),
		"ev_guarantee": 0.0,
		"ev_turret_cap": GunneryModel.DMG_TURRET})
	var st: Dictionary = res.get("stats", {})
	print("bake: %d buckets  geometry %.1f s  sweep %.1f s  threads %d  busy %.0f/%.0f/%.0f ms (min/mean/max)  steals %d (%d cross-node)" % [
		job_hull.size(), (t_geo - t0) / 1000.0, float(st.get("wall_ms", 0.0)) / 1000.0,
		int(st.get("threads", 0)), float(st.get("busy_min_ms", 0.0)), float(st.get("busy_mean_ms", 0.0)),
		float(st.get("busy_max_ms", 0.0)), int(st.get("steals", 0)), int(st.get("cross_node_steals", 0))])

	var blobs: Array = res.get("blobs", [])
	var evs: Array = res.get("evs", [])
	var walks: PackedInt64Array = res.get("walks", PackedInt64Array())
	var tables: Array = []
	for h in todo.size():
		tables.append({
			"version": BotGunnery.SOLVER_VERSION,
			"glb_md5": md5s[h],
			"hull": todo[h].scene_file_path,
			"aspect_edges": GunneryModel.aspect_edges(),
			"descent_edges": GunneryModel.descent_edges(),
			"ref_caliber": ref.caliber,
			"ref_mass": ref.mass,
			"v_ref": v_ref,
			"om_max": om_max,
			"buckets": {},
			"ev": {},
			"walks": 0,
		})
	for j in blobs.size():
		if blobs[j] == null:
			continue
		var t: Dictionary = tables[job_hull[j]]
		t["buckets"][job_bid[j]] = blobs[j]
		if evs[j] != null and not (evs[j] as PackedByteArray).is_empty():
			t["ev"][job_bid[j]] = evs[j]
		t["walks"] += walks[j]
	for t in tables:
		var path := stage_path(t["hull"])
		var n_walks: int = t["walks"]
		t.erase("walks")
		if (t["buckets"] as Dictionary).is_empty():
			print("bake: %s produced no lattices (no armour or AABB?); not written" % t["hull"])
		elif not _write_stage(path, t):
			print("bake: cannot write %s" % path)
		else:
			print("bake: %s  %d buckets  %d walks  %d bytes" % [t["hull"],
				(t["buckets"] as Dictionary).size(), n_walks, FileAccess.get_file_as_bytes(path).size()])


# ----------------------------------------------------------- survey space

## Null on the call that creates the space; call again.
static func survey_space_state(target: Ship) -> PhysicsDirectSpaceState3D:
	if not is_instance_valid(target):
		return null
	if not _survey_space.is_valid():
		_survey_space = PhysicsServer3D.space_create()
		PhysicsServer3D.space_set_active(_survey_space, true)
		_add_water()
		return null
	var sid: int = target.get_instance_id()
	var body: RID = _survey_obbs.get(sid, RID())
	if not body.is_valid():
		body = _mirror_obb(target)
		if not body.is_valid():
			return null
		_survey_obbs[sid] = body
	PhysicsServer3D.body_set_state(body, PhysicsServer3D.BODY_STATE_TRANSFORM,
		target.global_transform)
	return PhysicsServer3D.space_get_direct_state(_survey_space)


static func _mirror_obb(target: Ship) -> RID:
	var entry: Dictionary = PrecisionPhysicsWorld.get_ship_entry(target)
	if entry.is_empty():
		return RID()
	var obb_node = entry.get("obb_body")
	if obb_node == null or not is_instance_valid(obb_node):
		return RID()
	var col: CollisionShape3D = null
	for child in (obb_node as Node).get_children():
		if child is CollisionShape3D and (child as CollisionShape3D).shape != null:
			col = child
			break
	if col == null:
		return RID()
	var body := PhysicsServer3D.body_create()
	PhysicsServer3D.body_set_mode(body, PhysicsServer3D.BODY_MODE_STATIC)
	PhysicsServer3D.body_set_space(body, _survey_space)
	PhysicsServer3D.body_set_collision_layer(body, PrecisionPhysicsWorld.OBB_COLLISION_LAYER)
	PhysicsServer3D.body_set_collision_mask(body, 0)
	PhysicsServer3D.body_attach_object_instance_id(body, obb_node.get_instance_id())
	_survey_shapes.append(col.shape)
	PhysicsServer3D.body_add_shape(body, col.shape.get_rid(), col.transform)
	return body


## The map's water: a plane at y = 0 on the layer the shell's water ray masks,
## so a survey walk crosses the surface exactly as a fired shell does.
const WATER_LAYER: int = 1 << 3


static func _add_water() -> void:
	var shape := PhysicsServer3D.world_boundary_shape_create()
	PhysicsServer3D.shape_set_data(shape, Plane(Vector3.UP, 0.0))
	var body := PhysicsServer3D.body_create()
	PhysicsServer3D.body_set_mode(body, PhysicsServer3D.BODY_MODE_STATIC)
	PhysicsServer3D.body_set_space(body, _survey_space)
	PhysicsServer3D.body_set_collision_layer(body, WATER_LAYER)
	PhysicsServer3D.body_set_collision_mask(body, 0)
	PhysicsServer3D.body_add_shape(body, shape)
	PhysicsServer3D.body_set_state(body, PhysicsServer3D.BODY_STATE_TRANSFORM, Transform3D())
	_survey_obbs[-1] = body
	_survey_shapes.append(shape)


static func _free_survey_space() -> void:
	for body in _survey_obbs.values():
		PhysicsServer3D.free_rid(body)
	_survey_obbs.clear()
	if _survey_space.is_valid():
		PhysicsServer3D.free_rid(_survey_space)
		_survey_space = RID()
	for sh in _survey_shapes:
		if sh is RID:
			PhysicsServer3D.free_rid(sh)
	_survey_shapes.clear()
