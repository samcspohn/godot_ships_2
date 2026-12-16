extends Node
class_name Bot5Hub

## Thin adapter for the native v5 bots (BotWorld): packs ship state in, applies commands out.

const STRIDE := 46
const CMD_STRIDE := 22
const TORP_REAIM_FRAMES := 2
const SPOT_REISSUE_M := 300.0
const AIM_TOL_M := 5.0
const PAIR_RETRY_S := 2.0
## Bots whose pair and threat keys are filled per frame: the first fill is every enemy for every bot.
const PAIR_SLOTS_PER_FRAME := 2
## Bots whose duel secondary packs are checked each frame; enemies this far past their secondary range are packed too.
const SEC_SLOTS_PER_FRAME := 2
const SEC_PACK_PAD_M := 2000.0
const BEAR_PROFILE_DEG := 5.0
const LIVE_EVERY_S := 0.5
## Real over predicted main-battery damage, from tools/botmatch/bot5_learn.py.
const CALIB_PATH := "res://assets/bot5_calib.json"
const STATIC_EVERY_S := 2.0

var world: BotWorld = BotWorld.new()
var server: GameServer
var _setup_done := false
var _pending: Array = []
var _ships: Array[Ship] = []
var _slot_of: Dictionary = {}
var _repair_slot: PackedInt32Array = []
var _dc_slot: PackedInt32Array = []
var _sensor_slot: PackedInt32Array = []
var _smoke_slot: PackedInt32Array = []
var _spot_idx: PackedInt32Array = []
var _spot_wp: PackedVector2Array = []
var _torp_pt: PackedVector2Array = []
var _torp_frame: PackedInt64Array = []
var _shots := PackedInt32Array()
var _static: Dictionary = {}
var _static_t := -INF
var _pair_t := -INF
var _live_t := -INF
var _ids := PackedInt64Array()
var _trace := OS.has_environment("SHIPS_BOT5_TRACE")
var _gates: Dictionary = {}
var _data := PackedFloat32Array()
var _aims := PackedVector2Array()
var _frame_us := PackedInt32Array()
## Per frame, GD_PHASES µs: register, ships, pairs, live, inputs, tick, apply.
var _gd_ph := PackedInt32Array()
const GD_PHASES := ["register", "ships", "pairs", "live", "inputs", "tick", "apply"]
const RS_PHASES := ["beliefs", "tracks", "flanks", "field", "curves", "spot_needs", "resolve", "scans", "spotters",
	"drive", "guns", "torps", "consumables", "tel", "valid_station", "stance"]
## Slots holding every enemy's pair and threat keys; cleared when ships register.
var _pairs_done: Dictionary = {}
var _pair_slot := 0
var _sec_slot := 0


func add_ship(ship: Ship, team_data: Dictionary) -> void:
	_pending.append({ship = ship, cfg = team_data, frame = Engine.get_physics_frames()})


func is_v5(ship: Ship) -> bool:
	return _slot_of.has(ship)


func debug_of(ship: Ship) -> Dictionary:
	return world.debug_bot(_slot_of[ship])


## `ship`'s decisions as a replay record (BotDebugCodec.BOT): posture, station, target and why.
func replay_state(ship: Ship, ids: Dictionary) -> Dictionary:
	var s := BotDebugCodec.blank_bot()
	var b: Dictionary = world.debug_bot(_slot_of[ship])
	var now := SimClock.now()
	var posture: String = b.get("posture", "none")
	s.skill = "v5 " + posture + ("/cover" if b.get("cover", false) else "/kite" if b.get("kite", false) else "")
	if b.has("station"):
		var st: Vector3 = b.station
		s.dest_pos = Vector2(st.x, st.z)
		s.st_pos = s.dest_pos
		s.st_kind = 0
	var me := Vector2(ship.global_position.x, ship.global_position.z)
	var t := instance_from_id(int(b.get("target", 0))) as Ship if int(b.get("target", 0)) != 0 else null
	if t != null:
		s.tgt = ids.get(t, BotDebugView.NO_ID)
		s.tgt_name = t.ship_name
		s.tgt_d = me.distance_to(Vector2(t.global_position.x, t.global_position.z))
	var torp := instance_from_id(int(b.get("torp_target", 0))) as Ship if int(b.get("torp_target", 0)) != 0 else null
	s.threat = clampf(b.get("threat", -1.0), -1.0, 1.0)
	s.hp = int(round(100.0 * b.get("hp", 0.0)))
	s.throttle = int(b.get("throttle", 0))
	s.visible = b.get("seen", false)
	s.cover = b.get("cover", false)
	s.dis_on = b.get("disengage", false)
	s.apt = "v5"
	s.apt_name = String(b.get("playstyle", ""))
	s.st_text = ("lights · " if b.get("lights", false) else "dark · ") + ("hunt · " if b.get("hunt", false) else "") + ("spot %s · " % ids.get(instance_from_id(int(b.spot_for)), "?") if b.has("spot_for") else "") + "src %s · why %s · gate %s · ttd %.0f · ttw %.0f · torp %s" % [b.get("src", ""), b.get("reason", ""), b.get("gate", ""),
		b.get("ttd", INF), b.get("ttw", -1.0), torp.ship_name if torp != null else "-"]
	var smoke: float = b.get("smoke_until", -INF)
	s.dis_text = ("run %s" % b.run_decline if String(b.get("run_decline", "")) != "" else "") \
		+ (" · smoke %.0fs" % (smoke - now) if smoke > now else "")
	s.stance_text = String(b.get("stance", ""))
	var path := PackedVector2Array()
	for p: Vector3 in b.get("path", PackedVector3Array()):
		path.append(Vector2(p.x, p.z))
	s.path = path
	return s


