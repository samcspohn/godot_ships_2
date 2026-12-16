extends Node

## Central ship directory mapping canonical ship IDs to scene references and metadata.
## Accepts canonical IDs (e.g. "Yamato", "H44"), current res:// paths, UIDs, or legacy
## subfolder paths (e.g. "res://assets/Ships/Yamato/Yamato.tscn", "H44.2.tscn").

const SHIPS_DIR := "res://assets/Ships"
const ALIASES := {
	"H44.2": "H44",
}

@export var ships: Array[ShipEntry] = []

var _by_id: Dictionary = {}
var _by_id_lower: Dictionary = {}
var _indexed: bool = false
var _fallback_data_cache: Dictionary = {}


func _ready() -> void:
	_ensure_indexed()


func _ensure_indexed() -> void:
	if _indexed:
		return
	_indexed = true
	_by_id.clear()
	_by_id_lower.clear()
	for entry in ships:
		if entry == null or entry.id.is_empty():
			continue
		_by_id[entry.id] = entry
		_by_id_lower[entry.id.to_lower()] = entry.id


## Resolves a ship ID, scene path (current or legacy), or UID to a canonical ship ID.
## Returns "" if not registered.
func resolve_id(id_or_path: String) -> String:
	_ensure_indexed()
	if id_or_path.is_empty():
		return ""
	if _by_id.has(id_or_path):
		return id_or_path
	var lower := id_or_path.to_lower()
	if _by_id_lower.has(lower):
		return _by_id_lower[lower]

	var candidate := id_or_path
	if candidate.begins_with("uid://"):
		var uid_int := ResourceUID.text_to_id(candidate)
		if uid_int != ResourceUID.INVALID_ID and ResourceUID.has_id(uid_int):
			candidate = ResourceUID.get_id_path(uid_int)

	var base := candidate.get_file().get_basename()
	if ALIASES.has(base):
		base = ALIASES[base]
	if _by_id.has(base):
		return base
	var base_lower := base.to_lower()
	if _by_id_lower.has(base_lower):
		return _by_id_lower[base_lower]
	return ""


## Resolves a ship ID, current path, legacy path, or UID to a loadable res:// scene path.
## Falls back to checking the path directly (or flattened under SHIPS_DIR) for unregistered scenes.
func resolve_scene_path(id_or_path: String) -> String:
	if id_or_path.is_empty():
		return ""
	var id := resolve_id(id_or_path)
	if not id.is_empty():
		return get_scene_path(id)
	return resolve_unregistered_path(id_or_path)


## Static fallback for SceneTree tool scripts (-s) that run without autoloads.
static func resolve_unregistered_path(id_or_path: String) -> String:
	if id_or_path.is_empty():
		return ""
	if id_or_path.begins_with("uid://"):
		var uid_int := ResourceUID.text_to_id(id_or_path)
		if uid_int != ResourceUID.INVALID_ID and ResourceUID.has_id(uid_int):
			return ResourceUID.get_id_path(uid_int)
	if id_or_path.ends_with(".tscn") and ResourceLoader.exists(id_or_path):
		return id_or_path
	var base := id_or_path.get_file().get_basename()
	if ALIASES.has(base):
		base = ALIASES[base]
	if not base.is_empty():
		var flat := "%s/%s.tscn" % [SHIPS_DIR, base]
		if ResourceLoader.exists(flat):
			return flat
	return ""


## Returns the res:// scene path for a canonical ship ID.
func get_scene_path(id: String) -> String:
	_ensure_indexed()
	var entry: ShipEntry = _by_id.get(id)
	if entry == null:
		return ""
	var p := entry.scene_path
	if p.begins_with("uid://"):
		var uid_int := ResourceUID.text_to_id(p)
		if uid_int != ResourceUID.INVALID_ID and ResourceUID.has_id(uid_int):
			var resolved := ResourceUID.get_id_path(uid_int)
			if not resolved.is_empty():
				return resolved
	elif not p.is_empty() and ResourceLoader.exists(p):
		return p
	return "%s/%s.tscn" % [SHIPS_DIR, entry.id]


