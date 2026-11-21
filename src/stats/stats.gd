extends Node
class_name Stats

var _ship: Ship

var total_damage: float = 0
var penetration_count: int = 0
var overpen_count: int = 0
var shatter_count: int = 0
var ricochet_count: int = 0
var citadel_count: int = 0
var citadel_overpen_count: int = 0
var partial_pen_count: int = 0
var main_damage: float = 0
## Main-battery damage this ship has taken.
var main_taken: float = 0

var frags: int = 0

var secondary_count: int = 0
var main_hits: int = 0

# Secondary hit counters
var sec_penetration_count: int = 0
var sec_overpen_count: int = 0
var sec_shatter_count: int = 0
var sec_ricochet_count: int = 0
var sec_citadel_count: int = 0
var sec_citadel_overpen_count: int = 0
var sec_partial_pen_count: int = 0

var sec_damage: float = 0
var damage_events: Array[Dictionary] = []

var ships_damaged: Dictionary[String, float] = {}
var _ships_damaged: Dictionary[Ship, float] = {}

var torpedo_count: int = 0
var torpedoes_fired: int = 0
var torpedoes_grounded: int = 0
## Grounded past the bot's intercept: a miss that ran on into land.
var torpedoes_grounded_late: int = 0
var torpedo_damage: float = 0
var torpedo_hits_taken: int = 0
var torpedo_taken: float = 0

var fire_count: int = 0
var fire_damage: float = 0
var flood_count: int = 0
var flood_damage: float = 0

var spotting_count: int = 0
var spotting_damage: float = 0

var potential_damage: float = 0
var potential_from: Dictionary = {}

const XP_SCALE: float = 1000.0
const XP_DAMAGE: float = 5.0
const XP_DAMAGE_TIER_STEP: float = 1.2
const XP_KILL: float = 0.25
const XP_SPOT: float = 0.5
const XP_POTENTIAL: float = 0.00125
const XP_POTENTIAL_TIER_STEP: float = 1.1
# Accumulated per event so each one uses the tiers involved at that moment.
var xp_damage: float = 0
var xp_spot: float = 0
var xp_potential: float = 0

# Hit type to counter name mapping (matches NativeArmorInteraction's result codes,
# which is what ProjectileManager passes to record_hit)
const HIT_TYPE_COUNTERS := {
	0: "penetration_count",      # PENETRATION
	1: "partial_pen_count",      # PARTIAL_PEN
	2: "ricochet_count",         # RICOCHET
	3: "overpen_count",          # OVERPENETRATION
	4: "shatter_count",          # SHATTER
	5: "citadel_count",          # CITADEL
	6: "citadel_overpen_count",  # CITADEL_OVERPEN
}

func damage_ship(ship: Ship, damage: float) -> void:
	if ship:
		var ship_name = ship.name + ": " + ship.ship_name
		var ship_damage = _ships_damaged.get(ship, 0.0)
		ships_damaged[ship_name] = ship_damage + damage
		_ships_damaged[ship] = ship_damage + damage
		if ship.team.team_id != _ship.team.team_id:
			xp_damage += _damage_xp(ship, damage)

func _damage_xp(victim: Ship, damage: float) -> float:
	return XP_SCALE * damage / victim.health_controller.max_hp \
		* XP_DAMAGE / _ship.tier * pow(XP_DAMAGE_TIER_STEP, victim.tier - _ship.tier)

func add_potential(damage: float, source: Ship) -> void:
	potential_damage += damage
	var src := "none" if source == null else String(Ship.ShipClass.keys()[source.ship_class])
	potential_from[src] = float(potential_from.get(src, 0.0)) + damage
	var tier_gap: int = source.tier - _ship.tier if source != null else 0
	xp_potential += damage * XP_POTENTIAL / _ship.tier * pow(XP_POTENTIAL_TIER_STEP, tier_gap)