## ExposureStats mode label.
func mode_of(ship: Ship) -> String:
	var b: Dictionary = world.debug_bot(_slot_of[ship])
	var p: String = b.get("posture", "none")
	return p + ("/cover" if b.get("cover", false) else "/kite" if b.get("kite", false) else "")


func feature_bytes() -> PackedByteArray:
	return world.feature_bytes()


func field_bytes(ship: Ship, dark: bool) -> PackedByteArray:
	return world.field_bytes(_slot_of[ship], dark) if _slot_of.has(ship) else PackedByteArray()


## Match setup (server warm step): world setup, bot registration, terrain tables, so the first frame stays cheap.
func prepare() -> bool:
	if not _setup():
		return false
	_register_pending(true)
	_pairs_done.clear()
	return world.prepare()


func _setup() -> bool:
	if _setup_done:
		return true
	if not _Utils.authority() or server == null or not NavigationMapManager.is_map_ready():
		return false
	world.setup(NavigationMapManager.get_map(), NavigationMapManager.get_hpa_graph(), server.ship_registry,
		ProjectileManager.get_raw(), get_viewport().find_world_3d().direct_space_state,
		NavigationMapManager.get_visibility(), NavigationMapManager.get_reach_field())
	var calib = JSON.parse_string(FileAccess.get_file_as_string(CALIB_PATH)) if FileAccess.file_exists(CALIB_PATH) else null
	if calib is Dictionary:
		world.set_calib(calib)
	else:
		push_warning("bot5: no damage calibration at %s; predicted damage used raw" % CALIB_PATH)
	_setup_done = true
	return true


func _physics_process(delta: float) -> void:
	if not _setup():
		return
	var t0 := Time.get_ticks_usec()
	if _register_pending(false) > 0:
		_pairs_done.clear()
		world.prepare()
	if _ships.is_empty():
		return
	var ph := PackedInt32Array()
	ph.resize(GD_PHASES.size())
	var tp := Time.get_ticks_usec()
	ph[0] = tp - t0
	var now: float = SimClock.now()
	_push_ships(now)
	_push_contacts()
	ph[1] = Time.get_ticks_usec() - tp
	tp = Time.get_ticks_usec()
	if _pairs_done.size() < _ships.size() and now >= _pair_t:
		_push_pairs(now)
	ph[2] = Time.get_ticks_usec() - tp
	tp = Time.get_ticks_usec()
	if now - _live_t >= LIVE_EVERY_S:
		_live_t = now
		_push_live()
		_push_damage(now)
		world.set_time_left(server.get_match_time_remaining())
	ph[3] = Time.get_ticks_usec() - tp
	tp = Time.get_ticks_usec()
	for slot in _ships.size():
		_push_inputs(slot)
	_push_torpedoes()
	_push_sec_packs()
	ph[4] = Time.get_ticks_usec() - tp
	tp = Time.get_ticks_usec()
	world.tick(now, delta, ProjectileManager.get_shell_time_multiplier())
	ph[5] = Time.get_ticks_usec() - tp
	tp = Time.get_ticks_usec()
	_apply(world.commands(), now)
	ph[6] = Time.get_ticks_usec() - tp
	_gd_ph.append_array(ph)
	BotTiming.add(&"bot5", t0)
	_frame_us.append(Time.get_ticks_usec() - t0)
	var f: Ship = Debug.follow_ship
	if f != null and _slot_of.has(f):
		var slot: int = _slot_of[f]
		Bot5DebugView.draw(world.debug_bot(slot), world.debug_team(slot, now), now)
	if _trace and Engine.get_physics_frames() % 160 == 0:
		for slot in _ships.size():
			print("bot5 trace ", _ships[slot].ship_name, " ", world.debug_bot(slot), " hub ", _gates.get(slot, {}))
		if not _ships.is_empty():
			var t := world.debug_team(0, now)
			print("bot5 flanks t=%d " % int(now), JSON.stringify(t.get("flanks", [])), " roles ", t.get("roles", []).map(func(r): return r.role))


## `settled`: the caller already waited for stat mods to land.
func _register_pending(settled: bool) -> int:
	var keep := []
	var n := 0
	for p in _pending:
		var ship: Ship = p.ship
		if not is_instance_valid(ship):
			continue
		if not ship.is_inside_tree() or ship.movement_controller == null or ship.artillery_controller == null \
				or (not settled and Engine.get_physics_frames() - int(p.frame) < 3):
			keep.append(p)
			continue
		_register(ship, p.cfg)
		n += 1
	_pending = keep
	return n