## Loads and returns the PackedScene for a ship ID or path (current or legacy).
func load_scene(id_or_path: String) -> PackedScene:
	var path := resolve_scene_path(id_or_path)
	if path.is_empty():
		push_error("ShipDirectory: Could not resolve ship '%s'" % id_or_path)
		return null
	return load(path) as PackedScene


## Instantiates a Ship from a ship ID or path (current or legacy).
func instantiate_ship(id_or_path: String) -> Ship:
	var scene := load_scene(id_or_path)
	if scene == null:
		return null
	return scene.instantiate() as Ship


func has_ship(id_or_path: String) -> bool:
	return not resolve_id(id_or_path).is_empty()


func get_entry(id_or_path: String) -> ShipEntry:
	var id := resolve_id(id_or_path)
	if id.is_empty():
		return null
	return _by_id.get(id)


func get_all_entries() -> Array[ShipEntry]:
	_ensure_indexed()
	return ships.duplicate()


func get_all_ids() -> Array[String]:
	_ensure_indexed()
	var out: Array[String] = []
	for entry in ships:
		if entry != null and not entry.id.is_empty():
			out.append(entry.id)
	return out


func get_all_scene_paths() -> Array[String]:
	_ensure_indexed()
	var out: Array[String] = []
	for entry in ships:
		if entry != null and not entry.id.is_empty():
			var p := get_scene_path(entry.id)
			if not p.is_empty():
				out.append(p)
	return out


func get_port_ships() -> Array[ShipEntry]:
	_ensure_indexed()
	var out: Array[ShipEntry] = []
	for entry in ships:
		if entry != null and entry.in_port:
			out.append(entry)
	return out


func get_bot_ships_by_class(ship_class: int) -> Array[String]:
	_ensure_indexed()
	var out: Array[String] = []
	for entry in ships:
		if entry != null and entry.in_bot_pool and int(entry.ship_class) == ship_class:
			out.append(entry.id)
	return out


func get_display_name(id_or_path: String) -> String:
	var entry := get_entry(id_or_path)
	if entry != null and not entry.display_name.is_empty():
		return entry.display_name
	return id_or_path.get_file().get_basename()


## Normalizes a config key (ship ID or legacy res:// path) to its canonical ship ID if registered.
func normalize_config_key(key: String) -> String:
	var id := resolve_id(key)
	return id if not id.is_empty() else key


## Returns {"id", "name", "class", "tier", "scene_path"} for any ship ID or path.
## Falls back to inspecting PackedScene state for unregistered scenes.
func get_ship_data(id_or_path: String) -> Dictionary:
	var entry := get_entry(id_or_path)
	if entry != null:
		return {
			"id": entry.id,
			"name": entry.display_name,
			"class": int(entry.ship_class),
			"tier": entry.tier,
			"scene_path": get_scene_path(entry.id),
		}
	if _fallback_data_cache.has(id_or_path):
		return _fallback_data_cache[id_or_path]

	var ship_class: int = Ship.ShipClass.CA
	var tier: int = 10
	var ship_name: String = id_or_path.get_file().get_basename()
	var found_class := false
	var found_tier := false
	var resolved := resolve_scene_path(id_or_path)
	if not resolved.is_empty() and ResourceLoader.exists(resolved):
		var scene: PackedScene = load(resolved) as PackedScene
		while scene != null and (not found_class or not found_tier):
			var state := scene.get_state()
			if state.get_node_count() == 0:
				break
			for i in state.get_node_property_count(0):
				var prop_name := state.get_node_property_name(0, i)
				if not found_class and prop_name == &"ship_class":
					ship_class = int(state.get_node_property_value(0, i))
					found_class = true
				elif not found_tier and prop_name == &"tier":
					tier = int(state.get_node_property_value(0, i))
					found_tier = true
				elif prop_name == &"ship_name":
					var v := String(state.get_node_property_value(0, i))
					if not v.is_empty():
						ship_name = v
			scene = state.get_node_instance(0)
	var data := {
		"id": ship_name,
		"name": ship_name,
		"class": ship_class,
		"tier": tier,
		"scene_path": resolved,
	}
	_fallback_data_cache[id_or_path] = data
	return data