## Records a hit event and updates all relevant stats.
## Called from C++ ProjectileManager to consolidate all stat tracking.
## [param hit_type] NativeArmorInteraction result code
## [param damage] Amount of damage dealt
## [param is_secondary] Whether this was a secondary battery hit
## [param position] World position of the hit
## [param sunk] Whether this hit caused the target to sink
## [param damaged_ship] The ship that was damaged
func record_hit(hit_type: int, damage: float, is_secondary: bool, position: Vector3, sunk: bool, damaged_ship: Ship) -> void:
	# Track total damage
	total_damage += damage
	if not is_secondary:
		GunneryCalibration.on_hit(_ship, damaged_ship, hit_type, damage)

	# --- Replay recording (v3) -----------------------------------------------
	# Emit a SHELL_DAMAGE event so a replay can rebuild stats counters as the
	# playhead advances. Recorder lives at /root/ReplayRecorder when active.
	if _ship and _ship.is_inside_tree():
		var tree := _ship.get_tree()
		if tree:
			var recorder := tree.root.get_node_or_null("ReplayRecorder")
			if recorder:
				recorder.record_shell_damage(_ship, damaged_ship, hit_type, damage, is_secondary, position)

	# Track damage by weapon type
	if is_secondary:
		sec_damage += damage
		secondary_count += 1
	else:
		main_damage += damage
		main_hits += 1
		if is_instance_valid(damaged_ship) and damaged_ship.stats != null:
			damaged_ship.stats.main_taken += damage

	# Track hit type counter
	var counter_name: String = HIT_TYPE_COUNTERS.get(hit_type, "")
	if counter_name != "":
		var full_name := ("sec_" + counter_name) if is_secondary else counter_name
		set(full_name, get(full_name) + 1)

	# Frags are credited in GameServer.credit_kill.
	if sunk:
		damage_events.append({
			"type": "sunk"
		})

	# Record damage event for UI processing
	damage_events.append({
		"type": "hit",
		"hit_type": hit_type,
		"sec": is_secondary,
		"damage": damage,
		"position": position
	})

	# Track ship damage by name
	if damaged_ship:
		# # var ship_name: String = damaged_ship.name if damaged_ship.name != "" else "Unknown"
		# var ship_name = damaged_ship.name + ": " + damaged_ship.ship_name
		# var ship_damage = _ships_damaged.get(damaged_ship, 0.0)
		# ships_damaged[ship_name] = ship_damage + damage
		# _ships_damaged[damaged_ship] = ship_damage + damage
		damage_ship(damaged_ship, damage)

	# spotted_by is whoever holds the target right now — LOS, hydro/radar ping, or
	# aircraft (credited to their carrier). Cleared when the contact breaks, so
	# this only pays out for damage taken while the target was lit.
	if damaged_ship:
		var spotter = damaged_ship.concealment.spotted_by
		if spotter and spotter != _ship:
			spotter.stats.spotting_damage += damage
			spotter.stats.xp_spot += XP_SPOT * spotter.stats._damage_xp(damaged_ship, damage)

## Server-side only: the XP accumulators are not synced.
func xp_breakdown() -> Dictionary:
	return {
		"xp_damage": roundi(xp_damage),
		"xp_kills": roundi(XP_SCALE * XP_KILL * frags),
		"xp_spot": roundi(xp_spot),
		"xp_potential": roundi(xp_potential),
	}

func xp() -> int:
	var total := 0
	for part: int in xp_breakdown().values():
		total += part
	return total

func record_potential_damage(damage: float, position: Vector3, caliber: float):
	var server: GameServer = _ship.get_tree().root.get_node_or_null("/root/Server")
	assert(server != null, "server not found")
	var enemy_ships = server._get_team((_ship.team.team_id + 1) % 2)
	for ship in enemy_ships:
		if ship.global_position.distance_to(position) < 500:
			# var radius_mod = caliber / HPManager.SHELL_DAMAGE_RADIUS_MOD
			# var dmg_mod = clamp(ship.beam / radius_mod, 0.0, 1.0)
			# damage *= dmg_mod
			ship.stats.add_potential(damage, _ship)
			ship.stats.damage_events.append({
				"type": "potential",
				"damage": damage,
				"position": position
			})
	# damage_events.append({
	# 	"type": "potential",
	# 	"damage": damage,
	# 	"position": position
	# })

func to_dict() -> Dictionary:
	var _damage_events = damage_events.duplicate()
	damage_events.clear()
	return {
		"td": total_damage,
		"p": penetration_count,
		"op": overpen_count,
		"s": shatter_count,
		"r": ricochet_count,
		"sh": secondary_count,
		"c": citadel_count,
		"co": citadel_overpen_count,
		"pp": partial_pen_count,
		"f": frags,
		"mh": main_hits,
		"sp": sec_penetration_count,
		"sop": sec_overpen_count,
		"ss": sec_shatter_count,
		"sr": sec_ricochet_count,
		"sc": sec_citadel_count,
		"sco": sec_citadel_overpen_count,
		"spp": sec_partial_pen_count,
		"st": sec_damage,
		"mtd": main_damage,
		"de": _damage_events,
		"fd": fire_damage,
		"fld": flood_damage
	}