func _register(ship: Ship, cfg: Dictionary) -> void:
	var mv: ShipMovementV4 = ship.movement_controller
	var kp = mv._p()
	var gp: GunParams = ship.artillery_controller.get_params()
	var slot := world.add_bot({
		ship_id = ship.get_instance_id(),
		name = ship.scene_file_path.get_file().get_basename(),
		team = ship.team.team_id,
		hull_class = int(ship.ship_class),
		playstyle = int(cfg.get("playstyle", -1)),
		brawler = 1.0 if _brawler(ship) else 0.0,
		aptitude = int(cfg.get("aptitude", BotAptitude.Level.REGULAR)),
		turning_circle_radius = kp.turning_circle_radius,
		rudder_response_time = kp.rudder_response_time,
		acceleration_time = kp.acceleration_time,
		deceleration_time = kp.deceleration_time,
		max_speed = mv.max_speed,
		reverse_speed_ratio = kp.reverse_speed_ratio,
		length = mv.ship_length,
		beam = mv.ship_beam,
		draft = mv.ship_draft,
		turn_speed_loss = kp.turn_speed_loss,
		linear_drag = mv.BASE_DRAG,
		turn_tightening = kp.slow_speed_turn_tightening,
		reload = gp.reload_time,
		shell_ap = gp.shell1,
		shell_he = gp.shell2,
		damage_ap = gp.shell1.damage if gp.shell1 != null else 0.0,
		damage_he = gp.shell2.damage if gp.shell2 != null else 0.0,
		gun_h = float(NavigationMapManager.reach_gun(ship).get("gun_h", 5.0)),
		gun_range = gp._range,
		traverse = gp.traverse_speed,
		guns = ship.artillery_controller.guns,
		hull = ship,
		citadel = _citadel_box(ship),
	}.merged(_torp_cfg(ship)).merged(_spot_cfg(ship)))
	_ships.append(ship)
	_slot_of[ship] = slot
	_repair_slot.append(_consumable_slot(ship, ConsumableItem.ConsumableType.REPAIR_PARTY))
	_dc_slot.append(_consumable_slot(ship, ConsumableItem.ConsumableType.DAMAGE_CONTROL))
	_smoke_slot.append(_consumable_slot(ship, ConsumableItem.ConsumableType.SMOKE_SCREEN))
	_sensor_slot.append_array([_consumable_slot(ship, ConsumableItem.ConsumableType.HYDROACOUSTIC_SEARCH),
		_consumable_slot(ship, ConsumableItem.ConsumableType.RADAR)])
	_spot_idx.append(_spotter_index(ship))
	_spot_wp.append(Vector2.INF)
	_torp_pt.append(Vector2.INF)
	_torp_frame.append(0)
	_shots.append_array([0, 0])


## The citadel's plan-view box in hull coordinates (x starboard, y forward); empty without one.
static func _citadel_box(ship: Ship) -> Rect2:
	var inv: Transform3D = ship.global_transform.affine_inverse()
	var c: ArmorPart = ship.citadel
	if c == null:
		return Rect2()
	for n in c.get_children() + [c.get_parent()]:
		var a := AABB()
		if n is MeshInstance3D:
			a = n.get_aabb()
		elif n is CollisionShape3D and n.shape != null:
			a = n.shape.get_debug_mesh().get_aabb()
		else:
			continue
		a = inv * n.global_transform * a
		return Rect2(a.position.x, -a.end.z, a.size.x, a.size.z)
	return Rect2()


## Armed enemy torpedoes their target team has seen, once per frame for every bot.
func _push_torpedoes() -> void:
	var tm: _TorpedoManager = TorpedoManager as _TorpedoManager
	var out := PackedFloat32Array()
	for torp: _TorpedoManager.TorpedoData in tm.torpedos:
		if torp == null or not torp.armed or not torp.visible_to_enemy:
			continue
		var team: int = torp.owner.team.team_id if torp.owner != null and torp.owner.team != null else -1
		var v := torp.direction * torp.params.speed * _TorpedoManager.TORPEDO_SPEED_MULTIPLIER
		out.append_array([team, torp.position.x, torp.position.z, v.x, v.z])
	world.set_torpedoes(out)


static func _torp_cfg(ship: Ship) -> Dictionary:
	var tc := ship.torpedo_controller
	if tc == null or tc.launchers.is_empty():
		return {}
	var tubes := 1
	for l in tc.launchers:
		tubes = maxi(tubes, l.muzzles.size())
	var tp := tc.get_torp_params()
	return {torp_speed = tp.speed * TorpedoManager.TORPEDO_SPEED_MULTIPLIER, torp_range = tc.get_params()._range,
		torp_tubes = tubes, torp_detect = tp.detection_range, torp_damage = tp.damage, torp_reload = tc.get_params().reload_time,
		tubes = tc.launchers, tube_traverse = tc.get_params().traverse_speed}


## The duel's secondary packs: ours on our target, and each enemy's on us inside its secondary reach.
func _push_sec_packs() -> void:
	var cache: SecCache = world.sec_cache()
	if cache == null:
		return
	for n in mini(SEC_SLOTS_PER_FRAME, _ships.size()):
		_sec_slot = (_sec_slot + 1) % _ships.size()
		var me := _ships[_sec_slot]
		if not is_instance_valid(me) or not me.is_alive():
			continue
		var tid := world.target_of(_sec_slot)
		var t = instance_from_id(tid) if tid != 0 and is_instance_id_valid(tid) else null
		if t is Ship and t.is_alive():
			_sec_ready(cache, me, t)
		for e: Ship in server.get_all_ships():
			if e.team == null or e.team.team_id == me.team.team_id or not e.is_alive() or not is_instance_valid(e.secondary_controller):
				continue
			if e.global_position.distance_to(me.global_position) <= e.secondary_controller.get_max_range() + SEC_PACK_PAD_M:
				_sec_ready(cache, e, me)