func from_dict(data: Dictionary):
	total_damage = data.get("td", 0)
	penetration_count = data.get("p", 0)
	overpen_count = data.get("op", 0)
	shatter_count = data.get("s", 0)
	ricochet_count = data.get("r", 0)
	secondary_count = data.get("sh", 0)
	citadel_count = data.get("c", 0)
	citadel_overpen_count = data.get("co", 0)
	partial_pen_count = data.get("pp", 0)
	frags = data.get("f", 0)
	main_hits = data.get("mh", 0)
	sec_penetration_count = data.get("sp", 0)
	sec_overpen_count = data.get("sop", 0)
	sec_shatter_count = data.get("ss", 0)
	sec_ricochet_count = data.get("sr", 0)
	sec_citadel_count = data.get("sc", 0)
	sec_citadel_overpen_count = data.get("sco", 0)
	sec_partial_pen_count = data.get("spp", 0)
	sec_damage = data.get("st", 0)
	main_damage = data.get("mtd", 0)
	damage_events += data.get("de", [])
	fire_damage = data.get("fd", 0)
	flood_damage = data.get("fld", 0)


func to_bytes() -> PackedByteArray:
	var writer = StreamPeerBuffer.new()

	writer.put_float(total_damage)
	writer.put_float(potential_damage)
	writer.put_32(penetration_count)
	writer.put_32(overpen_count)
	writer.put_32(shatter_count)
	writer.put_32(ricochet_count)
	writer.put_32(citadel_count)
	writer.put_32(citadel_overpen_count)
	writer.put_32(partial_pen_count)

	writer.put_32(secondary_count)
	writer.put_32(frags)
	writer.put_32(main_hits)

	writer.put_32(sec_penetration_count)
	writer.put_32(sec_overpen_count)
	writer.put_32(sec_shatter_count)
	writer.put_32(sec_ricochet_count)
	writer.put_32(sec_citadel_count)
	writer.put_32(sec_citadel_overpen_count)
	writer.put_32(sec_partial_pen_count)

	writer.put_float(sec_damage)
	writer.put_float(main_damage)

	writer.put_32(torpedo_count)
	writer.put_float(torpedo_damage)

	writer.put_32(spotting_count)
	writer.put_float(spotting_damage)

	# Damage events
	writer.put_32(damage_events.size())
	for event in damage_events:
		writer.put_var(event)
	damage_events.clear()

	writer.put_32(fire_count)
	writer.put_float(fire_damage)
	writer.put_32(flood_count)
	writer.put_float(flood_damage)

	writer.put_var(ships_damaged)

	return writer.get_data_array()

func from_bytes(b: PackedByteArray) -> void:
	var reader = StreamPeerBuffer.new()
	reader.data_array = b
	total_damage = reader.get_float()
	potential_damage = reader.get_float()
	penetration_count = reader.get_32() # these could be u16 to save bandwidth
	overpen_count = reader.get_32()
	shatter_count = reader.get_32()
	ricochet_count = reader.get_32()
	citadel_count = reader.get_32()
	citadel_overpen_count = reader.get_32()
	partial_pen_count = reader.get_32()

	secondary_count = reader.get_32()
	frags = reader.get_32()
	main_hits = reader.get_32()

	sec_penetration_count = reader.get_32()
	sec_overpen_count = reader.get_32()
	sec_shatter_count = reader.get_32()
	sec_ricochet_count = reader.get_32()
	sec_citadel_count = reader.get_32()
	sec_citadel_overpen_count = reader.get_32()
	sec_partial_pen_count = reader.get_32()
	sec_damage = reader.get_float()
	main_damage = reader.get_float()

	torpedo_count = reader.get_32()
	torpedo_damage = reader.get_float()

	spotting_count = reader.get_32()
	spotting_damage = reader.get_float()

	# Damage events
	var de_size = reader.get_32()
	for i in range(de_size):
		var event_dict: Dictionary = reader.get_var()
		damage_events.append(event_dict)
	fire_count = reader.get_32()
	fire_damage = reader.get_float()
	flood_count = reader.get_32()
	flood_damage = reader.get_float()

	ships_damaged = reader.get_var()