static func _sec_ready(cache: SecCache, shooter: Ship, target: Ship) -> void:
	if not is_instance_valid(shooter.secondary_controller):
		return
	var sig := hash([PointTables.point_sig(target), PointTables._rt_keys.size()])
	if not cache.has_pack(shooter.get_instance_id(), target.get_instance_id(), sig):
		cache.set_pack(shooter.get_instance_id(), target.get_instance_id(), sig, PointTables.sec_pack(shooter, target))


static func _spotter_index(ship: Ship) -> int:
	var av := ship.aviation_controller
	if av == null:
		return -1
	for i in av.squadrons.size():
		var sq: Squadron = av.squadrons[i]
		if not sq.aircraft.is_empty() and sq.aircraft[0] is SpottingAircraft:
			return i
	return -1


static func _spot_cfg(ship: Ship) -> Dictionary:
	var i := _spotter_index(ship)
	if i < 0:
		return {}
	return {spot_reach = (ship.aviation_controller.squadrons[i].params.p() as AircraftParams)._range}


static func _consumable_slot(ship: Ship, type: int) -> int:
	var cm = ship.consumable_manager
	if cm == null:
		return -1
	for i in cm.equipped_consumables.size():
		var c = cm.equipped_consumables[i]
		if c != null and c.type == type:
			return i
	return -1


func _ship_static(ship: Ship) -> Array:
	var mv = ship.movement_controller
	var ac = ship.artillery_controller
	var has_guns: bool = ac != null and not ac.guns.is_empty()
	var rev: float = mv._p().reverse_speed_ratio if mv else 0.5
	var cp: ConcealmentParams = ship.concealment.params.p() as ConcealmentParams if ship.concealment and ship.concealment.params else null
	var g: Dictionary = NavigationMapManager.reach_gun(ship) if has_guns else {}
	return [mv.max_speed if mv else 0.0, mv.ship_length if mv else 200.0, mv.ship_beam if mv else 20.0,
		float(ship.ship_class), ac.get_params()._range if has_guns else 0.0, ship.health_controller.max_hp, rev,
		(mv.ship_height - mv.ship_draft) if mv else 10.0, mv._p().turning_circle_radius if mv else 500.0,
		cp.air_radius if cp else 2500.0, cp.torpedo_detection_multiplier if cp else 1.0,
		cp.torpedo_detection_range_override if cp else -1.0,
		cp.radius if cp else 0.0, server._latent_force_spot_reach(ship),
		g.get("speed", 0.0), g.get("drag", 0.0), g.get("gun_h", 0.0), cp,
		ac.get_params().reload_time if has_guns else 0.0, float(GunneryModel.barrels(ac.guns)) if has_guns else 0.0,
		_shell_damage(ac, 0) if has_guns else 0.0, _shell_damage(ac, 1) if has_guns else 0.0] + _sec_static(ship) + _torp_static(ship) \
		+ [BotBehavior.guns_bear_aspect(ship) if has_guns else 90.0, mv._p().rudder_response_time if mv else 5.0]


## [range, speed m/s, damage, reload, tubes per launcher, detection, seconds to bring tubes to bear]; zeros without.
## add_bot's kinematics, in BotWorld.set_kin's order.
static func _kin(ship: Ship) -> PackedFloat32Array:
	var mv: ShipMovementV4 = ship.movement_controller
	var kp = mv._p()
	return PackedFloat32Array([kp.turning_circle_radius, kp.rudder_response_time, kp.acceleration_time, kp.deceleration_time,
		mv.max_speed, kp.reverse_speed_ratio, mv.ship_length, mv.ship_beam, kp.turn_speed_loss, mv.BASE_DRAG,
		kp.slow_speed_turn_tightening])


static var _bear_profiles: Dictionary = {}

## Share of main guns bearing on a point every BEAR_PROFILE_DEG off the bow, both sides averaged.
static func _bear_profile(ship: Ship) -> PackedFloat32Array:
	var c = _bear_profiles.get(ship.scene_file_path)
	if c != null:
		return c
	var out := PackedFloat32Array()
	var guns: Array = ship.artillery_controller.guns if ship.artillery_controller != null else []
	var a := 0.0
	while a <= 180.0:
		var n := 0
		for side in [1.0, -1.0]:
			for g in guns:
				n += int(BotBehavior.gun_bears(ship, g, a, side))
		out.append(n / maxf(2.0 * guns.size(), 1.0))
		a += BEAR_PROFILE_DEG
	_bear_profiles[ship.scene_file_path] = out
	return out


static func _torp_static(ship: Ship) -> Array:
	var tc := ship.torpedo_controller
	if not is_instance_valid(tc) or tc.launchers.is_empty():
		return [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
	var tp := tc.get_torp_params()
	var tubes := 1
	for l in tc.launchers:
		tubes = maxi(tubes, l.muzzles.size())
	return [tc.get_max_range(), tp.speed * TorpedoManager.TORPEDO_SPEED_MULTIPLIER, tp.damage, tc.get_params().reload_time,
		float(tubes), tp.detection_range, BotBehavior.torp_bear_s(ship)]


## [range, damage per minute at half range on its own hull]; the GDScript solve, so once per scene.
static var _sec_cache: Dictionary = {}

## BotBehavior.brawler(): secondaries at half their range on a hull like ours rival the mains.
static func _brawler(ship: Ship) -> bool:
	var sec := _sec_static(ship)
	if float(sec[1]) <= 0.0 or ship.artillery_controller == null or ship.artillery_controller.guns.is_empty():
		return false
	var r: float = float(sec[0]) * 0.5
	var mains: float = SkillStance._expected(ship, ship, r, BotBehavior.guns_bear_aspect(ship)).x
	return float(sec[1]) / 60.0 >= BotBehavior.BRAWLER_SEC_SHARE * maxf(mains, 0.0)


static func _sec_static(ship: Ship) -> Array:
	var sec = ship.secondary_controller
	if not is_instance_valid(sec) or sec.sub_controllers.is_empty():
		return [0.0, 0.0]
	if _sec_cache.has(ship.scene_file_path):
		return _sec_cache[ship.scene_file_path]
	var r: float = sec.get_max_range()
	var dps: float = BotBehavior._secondary_dps(ship, ship, r * 0.5, BotBehavior.guns_bear_aspect(ship))
	var v := [r, dps * 60.0 if is_finite(dps) else 0.0]
	_sec_cache[ship.scene_file_path] = v
	return v


static func _shell_damage(ac, ammo: int) -> float:
	if ac == null:
		return 0.0
	var gp: GunParams = ac.get_params()
	var sh: ShellParams = gp.shell1 if ammo == 0 else gp.shell2
	return sh.damage if sh != null else 0.0


func _push_ships(now: float) -> void:
	var ships: Array = server.get_all_ships()
	var refresh := now - _static_t >= STATIC_EVERY_S
	if refresh:
		_static_t = now
	_ids.resize(ships.size())
	_data.resize(ships.size() * STRIDE)
	_aims.resize(ships.size())
	var i := 0
	for s: Ship in ships:
		if not is_instance_valid(s) or s.team == null:
			continue
		if not _static.has(s):
			world.set_bear(s.get_instance_id(), _bear_profile(s))
			world.set_kin(s.get_instance_id(), _kin(s))
		if refresh or not _static.has(s):
			_static[s] = _ship_static(s)
		var st: Array = _static[s]
		var hp = s.health_controller
		var o := i * STRIDE
		_ids[i] = s.get_instance_id()
		_data[o] = s.team.team_id
		_data[o + 1] = 1.0 if s.is_alive() else 0.0
		_data[o + 2] = s.global_position.x
		_data[o + 3] = s.global_position.y
		_data[o + 4] = s.global_position.z
		_data[o + 5] = s.linear_velocity.x
		_data[o + 6] = s.linear_velocity.z
		_data[o + 7] = s.global_rotation.y
		_data[o + 8] = s.angular_velocity.y
		_data[o + 9] = hp.current_hp / maxf(hp.max_hp, 1.0)
		_data[o + 10] = 1.0 if s.visible_to_enemy else 0.0
		_data[o + 11] = st[0]
		_data[o + 12] = st[1]
		_data[o + 13] = st[2]
		_data[o + 14] = st[3]
		_data[o + 15] = st[4]
		_data[o + 16] = st[5]
		_data[o + 17] = st[6]
		_data[o + 18] = st[7]
		_data[o + 19] = st[8]
		_data[o + 20] = st[9]
		_data[o + 21] = st[10]
		_data[o + 22] = st[11]
		_data[o + 23] = st[12]
		var cp: ConcealmentParams = st[17]
		_data[o + 24] = maxf(st[13], maxf(cp.spotting_range_override, cp.radar_spotting_range_override)) if cp else st[13]
		_data[o + 25] = st[14]
		_data[o + 26] = st[15]
		_data[o + 27] = st[16]
		_data[o + 28] = st[18]
		_data[o + 29] = st[19]
		_data[o + 30] = st[20]
		_data[o + 31] = st[21]
		_data[o + 32] = st[22]
		_data[o + 33] = st[23]
		for j in 9:
			_data[o + 34 + j] = st[24 + j]
		_data[o + 43] = cp.bloom_duration if cp else 0.0
		_data[o + 44] = 1.0 if s.concealment != null and s.concealment.bloom_value > 0.0 else 0.0
		_data[o + 45] = s.concealment.last_fired_time if s.concealment != null else -1e9
		var aim: Vector3 = s.artillery_controller.aim_point if s.artillery_controller != null and not s.artillery_controller.guns.is_empty() else Vector3.INF
		_aims[i] = Vector2(aim.x, aim.z)
		i += 1
	_ids.resize(i)
	_data.resize(i * STRIDE)
	_aims.resize(i)
	world.set_ships(_ids, _data)
	world.set_aims(_ids, _aims)


func _push_contacts() -> void:
	for t: TeamState in server.teams:
		var ids := PackedInt64Array()
		var data := PackedFloat64Array()
		for s: Ship in t.contacts:
			if not is_instance_valid(s) or not s.is_alive():
				continue
			var c: TeamState.Contact = t.contacts[s]
			ids.append(s.get_instance_id())
			data.append_array([c.pos.x, c.pos.y, c.pos.z, c.vel.x, c.vel.z, c.rot, c.time,
				1.0 if c.source == GameServer.LKP_SOURCE_OBSERVED else 0.0, 1.0 if _sensor_held(t, s) else 0.0])
		world.set_contacts(t.id, ids, data)


static func _sensor_held(t: TeamState, s: Ship) -> bool:
	for fixes in [t.hydro, t.radar, t.air]:
		var f: TeamState.SensorFix = fixes.get(s)
		if f != null and f.in_range:
			return true
	return false


## Point-table keys and loading (PointTables), the v4 solver never involved.
func _push_pairs(now: float) -> void:
	var n := _ships.size()
	if n == 0:
		return
	var budget := PAIR_SLOTS_PER_FRAME
	var all_tried := true
	for _k in n:
		var slot := _pair_slot % n
		if _pairs_done.has(slot):
			_pair_slot = (slot + 1) % n
			continue
		var me := _ships[slot]
		if not is_instance_valid(me) or not me.is_alive():
			_pairs_done[slot] = true
			_pair_slot = (slot + 1) % n
			continue
		if budget == 0:
			all_tried = false
			break
		budget -= 1
		_pair_slot = (slot + 1) % n
		var missing := false
		if me.artillery_controller != null and not me.artillery_controller.guns.is_empty():
			var gp: GunParams = me.artillery_controller.get_params()
			for t: Ship in server.get_all_ships():
				if t.team == null or t.team.team_id == me.team.team_id or not t.is_alive():
					continue
				if world.has_pair(slot, t.get_instance_id()):
					continue
				var ap := PointTables.table_key(me, t, 0) if gp.shell1 != null else ""
				var he := PointTables.table_key(me, t, 1) if gp.shell2 != null else ""
				if (gp.shell1 != null and ap == "") or (gp.shell2 != null and he == ""):
					missing = true
					continue
				var raw: float = GunneryModel.raw_fire_chance(gp.shell2, t) if gp.shell2 != null else 0.0
				world.set_pair(slot, t.get_instance_id(), ap, he, raw)
		for t: Ship in server.get_all_ships():
			if t.team == null or t.team.team_id == me.team.team_id or not t.is_alive() \
					or t.artillery_controller == null or t.artillery_controller.guns.is_empty():
				continue
			if world.has_threat(slot, t.get_instance_id()):
				continue
			var tp: GunParams = t.artillery_controller.get_params()
			var tap := PointTables.table_key(t, me, 0) if tp.shell1 != null else ""
			var the := PointTables.table_key(t, me, 1) if tp.shell2 != null else ""
			if (tp.shell1 != null and tap == "") or (tp.shell2 != null and the == ""):
				missing = true
				continue
			world.set_threat(slot, t.get_instance_id(), tap, the)
		if not missing:
			_pairs_done[slot] = true
	if all_tried:
		_pair_t = now + PAIR_RETRY_S


func _push_damage(now: float) -> void:
	for slot in _ships.size():
		var s := _ships[slot]
		if is_instance_valid(s) and s.is_alive() and s.stats != null:
			world.set_damage(slot, now, s.stats.main_damage, s.stats.main_taken)


func _push_live() -> void:
	for t: Ship in server.get_all_ships():
		if not is_instance_valid(t) or not t.is_alive():
			continue
		var fires := PackedFloat32Array()
		if t.fire_manager != null:
			for f in t.fire_manager.fires:
				if f != null:
					var p: Vector3 = (f as Fire).position
					fires.append_array([p.x, p.y, p.z, 1.0 if (f as Fire).lifetime > 0.0 else 0.0])
		world.set_target_live(t.get_instance_id(), PointTables.section_pools(t), fires,
			GunneryModel.fire_dps(t) * GunneryModel.fire_burn_s(t))


func _push_inputs(slot: int) -> void:
	var s := _ships[slot]
	if not is_instance_valid(s) or not s.is_alive():
		return
	var ac := s.artillery_controller
	var reload: float = ac.get_params().reload_time
	var ready := 0
	var live := 0
	var lag := 0.0
	for g in ac.guns:
		if g.disabled:
			continue
		live += 1
		if g.reload >= 1.0:
			ready += 1
		else:
			lag = maxf(lag, (1.0 - g.reload) * reload)
	var hp = s.health_controller
	var heal := 0.0
	var repair_ready := false
	var rs: int = _repair_slot[slot]
	if rs >= 0:
		var rp = (s.consumable_manager.equipped_consumables[rs] as RepairParty).p() as RepairParty
		heal = rp.heal_per_sec * rp.duration
		repair_ready = s.consumable_manager.can_use_item(s.consumable_manager.equipped_consumables[rs])
	var dc_ready := false
	var ds: int = _dc_slot[slot]
	if ds >= 0:
		dc_ready = s.consumable_manager.can_use_item(s.consumable_manager.equipped_consumables[ds])
	var sensors := PackedFloat32Array([0, 0, 0, 0])
	for k in 2:
		var cs: int = _sensor_slot[slot * 2 + k]
		if cs >= 0:
			var c = s.consumable_manager.equipped_consumables[cs]
			sensors[k] = 1.0 if s.consumable_manager.can_use_item(c) else 0.0
			sensors[2 + k] = c.p().spotting_range
	var smoke := PackedFloat32Array([0, 0, 0])
	var ks: int = _smoke_slot[slot]
	if ks >= 0:
		var sc = s.consumable_manager.equipped_consumables[ks]
		var sp = sc.p()
		smoke[0] = 1.0 if s.consumable_manager.can_use_item(sc) else 0.0
		smoke[1] = 99.0 if sp.max_stack == -1 else float(sp.max_stack - sc.used)
		smoke[2] = sp.duration + sp.smoke_duration
	var mv: ShipMovementV4 = s.movement_controller
	var torp_ready := 0
	var torp_live := 0
	var lc := Vector3.ZERO
	var tc := s.torpedo_controller
	if tc != null:
		for l in tc.launchers:
			if l.disabled:
				continue
			torp_live += 1
			lc += l.global_position
			if l.reload >= 1.0:
				torp_ready += 1
	lc = lc / torp_live if torp_live > 0 else s.global_position
	var spot_ready := false
	var spot_up := false
	var si: int = _spot_idx[slot]
	if si >= 0:
		spot_ready = s.aviation_controller.can_launch(si)
		spot_up = s.aviation_controller.squadrons[si].active
	var cp: ConcealmentParams = s.concealment.params.p() as ConcealmentParams if s.concealment != null and s.concealment.params != null else null
	var active_spot := maxf(0.0, maxf(cp.spotting_range_override, cp.radar_spotting_range_override)) if cp != null else 0.0
	world.set_bot_inputs(slot, PackedFloat32Array([ready, live, lag,
		hp.healable_damage / maxf(hp.max_hp, 1.0), heal,
		s.fire_manager.get_active_fires() if s.fire_manager else 0,
		s.flood_manager.get_active_floods() if s.flood_manager else 0,
		1.0 if repair_ready else 0.0, 1.0 if dc_ready else 0.0,
		mv.rudder_input, mv.engine_power, 1.0 if mv.is_grounded else 0.0,
		torp_ready, torp_live, lc.x, lc.z, 1.0 if spot_ready else 0.0, 1.0 if spot_up else 0.0]) + sensors
		+ PackedFloat32Array([1.0 if s.det_hydro or s.det_radar else 0.0]) + smoke + PackedFloat32Array([ac.next_index(), active_spot]))


func _apply(cmd: PackedFloat64Array, now: float) -> void:
	for slot in _ships.size():
		var s := _ships[slot]
		if not is_instance_valid(s) or not s.is_alive():
			continue
		var o := slot * CMD_STRIDE
		s.movement_controller.set_movement_input([int(cmd[o]), cmd[o + 1]])
		var ac := s.artillery_controller
		if cmd[o + 2] > 0.5:
			var aim := Vector3(cmd[o + 3], cmd[o + 4], cmd[o + 5])
			ac.set_aim_input(aim)
			var ammo := int(cmd[o + 6])
			if ac.shell_index != ammo and _all_loaded(ac):
				ac.select_shell(ammo)
			if cmd[o + 7] > 0.5:
				_fire_one(slot, s, aim, now)
		if cmd[o + 8] > 0.5:
			s.consumable_manager.use_consumable(_repair_slot[slot])
		if cmd[o + 9] > 0.5:
			s.consumable_manager.use_consumable(_dc_slot[slot])
		if cmd[o + 21] > 0.5:
			s.consumable_manager.use_consumable(_smoke_slot[slot])
		for k in 2:
			if cmd[o + 19 + k] > 0.5:
				s.consumable_manager.use_consumable(_sensor_slot[slot * 2 + k])
		if cmd[o + 12] > 0.5:
			_torps(slot, s, Vector2(cmd[o + 13], cmd[o + 14]), cmd[o + 15] > 0.5, now)
		_spotter(slot, s, cmd[o + 16] > 0.5, Vector2(cmd[o + 17], cmd[o + 18]))
		if Engine.get_physics_frames() % 8 == slot % 8:
			_secondaries(slot, s)


static func _all_loaded(ac) -> bool:
	for g in ac.guns:
		if not g.disabled and g.reload < 1.0:
			return false
	return true


## One gun per frame, like a ripple salvo; only guns already laid on the aim.
func _fire_one(slot: int, s: Ship, aim: Vector3, now: float) -> void:
	var ac := s.artillery_controller
	var waiting := false
	for g in ac.guns:
		if g.disabled or g.reload < 1.0 or not g.can_fire:
			continue
		if g._aim_point.distance_to(aim) > AIM_TOL_M:
			waiting = true
			continue
		g.fire(ac.target_mod)
		_gate(slot, "fired")
		_shots[slot * 2 + int(g.get_shell().type == ShellParams.ShellType.HE)] += 1
		world.note_fired(slot, 1, now)
		return
	if waiting:
		world.note(&"not_aimed")
		_gate(slot, "not_aimed")
	else:
		_gate(slot, "none_ready")


## A launcher's can_fire is from the last aim until it re-aims next frame, so a new spread point waits.
func _torps(slot: int, s: Ship, p: Vector2, fire: bool, now: float) -> void:
	var tc := s.torpedo_controller
	var frame := Engine.get_physics_frames()
	if p != _torp_pt[slot]:
		_torp_pt[slot] = p
		_torp_frame[slot] = frame
	tc.set_aim_input(Vector3(p.x, 0.0, p.y))
	if not fire or frame - _torp_frame[slot] < TORP_REAIM_FRAMES:
		return
	for l in tc.launchers:
		if not l.disabled and l.reload >= 1.0 and l.can_fire:
			l.fire()
			world.note_torp_fired(slot, now)
			return


func _spotter(slot: int, s: Ship, want: bool, p: Vector2) -> void:
	var i: int = _spot_idx[slot]
	if i < 0:
		return
	var av := s.aviation_controller
	var sq: Squadron = av.squadrons[i]
	if not sq.active:
		_spot_wp[slot] = Vector2.INF
		if want:
			av.ensure_launched(i)
		return
	if want and not sq.returning and sq.station_lock <= 0.0 and p.distance_to(_spot_wp[slot]) > SPOT_REISSUE_M:
		sq.set_attack(p, p - Vector2(s.global_position.x, s.global_position.z))
		_spot_wp[slot] = p


func _gate(slot: int, k: String) -> void:
	if _trace:
		var g: Dictionary = _gates.get_or_add(slot, {})
		g[k] = int(g.get(k, 0)) + 1


## Secondary aims with no table answer yet: aimed at the hull origin.
var _sec_unanswered := 0


func _secondaries(slot: int, s: Ship) -> void:
	var sec = s.secondary_controller
	if sec == null or sec.sub_controllers.is_empty():
		return
	var max_range: float = sec.get_max_range()
	var tid: int = world.target_of(slot)
	var pick: Ship = null
	if tid != 0:
		var t = instance_from_id(tid)
		if t is Ship and t.is_alive() and t.visible_to_enemy and t.global_position.distance_to(s.global_position) <= max_range:
			pick = t
	if pick == null:
		var best := INF
		for e: Ship in server.get_valid_targets(s.team.team_id):
			var d := e.global_position.distance_to(s.global_position)
			if e.is_alive() and d <= max_range and d < best:
				best = d
				pick = e
	sec.target = pick
	sec.target_offset = Vector3.ZERO
	var cache: SecCache = world.sec_cache()
	if pick == null or cache == null:
		return
	_sec_ready(cache, s, pick)
	var g := pick.to_local(s.global_position)
	var fwd := -s.global_basis.z
	var to := pick.global_position - s.global_position
	var brg := rad_to_deg(absf(angle_difference(atan2(fwd.x, fwd.z), atan2(to.x, to.z))))
	var a: PackedFloat32Array = cache.aim(GunneryModel.native_pm(), s.get_instance_id(), pick.get_instance_id(), g.length(),
		rad_to_deg(atan2(absf(g.x), -g.z)), brg)
	if a.is_empty():
		_sec_unanswered += 1
		return
	sec.target_offset = Vector3(a[2] * signf(g.x if g.x != 0.0 else 1.0), a[3], a[4])
	if a[0] > 0.0 and sec.shell_index != int(a[1]):
		sec.select_shell(int(a[1]))


func shots_of(ship: Ship) -> PackedInt32Array:
	var slot: int = _slot_of.get(ship, -1)
	return PackedInt32Array([_shots[slot * 2], _shots[slot * 2 + 1]]) if slot >= 0 else PackedInt32Array([0, 0])


func telemetry() -> Dictionary:
	var t := world.telemetry()
	t["hub_frame_us"] = frame_stats()
	t["sec_unanswered"] = _sec_unanswered
	t["frame_phases"] = phase_stats()
	return t


## Mean µs per phase over all frames, over frames at or past the p99 total, and the ten worst frames.
func phase_stats() -> Dictionary:
	var rs := world.frame_phases()
	var n := _frame_us.size()
	var ng := GD_PHASES.size()
	var nr := RS_PHASES.size()
	if n == 0 or _gd_ph.size() != n * ng or rs.size() != n * nr:
		return {"error": "frames %d gd %d rs %d" % [n, _gd_ph.size() / ng, rs.size() / nr]}
	var order := range(n)
	order.sort_custom(func(a, b): return _frame_us[a] > _frame_us[b])
	var row := func(f: int) -> Dictionary:
		var d := {"total": _frame_us[f]}
		for i in ng:
			d[GD_PHASES[i]] = _gd_ph[f * ng + i]
		for i in nr:
			d[RS_PHASES[i]] = rs[f * nr + i]
		return d
	var mean := func(frames: Array) -> Dictionary:
		var acc := {}
		for f in frames:
			var r: Dictionary = row.call(f)
			for k in r:
				acc[k] = acc.get(k, 0.0) + float(r[k]) / frames.size()
		return acc
	var tail := order.slice(0, maxi(1, n / 100))
	return {"all": mean.call(order), "p99_tail": mean.call(tail), "worst": order.slice(0, 10).map(row)}


func frame_stats() -> Dictionary:
	var n := _frame_us.size()
	if n == 0:
		return {}
	var v := _frame_us.duplicate()
	v.sort()
	var sum := 0
	for x in v:
		sum += x
	var at := func(q: float) -> int: return v[mini(int(q * n), n - 1)]
	return {n = n, mean = float(sum) / n, p50 = at.call(0.5), p90 = at.call(0.9), p99 = at.call(0.99),
		p999 = at.call(0.999), max = v[n - 1]}
