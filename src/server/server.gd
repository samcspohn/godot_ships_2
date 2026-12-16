# src/server/game_server.gd
extends Node

class_name GameServer

# Use GameSettings for player ship configs
var players = {}
var player_info = {}
var game_world = null
var spawn_point = null
var team_info = null
var team_file_path = ""
var team = {}
var players_spawned_bots = false  # Track if bots have been spawned for single player
var teams: Array[TeamState] = [TeamState.new(0), TeamState.new(1)]
## A ship that was, or is being, directly observed - it went dark in front of
## someone, or a sensor is holding it. This is the normal case.
const LKP_SOURCE_OBSERVED: String = "observed"
## A ship located only by the flash of a salvo it fired from concealment. Real
## intel, but a single frozen instant rather than a track.
const LKP_SOURCE_GUNFIRE: String = "gunfire"
const HYDRO_LKP_INTERVAL: float = 4.0       # Seconds between frozen-position refreshes
# How long a carrier stays revealed after putting aircraft in the air. Deliberately
# equal to HYDRO_LKP_INTERVAL so the contact reads as exactly one LKP refresh -
# it appears, holds frozen for one interval, and goes out, rather than tracking.
const AIRCRAFT_LAUNCH_REVEAL_TIME: float = 4.0
const CLUSTER_DISTANCE: float = 4000.0
var players_size = 0
var team_spawn_counts = {}  # Track how many players have spawned per team for even distribution
var team_spawn_slots = {}  # Pre-shuffled spawn slot indices per team
const BOT_SHIP_CONFIG_PATH := "res://bot_ship_config.cfg"


var map: Map = null

# Shared threat registry — every bot holds a pointer into a bin here instead
# of maintaining its own threat list.  Bots subscribe with their
# (team_id, effective_radius); the global tick below republishes enemy
# positions once per THREAT_UPDATE_INTERVAL frames.
var threat_registry: ThreatRegistry = ThreatRegistry.new()
## Every live ship once a frame, for the bots' navigators to avoid.
var ship_registry: ShipRegistry = ShipRegistry.new()
## team_id -> spawn slots of that team's ships the other team has not yet seen:
## anonymous references, a direction to expect enemies from and nothing more.
var spawn_refs: Dictionary = {}
## team_id -> {enemy Ship: true}: every enemy that team has seen.
var identified: Dictionary = {}
## Weight ceiling and floor for a presumed contact in the threat picture. A
## guess never pushes a route as hard as a ship somebody is actually looking at,
## and never stops counting entirely either - the ship is out there whether or
## not anyone can say where.
const PRESUMED_THREAT_WEIGHT_MAX: float = 0.6
const PRESUMED_THREAT_WEIGHT_MIN: float = 0.15
const THREAT_UPDATE_INTERVAL: int = 4
const REACH_SWEEP_INTERVAL: int = 12
## The detection grid is redone once an enemy has moved this far: one field cell.
const REACH_MOVE_THRESHOLD_M: float = 100.0
var _reach_prebuilt: bool = false
const THREAT_STALE_DECAY_SECONDS: float = 100.0
## Stealth routing keeps this many seconds of a seen ship's sailing out of its circle.
const THREAT_LEAD_S: float = 10.0
## An unseen ship's circle grows in steps this size, so routers rebuild on whole steps.
const THREAT_GROW_STEP_M: float = 100.0
## An inferred spotter's certainty runs out over this long.
const INFERRED_DECAY_SECONDS: float = 30.0
## Fraction of a carried-but-inactive radar / hydro range that still gets
## stamped as a threat circle. Below 1.0 because the bubble is conditional -
## approaching one should cost a spotter something, but not as much as a
## consumable that is already lit. See _force_spot_reach.
const LATENT_FORCE_SPOT_FACTOR: float = 0.9
## A last-known contact's radar/hydro bubble outlives its concealment circle:
## it shrinks over RADAR_DECAY_SECONDS to RADAR_DECAY_FLOOR and holds there.
const RADAR_DECAY_SECONDS: float = 200.0
const RADAR_DECAY_FLOOR: float = 0.6

# Match state
var match_active: bool = false
var match_ended: bool = false
var match_end_timer: float = 0.0
## Spotting runs on every Nth physics frame; visibility holds in between.
const SPOT_EVERY_FRAMES: int = 2
const MATCH_END_DELAY: float = 5.0  # Seconds to wait after last kill before showing end screen
const MATCH_DURATION: float = 20.0 * 60.0  # 20 minutes
var match_elapsed: float = 0.0
var _match_timer_sync_timer: float = 0.0
const MATCH_TIMER_SYNC_INTERVAL: float = 5.0
const POINTS_WIN: int = 1000
## Every team gains POINTS_TICK every POINTS_TICK_S, standing in for capture points.
const POINTS_TICK: int = 2
const POINTS_TICK_S: float = 6.0
var _points_accrued_s: float = 0.0
# WoWS Random/Co-op values. CV is unsourced; uses BB.
const KILL_POINTS_GAINED: Dictionary = {
	Ship.ShipClass.BB: 40,
	Ship.ShipClass.CA: 35,
	Ship.ShipClass.DD: 30,
	Ship.ShipClass.CV: 40,
}
const KILL_POINTS_LOST: Dictionary = {
	Ship.ShipClass.BB: 60,
	Ship.ShipClass.CA: 50,
	Ship.ShipClass.DD: 45,
	Ship.ShipClass.CV: 60,
}

var all_players_spawned: bool = false
# When running the server from the editor, don't end/reset the match on disconnect
# so a single debugged client leaving doesn't tear everything down.
var _debug_keep_alive: bool = OS.has_feature("editor")
var spectators: Dictionary[int, bool] = {}
## No human plays this match: it ends when its last spectator leaves.
var _spectated := false
const SPECTATOR_PARAMS_INTERVAL_MS: int = 250
var _spectator_params_sent: Dictionary[String, PackedByteArray] = {}
var _spectator_params_next_ms: int = 0
var _sync_queue: Dictionary[String, Array] = {}
var _sync_per_frame: int = 1
var _sync_seq: int = 0
var _last_ship_seq: Dictionary[String, int] = {}
const SYNC_CHUNK_MAX_BYTES: int = 1200
var bot_match: bool = CmdArgs.has("--botmatch")
var scenario: BotScenario = null
var _sunk_at: Dictionary[Ship, float] = {}
const MATCHMAKER_HEARTBEAT_INTERVAL: float = 5.0  # seconds between registration pings
var matchmaker_heartbeat_timer: float = 0.0

func _ready():
	multiplayer.peer_connected.connect(_on_peer_connected)
	multiplayer.peer_disconnected.connect(_on_peer_disconnected)

	process_physics_priority = 100 # Run after other scripts
	BotTiming.on = CmdArgs.has("--bot-timing") or CmdArgs.has("--metrics")
	if CmdArgs.has("--gd-profile"):
		EngineDebugger.profiler_enable("scripts", true)
	# Create the game world as a separate entity
	game_world = preload("res://src/Maps/game_world.tscn").instantiate()
	add_child(game_world)
	spawn_point = game_world.get_child(1)
	map = load("res://src/Maps/map.tscn").instantiate()
	game_world.get_node("Env").add_child(map)
	print("Game server started and world loaded")

	# Build the navigation SDF map for bot AI (must happen before bots spawn)
	if map.islands.size() > 0:
		NavigationMapManager.build_map(
			map.islands,
			Rect2(-17500, -17500, 35000, 35000)
		)
		if _Utils.authority():
			NavigationMapManager.build_visibility()
	else:
		push_warning("Server: No islands found on map — NavigationMap not built")

	# # Wait a frame for the world to fully initialize
	# await get_tree().process_frame

	# # Take the map snapshot only on the server
	# if multiplayer.is_server():
	# 	await Minimap.server_take_map_snapshot(get_viewport())

	# Register with the matchmaker so it knows this server is available
	_notify_matchmaker_available()

	# Tell TorpedoManager to find the new server node (needed after scene reload)
	(TorpedoManager as _TorpedoManager).reacquire_server()

	# The bot aim solver caches buckets in statics, which survive the scene
	# reload the last match ended with. Anything still queued there points at
	# ships from that match, and the first contact of this one would walk into
	# a freed instance.
	BotGunnery.clear_all()
	_clear_match_metrics()

	if bot_match and _Utils.authority():
		_start_bot_match.call_deferred()

var _warm_pending: Array[Ship] = []

var bot5_hub: Bot5Hub = null

## 5 for v5 bots. Per lineup entry "bot_version", else SHIPS_BOT5_TEAMS / --bot5-teams ("1", "0,1", "all").
func _bot_version(team_data: Dictionary) -> int:
	if team_data.has("bot_version"):
		return int(team_data["bot_version"])
	var teams := CmdArgs.value("--bot5-teams", OS.get_environment("SHIPS_BOT5_TEAMS"))
	if teams == "":
		return 4
	if teams == "all" or str(team_data.get("team", "")) in teams.split(","):
		return 5
	return 4

func _bot5() -> Bot5Hub:
	if bot5_hub == null or not is_instance_valid(bot5_hub):
		bot5_hub = Bot5Hub.new()
		bot5_hub.name = "Bot5Hub"
		bot5_hub.server = self
		add_child(bot5_hub)
	return bot5_hub

## Queues `ship` for the start-of-life loads (gunnery tables, damage grids, ray
## tables, gun-table registration) so none of them lands on the first sighting.
func _queue_warm(ship: Ship) -> void:
	_warm_pending.append(ship)
	if _warm_pending.size() == 1:
		_warm_gunnery()

func _warm_gunnery() -> void:
	# Upgrades and skills reach the ship's stats as static mods on its next physics frame.
	await get_tree().physics_frame
	await get_tree().physics_frame
	var ships := _warm_pending.duplicate()
	_warm_pending.clear()
	var t0 := Time.get_ticks_msec()
	var tw := Time.get_ticks_msec()
	var parts := []
	for t in teams:
		t.ships = _get_team(t.id)
	var all_ships: Array = []
	for t in teams:
		all_ships.append_array(t.ships)
	var v4 := all_ships.any(func(s): return is_instance_valid(s) and s.get_node_or_null("Modules/BotController") != null)
	GunneryCalibration.model = v4
	if v4:
		BotGunnery.warm(all_ships)
		parts.append("gunnery %d" % (Time.get_ticks_msec() - tw))
		tw = Time.get_ticks_msec()
		BotBehavior.warm_dps_curves(all_ships)
		parts.append("dps_curves %d" % (Time.get_ticks_msec() - tw))
		tw = Time.get_ticks_msec()
		BotBehavior.warm_proxy_curves(self, all_ships)
		parts.append("proxy_curves %d" % (Time.get_ticks_msec() - tw))
	else:
		parts.append("no v4 bots")
	tw = Time.get_ticks_msec()
	if PointTables.point_tables_on():
		PointTables.start_runtime_tables(all_ships)
	parts.append("point_jobs %d" % (Time.get_ticks_msec() - tw))
	tw = Time.get_ticks_msec()
	var brawlers := []
	for s in all_ships:
		var bc = s.get_node_or_null("Modules/BotController")
		if bc != null and bc.behavior != null and bc.behavior.brawler():
			brawlers.append(s.ship_name)
	parts.append("brawler %d %s" % [Time.get_ticks_msec() - tw, brawlers])
	tw = Time.get_ticks_msec()
	_sweep_reach_fields()
	parts.append("reach %d" % (Time.get_ticks_msec() - tw))
	if bot5_hub != null:
		tw = Time.get_ticks_msec()
		var ready := bot5_hub.prepare()
		parts.append("bot5 %d%s" % [Time.get_ticks_msec() - tw, "" if ready else " (map not ready)"])
	print("Warmed %d ships' gunnery and reach tables in %d ms (%s)" % [ships.size(), Time.get_ticks_msec() - t0, ", ".join(parts)])

func _start_bot_match() -> void:
	var path := CmdArgs.value("--botmatch", "user://team_info.json")
	var file := FileAccess.open(path, FileAccess.READ)
	if file == null:
		push_error("botmatch: cannot open lineup " + path)
		get_tree().quit(1)
		return
	team_info = JSON.parse_string(file.get_as_text())
	if not team_info is Dictionary or not team_info.has("team"):
		push_error("botmatch: lineup has no \"team\" key: " + path)
		get_tree().quit(1)
		return
	var seed_arg := CmdArgs.value("--seed")
	if seed_arg != "":
		seed(int(seed_arg))
	_spawn_lineup()
	print("botmatch: %d bots from %s" % [players.size(), path])
	for p_name in players:
		var p: Ship = players[p_name][0]
		print("botmatch: spawn %s %s %s team %d slot %d" % [p_name, p.ship_name, Ship.ShipClass.keys()[p.ship_class],
			p.team.team_id, team_info["team"][p_name].get("spawn_position", -1)])

## The matchmaker's all-bot lineup, watched by the spectator who asked for it.
func _start_spectated_match() -> void:
	var file := FileAccess.open("user://team_info.json", FileAccess.READ)
	team_info = JSON.parse_string(file.get_as_text()) if file != null else null
	if not team_info is Dictionary or not team_info.has("team"):
		push_error("spectated match: no lineup in user://team_info.json")
		return
	_spectated = true
	_spawn_lineup()

func _spawn_lineup() -> void:
	_assign_matchmaker_spawns(team_info["team"])
	for p_name in team_info["team"]:
		team_info["team"][p_name]["is_bot"] = true
		spawn_player(ship_id, p_name)
	players_spawned_bots = true
	_begin_replay()
	if team_info.has("scenario"):
		scenario = BotScenario.new(team_info["scenario"])
		scenario.start(self)

## The matchmaker's deal (classes shuffled, each class shuffled), but every
## class is spread evenly down the line with a random phase, so unequal class
## counts do not bunch the leftovers at one end. One seed for both teams so a
## mirrored lineup spawns mirrored.
func _assign_matchmaker_spawns(roster: Dictionary) -> void:
	var by_team: Dictionary = {}
	for p_name in roster:
		if roster[p_name].has("spawn_position"):
			return
		by_team.get_or_add(str(roster[p_name]["team"]), []).append(p_name)
	var shuffle_seed := randi()
	for t in by_team:
		var rng := RandomNumberGenerator.new()
		rng.seed = shuffle_seed
		var classes: Array = [[], [], [], []]
		for p_name in by_team[t]:
			classes[_scene_ship_class(roster[p_name]["ship"])].append(p_name)
		var keyed: Array = []
		for c in classes:
			_rng_shuffle(c, rng)
			var phase := rng.randf()
			for k in c.size():
				keyed.append([(k + phase) / c.size(), rng.randf(), c[k]])
		keyed.sort()
		for slot in keyed.size():
			roster[keyed[slot][2]]["spawn_position"] = slot

static func _rng_shuffle(a: Array, rng: RandomNumberGenerator) -> void:
	for i in range(a.size() - 1, 0, -1):
		var j := rng.randi_range(0, i)
		var tmp = a[i]
		a[i] = a[j]
		a[j] = tmp

static func _scene_ship_class(path: String) -> int:
	var scene: PackedScene = load(path)
	while scene != null:
		var state := scene.get_state()
		for i in state.get_node_property_count(0):
			if state.get_node_property_name(0, i) == &"ship_class":
				return state.get_node_property_value(0, i)
		scene = state.get_node_instance(0)
	return Ship.ShipClass.CA

@rpc("any_peer", "call_remote", "reliable")
func request_spectate() -> void:
	var id := multiplayer.get_remote_sender_id()
	spectators[id] = true
	if players.is_empty() and not bot_match:
		_start_spectated_match()
	for p_name in players:
		var p: Ship = players[p_name][0]
		spawn_players_client.rpc_id(id, players[p_name][2], p.name, p.global_position,
			p.global_rotation.y, p.team.team_id, players[p_name][1], true)
		sync_skills.rpc_id(id, p.name, p.skills.ids())
	_sync_match_timer.rpc_id(id, match_elapsed)
	_spectator_params_sent.clear()
	print("Spectator joined: ", id)

func _on_peer_connected(id):
	print("Peer connected: ", id)

	#join_game.rpc_id(id)
	#spawn_player(id, str(id))
	# Wait for them to register before spawning

func _on_peer_disconnected(id):
	print("Peer disconnected: ", id)
	if spectators.erase(id):
		if _spectated and spectators.is_empty() and not _debug_keep_alive:
			if not match_complete:
				match_ended = true
				_end_match_abandoned()
				match_complete = true
			_reset_server()
		return
	if _debug_keep_alive:
		print("Editor/debug build: keeping match alive despite disconnect")
		return
	if not match_complete:
		# Mid-match: mark disconnected human player as having left, then check if all are gone.
		for p_name in players:
			if players[p_name][2] == id:
				var ship: Ship = players[p_name][0]
				if not ship.team.is_bot and not _players_quit.has(p_name):
					_players_quit.append(p_name)
					print("Player ", p_name, " disconnected mid-match (treated as quit)")
				break
		_check_all_players_quit()
	else:
		# After match is complete, check if all human players have left.
		var humans_remaining = 0
		for p_name in players:
			var p = players[p_name]
			var ship: Ship = p[0]
			if not ship.team.is_bot:
				var peer_id = p[2]
				if peer_id != id and multiplayer.get_peers().has(peer_id):
					humans_remaining += 1
		if humans_remaining == 0:
			print("All human players disconnected, resetting immediately")
			_reset_server()

@rpc("any_peer", "call_remote", "reliable")
func reconnect(id, player_name):
	# Handle player reconnection
	if players.has(player_name):
		var player_data = players[player_name]
		var player: Ship = player_data[0]
		player.peer_id = id
		players[player_name][2] = id  # Update stored peer ID
		# Notify other players of the reconnection if needed
		print("Player ", player_name, " reconnected with ID ", id)
		validate_connection.rpc_id(id)
	else:
		print("No existing player data for ", player_name)
		# spawn_player(id, player_name)

@rpc("authority", "call_remote", "reliable")
func validate_connection():
	# Implement validation logic if needed
	NetworkManager.player_controller_connected = true

# var bot_id: int = 0
var ship_id: int = 0

func spawn_player(id, player_name):
	print("spawn_player called with ID: ", id, ", player_name: ", player_name)

	# Check for team file argument
	if team_info == null:
		team_file_path = "user://team_info.json"
		if FileAccess.file_exists(team_file_path):
			var file = FileAccess.open(team_file_path, FileAccess.READ)
			var content = file.get_as_text()
			var json = JSON.new()
			var err = json.parse(content)
			if err != OK:
				push_error("Failed to parse team info file")
				return
			# Load team info from file
			team_info = json.get_data()
			file.close()
			print("Loaded team info: ", team_info)
			print("Team info keys: ", team_info["team"].keys() if team_info.has("team") else "No team key")

	# team_info = {
	# 	"team": {
	# 		"1": {
	# 			"team": 1,
	#			"player_id": 0, // player_name
	# 			"ship": "res://scenes/ship.tscn"
	# 		},
	# 		"2": {
	# 			"team": 2,
	#			"player_id": 1, // player_name
	# 			"ship": "res://scenes/ship.tscn"
	# 		}
	# 	}
	# }
	if players.has(player_name):
		return

	#join_game.rpc_id(id)

	if not team_info or not team_info.has("team"):
		push_error("No team info available for player: " + str(player_name))
		return

	if not team_info["team"].has(player_name):
		push_error("Player " + str(player_name) + " not found in team info. Available keys: " + str(team_info["team"].keys()))
		return

	var team_data = team_info["team"][player_name]

	var ship = ShipDirectory.normalize_config_key(String(team_data["ship"]))
	var is_bot = team_data.get("is_bot", false)
	var player: Ship = ShipDirectory.instantiate_ship(ship)
	player.peer_id = id
	#print(player_name)
	player.name = player_name
	player._enable_weapons()

	# Seed bot ship config from the human player's settings when no bot config exists.
	if not is_bot:
		_ensure_bot_ship_config_file(player_name)

	# Load and apply saved upgrades/skills for humans and bots.
	call_deferred("_apply_config_and_sync_skills", player, player_name, ship, is_bot)


	if !team.has(team_data["team"]):
		team[team_data["team"]] = {}
	team[team_data["team"]][id] = player


	var team_id = int(team_data["team"])
	var team_: TeamEntity = preload("res://src/teams/TeamEntity.tscn").instantiate()
	team_.team_id = team_id
	team_.is_bot = is_bot
	print("server: Assigning team ID ", team_id, " team.team_id ", team_.team_id, " to player ID ", id, " (is_bot=", is_bot, ")")
	player.get_node("Modules").add_child(team_)
	player.team = team_


	# If it's a bot, add bot AI controller instead of player controller
	if is_bot and _bot_version(team_data) == 5 and player.ship_class != Ship.ShipClass.CV:
		_bot5().add_ship(player, team_data)
	elif is_bot:
		var bot_controller = preload("res://src/ship/bot_controller_v4.tscn").instantiate()
		bot_controller.name = "BotController"
		match player.ship_class:
			Ship.ShipClass.DD:
				bot_controller.behavior = DDBehavior.new()
			Ship.ShipClass.BB:
				bot_controller.behavior = BBBehavior.new()
			Ship.ShipClass.CA:
				bot_controller.behavior = CABehavior.new()
			Ship.ShipClass.CV:
				bot_controller.behavior = CVBehavior.new()
		# How good this bot is meant to be. Absent from a lineup means REGULAR,
		# which is exactly how every bot behaved before aptitude existed, so old
		# match configs keep working untouched.
		bot_controller.behavior.aptitude = BotAptitude.from_config(
			team_data.get("aptitude", BotAptitude.Level.REGULAR))
		# bot_controller.behavior = BotBehavior.new()  # Use generic behavior for now, can be customized based on ship class or other factors
		player.get_node("Modules").add_child(bot_controller)
		bot_controller._ship = player
		bot_controller.bot_id = ship_id
	else:
		# Only add player control for human players
		var controller = preload("res://scenes/player_control.tscn").instantiate()
		# controller.name = str(id)
		controller.name = "PlayerControl"
		player.get_node("Modules").add_child(controller)
		player.control = controller
		controller.ship = player

	ship_id += 1
	player.id = ship_id

	# Add to world - note game_world is a child of this node
	players[player_name] = [player, ship, id]

	# Track consumable state changes so off-screen friendlies get full syncs
	# Deferred because consumable_manager is @onready (null until _ready())
	call_deferred("_connect_consumable_signals", player)

	var spawn_map = get_node("GameWorld/Env").get_child(0)
	var team_spawn_point: Vector3 = (spawn_map.get_node("Spawn").get_child(team_id) as Node3D).global_position

	if team_info["team"].size() <= 4:
		team_spawn_point *= 0.15

	var right_of_spawn = Vector3.UP.cross(team_spawn_point).normalized()

	# Calculate spawn position
	# Count total players on this team from team_info
	var team_player_count = 0
	for team_player_id in team_info["team"]:
		var player_data = team_info["team"][team_player_id]
		if int(player_data["team"]) == team_id:
			team_player_count += 1

	# Check if spawn_position is provided in team_info (from matchmaker)
	var spawn_index: int
	var player_team_data = team_info["team"].get(player_name, {})
	if player_team_data.has("spawn_position"):
		# Use the pre-assigned spawn position from matchmaker
		spawn_index = player_team_data["spawn_position"]
	else:
		# Fallback to old random slot system for backwards compatibility
		if not team_spawn_slots.has(team_id):
			var slots = []
			for i in range(team_player_count):
				slots.append(i)
			slots.shuffle()
			team_spawn_slots[team_id] = slots
			team_spawn_counts[team_id] = 0

		var slot_index = team_spawn_counts[team_id]
		spawn_index = team_spawn_slots[team_id][slot_index]
		team_spawn_counts[team_id] += 1

	var spawn_offset: float
	if team_player_count <= 1:
		spawn_offset = 0.0
	else:
		# Distribute evenly from -10000 to 10000
		spawn_offset = -10000.0 + (spawn_index * 20000.0 / (team_player_count - 1))

	var spawn_pos = right_of_spawn * spawn_offset + team_spawn_point
	spawn_pos.y = 0
	spawn_point.add_child(player)
	if _Utils.authority():
		_queue_warm(player)
	player.position = spawn_pos
	spawn_pos = player.global_position
	var refs: PackedVector2Array = spawn_refs.get(team_id, PackedVector2Array())
	refs.append(Vector2(spawn_pos.x, spawn_pos.z))
	spawn_refs[team_id] = refs
	player.physics_interpolation_mode = Node.PHYSICS_INTERPOLATION_MODE_OFF
	var rot_y = atan2(-team_spawn_point.x, team_spawn_point.z)
	player.rotation.y = rot_y

	#join_game.rpc_id(id)
	for p_name in players:
		var p: Ship = players[p_name][0]
		var p_ship = players[p_name][1]
		var pid = players[p_name][2]
		# notify new client of current players
		if not is_bot:
			spawn_players_client.rpc_id(id, pid,p.name, p.global_position, p.global_rotation.y, p.team.team_id, p_ship, p.team.is_bot)
			sync_skills.rpc_id(id, p.name, p.skills.ids())
		#notify current players of new player
		if not p.team.is_bot:
			spawn_players_client.rpc_id(pid, id, player.name, spawn_pos, rot_y, team_id, ship, is_bot)

	#spawn_players_client.rpc_id(id, id,player_name,spawn_pos)

	# Check if this is single player and spawn bots (only for human players, not bots)
	if team_info and team_info.has("team") and not is_bot:
		var is_single_player = false
		var bot_count = 0

		# Check if any team member is a bot to determine if this is single player
		for team_player_id in team_info["team"]:
			var player_data = team_info["team"][team_player_id]
			if player_data.get("is_bot", false):
				is_single_player = true
				bot_count += 1

		# If this is single player mode and this is the human player, spawn all bots
		if is_single_player and not players_spawned_bots:
			print("Spawning ", bot_count, " bots for single player mode")
			for team_player_id in team_info["team"]:
				var player_data = team_info["team"][team_player_id]
				if player_data.get("is_bot", false):
					# Spawn bot with unique ID
					print("Spawning bot: ID=", team_player_id, ", player_name=", team_player_id, ", ship=", player_data["ship"])
					spawn_player(ship_id, team_player_id)
			players_spawned_bots = true
	match_active = true
	match_elapsed = 0.0
	_match_timer_sync_timer = 0.0
	_sync_match_timer.rpc(0.0)
	# --- Replay: begin recording once ALL ships (human + bots) are in the world.
	# Guard with players_spawned_bots so the hook only fires in the human
	# player's spawn_player call AFTER the bot-spawning loop completes,
	# not in each individual bot's spawn_player call.
	if players_spawned_bots:
		_begin_replay()
		if scenario == null and not is_bot and team_info.has("scenario"):
			scenario = BotScenario.new(team_info["scenario"])
			scenario.start(self)

func _begin_replay() -> void:
	if not _Utils.authority() or CmdArgs.has("--no-replay"):
		return
	var _rr = get_node_or_null("/root/ReplayRecorder")
	if _rr != null and not _rr._match_active:
		var _all_ships: Array = []
		for _p_name in players:
			_all_ships.append(players[_p_name][0])
		_rr.begin_match(_all_ships, 0)  # map_id 0 = default map

@rpc("call_remote", "reliable")
func spawn_players_client(id, _player_name, _pos, rot_y, team_id, ship, is_bot):

	if !Minimap.is_initialized:
		Minimap.server_take_map_snapshot(get_viewport())
	if players.has(_player_name):
		return

	var player: Ship = ShipDirectory.instantiate_ship(String(ship))
	player.name = _player_name
	player.visible = false
	player.peer_id = int(id)

	player._enable_weapons()

	# Check if this is the local player or a bot by checking team info
	var is_local_player = (int(id) == multiplayer.get_unique_id())

	# Only add player control for local human player
	if is_local_player and not is_bot:
		NetworkManager.player_controller_connected = true

		var controller = preload("res://scenes/player_control.tscn").instantiate()
		controller.name = "PlayerControl"
		player.get_node("Modules").add_child(controller)
		player.control = controller
		controller.ship = player

		# # Apply any saved upgrades to the local player's ship
		# # This ensures the client-side ship has the same upgrades as configured in the menu
		# if GameSettings.player_name == _player_name and not GameSettings.ship_config.is_empty():
		# 	# Use the UpgradeManager to apply upgrades from GameSettings
		# 	var upgrade_manager = get_node_or_null("/root/UpgradeManager")
		# 	if upgrade_manager:
		# 		print("Applying client-side upgrades for player: ", _player_name)
		# 		for slot_str in GameSettings.ship_config:
		# 			var upgrade_path = GameSettings.ship_config[slot_str]
		# 			if not upgrade_path.is_empty():
		# 				var success = upgrade_manager.apply_upgrade_to_ship(player, upgrade_path)
		# 				if success:
		# 					print("Applied client-side upgrade: ", upgrade_path)
		# 				else:
		# 					push_error("Failed to apply client-side upgrade: " + upgrade_path)

	var team_: TeamEntity = preload("res://src/teams/TeamEntity.tscn").instantiate()
	team_.team_id = int(team_id)
	print("Assigning team ID ", team_id, " team.team_id ", team_.team_id, " to player ID ", id, " (is_bot=", is_bot, ")")
	team_.is_bot = is_bot
	player.get_node("Modules").add_child(team_)
	player.team = team_

	# Add to world - note game_world is a child of this node
	players[_player_name] = [player, ship, id]
	spawn_point.add_child(player)

	# Deferred so @onready vars (like consumable_manager) are ready
	# call_deferred("_connect_consumable_signals", player)
	player.rotation.y = rot_y
	#player.global_position = pos


func _ensure_bot_ship_config_file(player_name: String) -> void:
	if FileAccess.file_exists(BOT_SHIP_CONFIG_PATH):
		print("Using existing bot ship config: ", BOT_SHIP_CONFIG_PATH)
		return

	var player_config_path := "user://%s.cfg" % player_name
	var config := ConfigFile.new()
	var err := config.load(player_config_path)
	if err != OK:
		push_error("Failed to load player config for bot ship config copy: " + player_config_path + " error=" + str(err))
		return

	err = config.save(BOT_SHIP_CONFIG_PATH)
	if err != OK:
		push_error("Failed to save bot ship config to: " + BOT_SHIP_CONFIG_PATH + " error=" + str(err))
		return

	print("Copied player ship config to bot ship config: ", BOT_SHIP_CONFIG_PATH)


func _load_ship_config_from_file(config_path: String) -> Dictionary:
	var config := ConfigFile.new()
	var err := config.load(config_path)
	if err != OK:
		push_error("Failed to load ship config: " + config_path + " error=" + str(err))
		return {}

	var ship_config := {}
	if config.has_section("ships"):
		for ship_key in config.get_section_keys("ships"):
			ship_config[ShipDirectory.normalize_config_key(ship_key)] = config.get_value("ships", ship_key, {})

	return {
		"selected_ship": ShipDirectory.normalize_config_key(String(config.get_value("game", "selected_ship", ""))),
		"ship_config": ship_config,
	}


func _apply_config_and_sync_skills(ship: Ship, player_name: String, ship_path: String, is_bot: bool) -> void:
	_load_and_apply_player_config(ship, player_name, ship_path, is_bot)
	if not is_instance_valid(ship):
		return
	var ids := ship.skills.ids()
	for p_name in players:
		var p: Ship = players[p_name][0]
		if not p.team.is_bot:
			sync_skills.rpc_id(players[p_name][2], ship.name, ids)
	for sid in spectators:
		sync_skills.rpc_id(sid, ship.name, ids)

@rpc("authority", "call_remote", "reliable")
func sync_skills(_player_name: String, ids: PackedStringArray) -> void:
	if players.has(_player_name):
		(players[_player_name][0] as Ship).skills.set_ids(ids)

# Function to load and apply player or bot config
func _load_and_apply_player_config(ship: Ship, player_name: String, ship_path: String = "", is_bot: bool = false) -> void:
	if player_name.is_empty() or not ship:
		return

	var config_path := BOT_SHIP_CONFIG_PATH if is_bot else "user://%s.cfg" % player_name
	print("Loading config for player: ", player_name, " from ", config_path)

	var settings := _load_ship_config_from_file(config_path)
	if settings.is_empty():
		return

	var config_ship_path: String = ShipDirectory.normalize_config_key(ship_path if not ship_path.is_empty() else settings["selected_ship"])
	var ship_config: Dictionary = settings["ship_config"]

	if not ship_config.has(config_ship_path):
		print("No upgrades configured for ship: ", config_ship_path, " for player: ", player_name)
		return

	# Apply each upgrade to the ship
	var upgrades: Dictionary = ship_config[config_ship_path]
	print("Applying ", upgrades.size(), " upgrades/skills entries to ship for player: ", player_name)

	for slot_str in upgrades:
		# "threat-mod" is a dead key. Bots no longer read it — how close a ship
		# fights is deduced from its build (BotBehavior.engagement_range) — but
		# existing configs still carry one, and it is not an upgrade id.
		if slot_str == "skills" or slot_str == "threat-mod":
			continue
		var upgrade_id: String = upgrades[slot_str]
		if upgrade_id and not upgrade_id.is_empty():
			var upgrade_instance = UpgradeRegistry.create_upgrade(upgrade_id)
			if upgrade_instance:
				ship.upgrades.add_upgrade(int(slot_str), upgrade_instance)
				print("Applied upgrade to ship: ", upgrade_id)
			else:
				push_error("Failed to create upgrade from registry with id: " + upgrade_id)

	# Apply each skill to the ship
	if not upgrades.has("skills"):
		return
	var skills = upgrades["skills"]

	for skill_id in skills:
		if skill_id and not skill_id.is_empty():
			var skill_instance = SkillsRegistry.create_skill(skill_id)
			if skill_instance == null:
				push_error("Failed to create skill from registry with id: " + skill_id)
				continue
			ship.skills.add_skill(skill_instance)

@rpc("any_peer", "call_remote")
func join_game():
	# Called on client to switch to game world
	get_tree().change_scene_to_file("res://src/server/server.tscn")


func _get_enemy_ships(team_id: int) -> Array:
	var enemies: Array = []
	for p_name in players:
		# print("Checking player ID: ", p, (players[p][0] as Ship).health_controller.current_hp)
		var ship: Ship = players[p_name][0]
		if is_instance_valid(ship) and ship.team.team_id != team_id:
			enemies.append(ship)
	return enemies

func get_team_ships(team_id: int) -> Array[Ship]:
	return teams[team_id].ships

func _get_team_ships(team_id: int) -> Array[Ship]:
	var team_ships: Array[Ship] = []
	for p_name in players:
		var ship: Ship = players[p_name][0]
		if is_instance_valid(ship) and ship.team.team_id == team_id:
			team_ships.append(ship)
	return team_ships

func _get_team(team_id: int) -> Array[Ship]:
	var ships: Array[Ship] = []
	for p_name in players:
		var ship: Ship = players[p_name][0]
		if ship.team.team_id == team_id and ship.is_alive():
			ships.append(ship)
	return ships

func _get_valid_targets(team_id: int) -> Array[Ship]:
	var targets: Array[Ship] = []
	for p in players.values():
		var ship: Ship = p[0]
		if ship.team.team_id != team_id and ship.health_controller.is_alive() and ship.visible_to_enemy:
			targets.append(ship)
	return targets

func get_valid_targets(team_id: int) -> Array[Ship]:
	return teams[team_id].valid_targets

## Ship -> Vector3 last known position.
func get_unspotted_enemies(team_id: int) -> Dictionary:
	return teams[team_id].contact_positions()

## Ship -> float SimClock time of last observation.
func get_unspotted_enemy_times(team_id: int) -> Dictionary:
	return teams[team_id].contact_times()

## Ship -> Vector3 velocity at last observation.
func get_unspotted_enemy_velocities(team_id: int) -> Dictionary:
	return teams[team_id].contact_velocities()

## Ship -> float rotation.y at last observation.
func get_unspotted_enemy_rotations(team_id: int) -> Dictionary:
	return teams[team_id].contact_rotations()

## Ship -> String, one of LKP_SOURCE_*.
func get_unspotted_enemy_sources(team_id: int) -> Dictionary:
	return teams[team_id].contact_sources()

## Records one complete last-known-contact record in `team_id`'s picture: where
## the ship was, when that was observed, and the velocity and heading it had at
## that instant. Every path that refreshes an LKP goes through here so the four
## tables can never drift out of step - a position from one observation paired
## with a velocity from another would dead-reckon to nonsense.
func _write_unspotted_lkp(team_id: int, ship: Ship, observed_time: float) -> void:
	teams[team_id].write_contact(ship, ship.global_position, observed_time,
		ship.linear_velocity, ship.rotation.y, LKP_SOURCE_OBSERVED)

## Records a last-known contact at an explicitly observed position rather than at
## the ship's live one - for intel that pins a ship somewhere it may no longer
## be, such as the muzzle flash of a salvo fired from behind terrain.
##
## The contact is recorded stationary on purpose. A flash gives a position and
## nothing else: dead-reckoning it forward on a velocity nobody measured would
## walk the solution away from the one thing that was actually seen. The heading
## already on file is kept if there is one, since that at least came from a real
## sighting, and only feeds aim offset and target weighting rather than the
## position itself.
func record_observed_contact_at(team_id: int, ship: Ship, position: Vector3, observed_time: float,
		source: String = LKP_SOURCE_GUNFIRE) -> void:
	if not is_instance_valid(ship) or not ship.is_alive():
		return
	var t := teams[team_id]
	var prev: TeamState.Contact = t.contacts.get(ship)
	t.write_contact(ship, Vector3(position.x, 0.0, position.z), observed_time,
		Vector3.ZERO, prev.rot if prev != null else 0.0, source)

## A main-battery salvo shows where its ship is to every team that does not see it.
func note_gunfire(ship: Ship, at: Vector3) -> void:
	if not is_instance_valid(ship) or ship.team == null:
		return
	var now: float = SimClock.now()
	for t in teams:
		if t.id == ship.team.team_id or t.valid_targets.has(ship):
			continue
		var c: TeamState.Contact = t.contacts.get(ship)
		if c != null and c.time >= now:
			continue
		record_observed_contact_at(t.id, ship, at, now, LKP_SOURCE_GUNFIRE)

## How long a deduction stays in the picture. Generous - an inference is already
## weighted by its own uncertainty radius, so an old one fades rather than
## misleading - but finite, so it eventually stops outranking the spawn-line
## estimate that would otherwise be the better guess by then.
const INFERRED_CONTACT_MAX_AGE: float = 60.0

func _prune_inferred_contacts(inferred: Dictionary) -> void:
	var now: float = SimClock.now()
	for ship in inferred.keys():
		if not is_instance_valid(ship) or ship.health_controller.is_dead():
			inferred.erase(ship)
			continue
		if now - float(inferred[ship].get("time", now)) > INFERRED_CONTACT_MAX_AGE:
			inferred.erase(ship)

## Every enemy `team_id` has deduced the position of without seeing it.
## Key: Ship, Value: {position, time, radius, source}. See the table declaration
## for why these are kept apart from the LKP tables.
func get_inferred_contacts(team_id: int) -> Dictionary:
	return teams[team_id].inferred_contacts

## Records what `team_id` has worked out about where `ship` is without observing
## it. `radius` is how wrong the position might be, and is the whole reason this
## is not an LKP - an inference comes with its own error bar rather than
## inheriting one from age alone.
##
## A genuine sighting always outranks a deduction, so this is a no-op while the
## ship is spotted, and any existing inference is dropped: once you can see it,
## there is nothing left to guess about.
func record_inferred_contact(team_id: int, ship: Ship, position: Vector3, observed_time: float, radius: float, source: String) -> void:
	if not is_instance_valid(ship) or not ship.is_alive():
		return
	var inferred := teams[team_id].inferred_contacts
	if ship.visible_to_enemy:
		inferred.erase(ship)
		return
	# Keep whichever deduction is more recent. Two bots on the same team can each
	# infer the same ship in the same frame from different evidence.
	var prev: Dictionary = inferred.get(ship, {})
	if not prev.is_empty() and float(prev.get("time", -INF)) > observed_time:
		return
	inferred[ship] = {
		position = Vector3(position.x, 0.0, position.z),
		time = observed_time,
		radius = maxf(radius, 0.0),
		source = source,
	}

## Drops every trace of a ship from `team_id`'s last-known-contact tables.
func _erase_unspotted_lkp(team_id: int, ship: Ship) -> void:
	teams[team_id].erase_contact(ship)

## Heading to report with an LKP marker. While the ship is genuinely visible the
## normal sync governs its heading anyway, so the live value is correct. While it
## is not, the heading frozen at last observation is the only one the viewer has
## earned - streaming the live heading makes the marker turn in place as the
## unseen ship turns, which is a straight concealment leak.
func _lkp_marker_rotation(team_id: int, ship: Ship) -> float:
	if ship.visible_to_enemy:
		return ship.rotation.y
	var c: TeamState.Contact = teams[team_id].contacts.get(ship)
	return c.rot if c != null else ship.rotation.y

func _update_ship_registry() -> void:
	var ids := PackedInt64Array()
	var team_ids := PackedInt32Array()
	var pos := PackedVector2Array()
	var heading := PackedFloat32Array()
	var speed := PackedFloat32Array()
	var yaw := PackedFloat32Array()
	var length := PackedFloat32Array()
	var beam := PackedFloat32Array()
	var seen := PackedByteArray()
	for ship: Ship in get_all_ships():
		if not ship.is_alive() or ship.team == null:
			continue
		var fwd: Vector3 = -ship.global_transform.basis.z
		var mv = ship.movement_controller
		ids.append(ship.get_instance_id())
		team_ids.append(ship.team.team_id)
		pos.append(Vector2(ship.global_position.x, ship.global_position.z))
		heading.append(atan2(fwd.x, fwd.z))
		speed.append(ship.linear_velocity.dot(fwd))
		yaw.append(ship.angular_velocity.y)
		length.append(mv.ship_length if mv else 200.0)
		beam.append(mv.ship_beam if mv else 20.0)
		seen.append(1 if ship.visible_to_enemy else 0)
	ship_registry.update(ids, team_ids, pos, heading, speed, yaw, length, beam, seen)


## First sighting of `enemy` by `team_id` retires the anonymous reference nearest it.
func _identify(team_id: int, enemy: Ship) -> void:
	var seen: Dictionary = identified.get_or_add(team_id, {})
	if seen.has(enemy) or enemy.team == null:
		return
	seen[enemy] = true
	var their: int = enemy.team.team_id
	var refs: PackedVector2Array = spawn_refs.get(their, PackedVector2Array())
	if refs.is_empty():
		return
	var at := Vector2(enemy.global_position.x, enemy.global_position.z)
	var best := 0
	for i in refs.size():
		if _ref_pos(their, refs[i]).distance_squared_to(at) < _ref_pos(their, refs[best]).distance_squared_to(at):
			best = i
	refs.remove_at(best)
	spawn_refs[their] = refs

func is_identified(team_id: int, enemy: Ship) -> bool:
	return (identified.get(team_id, {}) as Dictionary).has(enemy)

const REF_WEIGHT: float = 0.2

## Stable ReachField id for the reference at `p`; negative, never an instance id.
static func ref_id(p: Vector2) -> int:
	return -1 - (hash(Vector2i(p)) & 0x3fffffff)

## The unseen march as a fleet does: down their own lane at the presumed advance
## speed, halting at the first land in it or this short of the middle.
const REF_STOP_SHORT_M: float = 6000.0
const REF_STEP_M: float = 250.0
const REF_CLEARANCE_M: float = 300.0
## Spawn slot -> {dir, stop}: the lane a reference marches down and how far.
var _ref_lanes: Dictionary = {}

func _ref_pos(team_id: int, spawn: Vector2) -> Vector2:
	var lane: Dictionary = _ref_lanes.get(spawn, {})
	if lane.is_empty():
		var own := get_team_spawn_position(team_id)
		var other := get_team_spawn_position(1 - team_id)
		var mid := Vector2(own.x + other.x, own.z + other.z) * 0.5
		var dir := (mid - Vector2(own.x, own.z)).normalized()
		var stop: float = maxf((mid - spawn).dot(dir) - REF_STOP_SHORT_M, 0.0)
		if NavigationMapManager.is_map_ready():
			var d := 0.0
			while d < stop:
				var p := spawn + dir * (d + REF_STEP_M)
				if NavigationMapManager.get_distance(Vector3(p.x, 0.0, p.y)) < REF_CLEARANCE_M:
					stop = d
					break
				d += REF_STEP_M
		lane = {"dir": dir, "stop": stop}
		_ref_lanes[spawn] = lane
	return spawn + (lane.dir as Vector2) * minf(match_elapsed * EnemyPresumption.ADVANCE_SPEED, float(lane.stop))

## team_id -> {reference id: ship class}: what that team takes each unseen enemy
## for. Dealt as the matchmaker deals spawns, each class spread evenly down the
## enemy line from its own random phase, so no class bunches on one flank; the
## mix is the team's own fleet, and the draw is its own, not the real one.
var _ref_classes: Dictionary = {}

func ref_class(team_id: int, ref: int) -> int:
	# A reference not yet dealt can only be a ship still spawning: deal the line again.
	if not (_ref_classes.get(team_id, {}) as Dictionary).has(ref):
		_ref_classes[team_id] = _deal_ref_classes(team_id)
	return (_ref_classes[team_id] as Dictionary).get(ref, -1)

func _deal_ref_classes(team_id: int) -> Dictionary:
	var spawns: Array = Array(spawn_refs.get(1 - team_id, PackedVector2Array()))
	var sp := get_team_spawn_position(1 - team_id)
	# The line runs across the team's spawn axis (right_of_spawn in spawn placement).
	var across := Vector2(sp.z, -sp.x)
	spawns.sort_custom(func(a: Vector2, b: Vector2): return a.dot(across) < b.dot(across))
	var counts := {}
	for s: Ship in get_team_ships(team_id):
		if is_instance_valid(s) and s.artillery_controller != null:
			counts[s.ship_class] = int(counts.get(s.ship_class, 0)) + 1
	var rng := RandomNumberGenerator.new()
	rng.randomize()
	var keyed: Array = []
	for c in counts:
		var phase := rng.randf()
		for k in int(counts[c]):
			keyed.append([(k + phase) / float(counts[c]), rng.randf(), c])
	keyed.sort()
	var dealt := {}
	if keyed.is_empty():
		return dealt
	for i in spawns.size():
		dealt[ref_id(spawns[i])] = keyed[mini(i * keyed.size() / spawns.size(), keyed.size() - 1)][2]
	return dealt

## Anonymous references to the enemies `team_id` has never seen: [{id, pos}], marching, off water it has searched.
func anonymous_refs(team_id: int) -> Array[Dictionary]:
	var frame: int = Engine.get_physics_frames()
	var held: Array = _refs_cache.get(team_id, [])
	if not held.is_empty() and int(held[0]) == frame:
		return held[1]
	var out: Array[Dictionary] = []
	for spawn in spawn_refs.get(1 - team_id, PackedVector2Array()):
		var id := ref_id(spawn)
		var pos := _ref_pos(1 - team_id, spawn)
		out.append({"id": id, "pos": _searched(team_id).relocate(pos, _class_conceal(1 - team_id, ref_class(team_id, id)), -INF, SimClock.now())})
	_refs_cache[team_id] = [frame, out]
	return out

var _refs_cache: Dictionary = {}

## team_id -> SearchedWater, stamped as belief is read.
var _water: Dictionary = {}

func _searched(team_id: int) -> SearchedWater:
	var w: SearchedWater = _water.get(team_id)
	if w == null:
		w = SearchedWater.new()
		_water[team_id] = w
	var reach := 0.0
	for e in _get_team_ships(1 - team_id):
		if e.concealment != null and e.concealment.params != null:
			reach = maxf(reach, (e.concealment.params.p() as ConcealmentParams).radius)
	w.update(get_team_ships(team_id), reach, SimClock.now(), NavigationMapManager.get_visibility())
	return w

## The smallest concealment among `team_id`'s ships of `cls`: the lobby knows their line-up, so the most a dark one can hide.
var _class_conceal_cache: Dictionary = {}
func _class_conceal(team_id: int, cls: int) -> float:
	var key := Vector2i(team_id, cls)
	if _class_conceal_cache.has(key):
		return _class_conceal_cache[key]
	var r := INF
	for s in _get_team_ships(team_id):
		if s.ship_class == cls and s.concealment != null and s.concealment.params != null:
			r = minf(r, (s.concealment.params.p() as ConcealmentParams).radius)
	r = r if is_finite(r) else 0.0
	_class_conceal_cache[key] = r
	return r


func get_all_ships() -> Array:
	var all_ships: Array = []
	for p in players.values():
		var ship: Ship = p[0]
		if is_instance_valid(ship):
			all_ships.append(ship)
	return all_ships


func _update_team_clusters():
	for t in teams:
		t.known_enemy_clusters = _compute_known_enemy_clusters(t.id)





func _compute_known_enemy_clusters(team_id: int) -> Array[Dictionary]:
	"""Compute clusters of known enemies (spotted + last known unspotted positions)."""
	var positions: Array[Dictionary] = []  # Array of {position: Vector3, ship: Ship or null}

	# Add currently spotted enemies (valid targets)
	for ship in teams[team_id].valid_targets:
		positions.append({position = ship.global_position, ship = ship})

	# Add last known positions of unspotted enemies
	var contacts := teams[team_id].contacts
	for ship in contacts:
		positions.append({position = contacts[ship].pos, ship = ship})

	if positions.size() == 0:
		return []

	# Simple clustering by distance
	var clusters: Array[Dictionary] = []
	var assigned: Array[bool] = []
	assigned.resize(positions.size())
	assigned.fill(false)

	for i in range(positions.size()):
		if assigned[i]:
			continue

		var cluster_positions: Array[Vector3] = [positions[i].position]
		var cluster_ships: Array = [positions[i].ship]
		assigned[i] = true

		for j in range(i + 1, positions.size()):
			if assigned[j]:
				continue
			# Check if close enough to any position in the cluster
			for cluster_pos in cluster_positions:
				if positions[j].position.distance_to(cluster_pos) <= CLUSTER_DISTANCE:
					cluster_positions.append(positions[j].position)
					cluster_ships.append(positions[j].ship)
					assigned[j] = true
					break

		# Calculate cluster center
		var center = Vector3.ZERO
		for pos in cluster_positions:
			center += pos
		center /= cluster_positions.size()

		clusters.append({center = center, ships = cluster_ships})

	return clusters





func get_team_spawn_position(team_id: int) -> Vector3:
	"""Get the spawn position for a team. Used for flanking detection."""
	var spawn_map = get_node_or_null("GameWorld/Env")
	if spawn_map == null or spawn_map.get_child_count() == 0:
		print("Spawn map missing or empty")
		return Vector3.ZERO
	spawn_map = spawn_map.get_child(0)
	var spawn_node = spawn_map.get_node_or_null("Spawn")
	# print("Getting spawn position for team ", team_id, ": spawn_node=", spawn_node)
	if spawn_node == null or spawn_node.get_child_count() <= team_id:
		print("Spawn node missing or does not have child for team ", team_id)
		return Vector3.ZERO
	return (spawn_node.get_child(team_id) as Node3D).global_position


func get_nearest_enemy_cluster(position: Vector3, team_id: int) -> Dictionary:
	var enemy_clusters = teams[team_id].known_enemy_clusters
	if enemy_clusters.size() == 0:
		return {}

	var nearest = enemy_clusters[0]
	var nearest_dist = position.distance_to(nearest.center)

	for cluster in enemy_clusters:
		var dist = position.distance_to(cluster.center)
		if dist < nearest_dist:
			nearest = cluster
			nearest_dist = dist

	return nearest




# func sync_players(player_data: Array[Dictionary]) -> void:
# 	for data in player_data:
# 		var id = data.get("id", -1)
# 		if id == -1 or not players.has(id):
# 			continue
# 		var ship: Ship = players[id][0]
# 		if not is_instance_valid(ship):
# 			continue
# 		# ship.set_input(data.get("input", [0,0]), data.get("aim_point", Vector3.ZERO))




func defer_sync_ship(friendly: int, player_name: String, ship_data: Variant, age: float = 0.0):
	if Ship.native_sync:
		ShipSync.defer_sync_ship(players, friendly, player_name, ship_data, age)
		return
	if not players.has(player_name):
		return
	var ship: Ship = players[player_name][0]
	if not is_instance_valid(ship):
		return
	if ship_data == null:
		ship._hide()
		return
	elif friendly == 2:
		var transform_data = ship_data
		ship.parse_ship_transform(transform_data, age)
	elif friendly == 3:
		ship.parse_ship_aviation(ship_data)
	else:
		ship.sync2(ship_data, friendly == 1, age)

@rpc("any_peer", "unreliable_ordered", "call_remote", 1)
func sync_game_state(bytes: PackedByteArray, seq: int = 0):
	if not is_inside_tree():
		return
	var recv_sec := Time.get_ticks_usec() * 1e-6
	var reader = StreamPeerBuffer.new()
	reader.data_array = bytes
	while reader.get_available_bytes() > 0:
		var friendly: int = reader.get_u8()
		var player_name: String = reader.get_var()
		var ship_data = reader.get_var()
		# Aviation records share a packet with the hull's hide record; both must survive.
		var key := player_name + "#a" if friendly == 3 else player_name
		if seq < _last_ship_seq.get(key, -1):
			continue
		_last_ship_seq[key] = seq
		_sync_queue[key] = [friendly, player_name, ship_data, recv_sec]
	var frames_per_tick := Engine.get_frames_per_second() / float(Engine.physics_ticks_per_second)
	_sync_per_frame = maxi(1, ceili(_sync_queue.size() / maxf(frames_per_tick * 0.75, 1.0)))

func _process(_delta: float) -> void:
	if _sync_queue.is_empty():
		return
	var now_sec := Time.get_ticks_usec() * 1e-6
	var done: Array[String] = []
	for key: String in _sync_queue:
		if done.size() >= _sync_per_frame:
			break
		var r: Array = _sync_queue[key]
		defer_sync_ship(r[0], r[1], r[2], now_sec - r[3])
		done.append(key)
	for key in done:
		_sync_queue.erase(key)

@rpc("any_peer", "reliable", "call_remote", 3)
func sync_game_state_reliable(bytes: PackedByteArray, seq: int = 0):
	sync_game_state(bytes, seq)

func _send_state_chunks(peer_id: int, records: Array[PackedByteArray], seq: int) -> void:
	var chunk := PackedByteArray()
	for rec in records:
		if not chunk.is_empty() and chunk.size() + rec.size() > SYNC_CHUNK_MAX_BYTES:
			sync_game_state.rpc_id(peer_id, chunk, seq)
			chunk = PackedByteArray()
		chunk.append_array(rec)
	if not chunk.is_empty():
		sync_game_state.rpc_id(peer_id, chunk, seq)

func is_aabb_in_frustum(aabb: AABB, planes: Array[Plane]) -> bool:
	if planes.is_empty():
		return true
	for plane in planes:
		var neg := Vector3(
			aabb.position.x if plane.normal.x >= 0.0 else aabb.end.x,
			aabb.position.y if plane.normal.y >= 0.0 else aabb.end.y,
			aabb.position.z if plane.normal.z >= 0.0 else aabb.end.z
		)
		if plane.is_point_over(neg):
			return false
	return true

func is_point_in_frustum(point: Vector3, planes: Array[Plane]) -> bool:
	for plane in planes:
		if plane.is_point_over(point):
			return false
	return true

func _is_ship_in_frustum(ship: Ship, planes: Array[Plane]) -> bool:
	if planes.is_empty():
		return true
	var depth := maxf(0.0, -planes[0].distance_to(ship.global_position))
	var pad := maxf(50.0, depth * 0.05)
	return is_aabb_in_frustum(ship.get_aabb().grow(pad), planes)

var consumable_toggled: Dictionary[Ship, bool] = {}
var visible_toggled: Dictionary[Ship, bool] = {}
var sunk_toggled: Dictionary[Ship, bool] = {}

# Called when a ship's consumable state changes (used or cooldown ended).
# Flags the ship so the next server sync sends a full update even if off-screen.
func _on_consumable_changed(_item: ConsumableItem, ship: Ship) -> void:
	consumable_toggled[ship] = true

# Called when a ship sinks. Flags the ship so the next server sync sends
# a full update (sinking animation, kill feed, etc.) even if off-screen.
func _on_ship_sunk(ship: Ship) -> void:
	sunk_toggled[ship] = true
	_sunk_at[ship] = match_elapsed
	_forecast.forget(ship)

# Connect after @onready vars are initialized (called via call_deferred)
func _connect_consumable_signals(player: Ship) -> void:
	if player.consumable_manager:
		player.consumable_manager.consumable_used.connect(_on_consumable_changed.bind(player))
		player.consumable_manager.consumable_ready.connect(_on_consumable_changed.bind(player))
	if player.health_controller:
		player.health_controller.ship_sunk.connect(_on_ship_sunk.bind(player))

var current_time = 0.0
const UNSPOTTED_TIME = 100.0

var spotter_candidates = {}
## Publishes the spotting credit worked out over this frame's detection pass.
## Runs over every ship, not just the ones somebody found: a ship nobody holds
## any more must have its provider cleared, or damage taken long after the
## contact broke still pays out as spotting damage.
func handle_spot_attribution():
	for p_name in players:
		var c: Concealment = (players[p_name][0] as Ship).concealment
		var was_lit_at: float = c.last_detected_time
		var prev_source := c.commit_spot_frame(current_time)
		var provider: Ship = c.spotted_by
		if provider == null:
			continue
		# One ribbon per contact, and not for one the team keeps re-finding.
		if prev_source == Concealment.SpotSource.NONE \
				and was_lit_at < current_time - UNSPOTTED_TIME:
			provider.stats.spotting_count += 1
			provider.stats.damage_events.append({"type": "spot"})


func _broadcast_match_end():
	"""Send match end notification with leaderboard data to all clients."""
	var t0 = _get_team(0)
	var t1 = _get_team(1)
	var winning_team: int = -1
	var win_reason: String = "tie"
	if t0.size() == 0 and t1.size() > 0:
		winning_team = 1
		win_reason = "elimination"
	elif t1.size() == 0 and t0.size() > 0:
		winning_team = 0
		win_reason = "elimination"
	elif teams[0].points != teams[1].points:
		winning_team = 0 if teams[0].points > teams[1].points else 1
		win_reason = "points"

	var leaderboard := _build_leaderboard()

	for p_name in players:
		var p = players[p_name]
		var ship: Ship = p[0]
		if not ship.team.is_bot:
			var peer_id = p[2]
			notify_match_end.rpc_id(peer_id, winning_team, leaderboard)
	for spectator_id in spectators:
		notify_match_end.rpc_id(spectator_id, winning_team, leaderboard)

	if BotTiming.on:
		BotTiming.print_table()
	if bot5_hub != null:
		print("bot5 telemetry: ", JSON.stringify(bot5_hub.telemetry()))
		print("bot5 hub frame us: ", JSON.stringify(bot5_hub.frame_stats()))
	if CmdArgs.has("--gd-profile"):
		EngineDebugger.profiler_enable("scripts", false)
	if bot_match or CmdArgs.has("--metrics"):
		_write_match_metrics(winning_team, leaderboard, win_reason)
	# Learned damage expectations come from bots only: humans aim and dodge differently.
	if players.values().all(func(p): return p[0].team.is_bot):
		GunneryCalibration.save_samples()
	else:
		GunneryCalibration.reset_match()

	# Finalize the replay file server-side.
	# _Utils.match_ended is only emitted inside notify_match_end (client RPC),
	# so we must call end_match() directly here on the server.
	if _Utils.authority():
		var _rr = get_node_or_null("/root/ReplayRecorder")
		if _rr != null and _rr._match_active:
			_rr.end_match(winning_team if winning_team >= 0 else 255)

## Every ship's stat line, bots included.
func _build_leaderboard() -> Array[Dictionary]:
	var leaderboard: Array[Dictionary] = []
	for p_name in players:
		var ship: Ship = players[p_name][0]
		var stats: Stats = ship.stats
		# What tier this bot was dealt, so the leaderboard can say whether the
		# ship at the bottom of the table was outplayed or was a recruit. Empty
		# for humans, who do not have one.
		var aptitude_name: String = ""
		var salvos_held: int = 0
		var shots_by_ammo := PackedInt32Array([0, 0])
		if ship.team.is_bot:
			var bot_controller = ship.get_node_or_null("Modules/BotController")
			if bot_controller != null and bot_controller.behavior != null:
				salvos_held = bot_controller.behavior.salvos_held
				shots_by_ammo = bot_controller.behavior.shots_by_ammo
				if bot_controller.behavior.aptitude != null:
					aptitude_name = bot_controller.behavior.aptitude.level_name()
			elif bot5_hub != null and bot5_hub.is_v5(ship):
				shots_by_ammo = bot5_hub.shots_of(ship)
				aptitude_name = "v5"
		var entry := {
			"player_name": p_name,
			"ship_name": ship.ship_name,
			"team_id": ship.team.team_id,
			"is_bot": ship.team.is_bot,
			"aptitude": aptitude_name,
			"alive": ship.is_alive(),
			"total_damage": stats.total_damage,
			"frags": stats.frags,
			"main_hits": stats.main_hits,
			"main_damage": stats.main_damage,
			"citadel_count": stats.citadel_count,
			"secondary_count": stats.secondary_count,
			"sec_damage": stats.sec_damage,
			"torpedo_count": stats.torpedo_count,
			"torpedoes_fired": stats.torpedoes_fired,
			"salvos_held": salvos_held,
			"gun_shots_ap": shots_by_ammo[0],
			"gun_shots_he": shots_by_ammo[1],
			"torpedoes_grounded": stats.torpedoes_grounded,
			"torpedoes_grounded_late": stats.torpedoes_grounded_late,
			"torpedo_damage": stats.torpedo_damage,
			"fire_count": stats.fire_count,
			"fire_damage": stats.fire_damage,
			"flood_count": stats.flood_count,
			"flood_damage": stats.flood_damage,
			"spotting_damage": stats.spotting_damage,
			"potential_damage": stats.potential_damage,
			"potential_from": stats.potential_from,
			"xp": stats.xp(),
		}
		entry.merge(stats.xp_breakdown())
		leaderboard.append(entry)
	return leaderboard

signal live_leaderboard_received(leaderboard: Array)

@rpc("any_peer", "call_remote", "reliable")
func request_live_leaderboard() -> void:
	if _Utils.authority():
		_receive_live_leaderboard.rpc_id(multiplayer.get_remote_sender_id(), _build_leaderboard())

@rpc("authority", "call_remote", "reliable")
func _receive_live_leaderboard(leaderboard: Array) -> void:
	live_leaderboard_received.emit(leaderboard)

func _write_match_metrics(winning_team: int, leaderboard: Array[Dictionary], win_reason: String) -> void:
	var taken: Dictionary[Ship, float] = {}
	for p_name in players:
		var attacker: Ship = players[p_name][0]
		for victim: Ship in attacker.stats._ships_damaged:
			taken[victim] = taken.get(victim, 0.0) + attacker.stats._ships_damaged[victim]
	var ships: Array[Dictionary] = []
	var apt_of := {}
	for entry in leaderboard:
		apt_of[players[entry["player_name"]][0]] = entry["aptitude"]
	for entry in leaderboard:
		var ship: Ship = players[entry["player_name"]][0]
		var hc := ship.health_controller
		var row := entry.duplicate()
		row["ship_class"] = Ship.ShipClass.keys()[ship.ship_class]
		row["max_hp"] = hc.max_hp
		row["hp_frac"] = maxf(hc.current_hp, 0.0) / hc.max_hp
		row["damage_taken"] = taken.get(ship, 0.0)
		row["torpedo_hits_taken"] = ship.stats.torpedo_hits_taken
		row["torpedo_taken"] = ship.stats.torpedo_taken
		row["survival_time"] = _sunk_at.get(ship, match_elapsed)
		row["won"] = ship.team.team_id == winning_team
		var bc := ship.get_node_or_null("Modules/BotController")
		if bc != null and bc.behavior != null:
			row["skill_time"] = bc.behavior.skill_time
			row["skill_exp"] = bc.behavior.skill_exp
		row["spawn_position"] = team_info["team"].get(entry["player_name"], {}).get("spawn_position", -1)
		row["team_size"] = team_info["team"].values().filter(func(v): return int(v["team"]) == ship.team.team_id).size()
		ships.append(row)
	var out := {
		"winning_team": winning_team,
		"duration": match_elapsed,
		"time_limit": match_elapsed >= MATCH_DURATION,
		"points": [teams[0].points, teams[1].points],
		"win_reason": win_reason,
		"lineup": CmdArgs.value("--botmatch", team_file_path),
		"seed": CmdArgs.value("--seed"),
		"ships": ships,
		"nav": ProfiledShipNavigator.nav_summary(),
		"stations": SkillPosition.move_summary(),
		"disengage": SkillDisengage.leg_summary(),
		"fight": FightStation.stats_summary(),
		"bot_timing": BotTiming.summary(),
		"churn": DestChurn.summary(),
		"dials": BotDials.summary(),
		"duels": SkillStance.duel_stats,
		"duel_cal": SkillStance.duel_cal,
		"dodge": SkillStance.dodge_stats,
		"disengage_why": DestChurn.dis_summary(),
		"calibration": GunneryCalibration.summary(),
		"manoeuvres": GunneryCalibration.probe_summary(),
		"vetoes": GunneryCalibration.veto_summary(),
		"aims": GunneryCalibration.aim_summary(),
		"point_tables": PointTables.point_table_summary(),
		"bot5": bot5_hub.telemetry() if bot5_hub != null else {},
		"exposure": ExposureStats.summary(func(s: Ship): return apt_of.get(s, "")),
		"torp_salvos": TorpStats.summary(func(s: Ship): return apt_of.get(s, "")),
	}
	var path := CmdArgs.value("--metrics", "user://metrics/%d_%d.json" % [int(Time.get_unix_time_from_system()), OS.get_process_id()])
	DirAccess.make_dir_recursive_absolute(path.get_base_dir())
	var f := FileAccess.open(path, FileAccess.WRITE)
	if f == null:
		push_error("metrics: cannot write " + path)
		return
	f.store_string(JSON.stringify(out, "\t"))
	print("metrics: wrote ", ProjectSettings.globalize_path(path))

func _notify_matchmaker_available():
	"""Send UDP notification to the matchmaker that this server is available."""
	var port = NetworkManager.server_port
	if port == 0 or bot_match:
		return
	var udp = PacketPeerUDP.new()
	udp.connect_to_host(GameSettings.matchmaker_ip, 28961)
	var packet = {
		"request": "server_available",
		"port": port
	}
	udp.put_packet(JSON.stringify(packet).to_utf8_buffer())
	print("Notified matchmaker that port ", port, " is available")

## Per-match metric stores that are static, so a server running match after match would grow them for ever.
static func _clear_match_metrics() -> void:
	ExposureStats.clear()
	TorpStats.clear()
	BotDials.stats.clear()
	DestChurn.stats.clear()
	DestChurn.dis.clear()
	DestChurn.nav.clear()
	DestChurn.handoffs.clear()
	SkillStance.duel_stats.clear()
	SkillStance.duel_cal.clear()
	SkillStance._probes.clear()
	SkillStance.dodge_stats.clear()

func _reset_server():
	"""Reset the server by reloading the scene. The new instance's _ready()
	re-creates the game world and re-registers with the matchmaker."""
	print("=== Server resetting for new match ===")

	_players_quit.clear()

	# Clear projectile and torpedo managers before reload to prevent
	# stale references to freed ships/nodes causing null crashes
	ProjectileManager.clear_all()
	(TorpedoManager as _TorpedoManager).clear_all()
	BotGunnery.clear_all()

	get_tree().call_deferred("reload_current_scene")

@rpc("authority", "reliable", "call_remote")
func notify_match_end(winning_team: int, leaderboard: Array):
	"""Called on clients when the match ends."""
	if _Utils.match_result.is_empty():
		_Utils.match_result = {}
	_Utils.match_result["leaderboard"] = leaderboard
	_Utils.match_ended.emit(winning_team)

## Every sink goes through here (HPManager.sink), so frags and points cannot drift apart.
func credit_kill(killer: Ship, victim: Ship) -> void:
	var victim_team: int = victim.team.team_id
	if killer != null and killer.team.team_id != victim_team:
		killer.stats.frags += 1
	teams[victim_team].points -= KILL_POINTS_LOST[victim.ship_class]
	teams[1 - victim_team].points += KILL_POINTS_GAINED[victim.ship_class]
	_sync_points.rpc(teams[0].points, teams[1].points)

@rpc("authority", "call_remote", "reliable")
func _sync_points(team_0_points: int, team_1_points: int) -> void:
	teams[0].points = team_0_points
	teams[1].points = team_1_points

@rpc("authority", "call_local", "unreliable_ordered")
func _sync_match_timer(elapsed: float) -> void:
	"""Called on all clients (and locally) to sync the match elapsed time."""
	match_elapsed = elapsed

func get_match_time_remaining() -> float:
	return maxf(MATCH_DURATION - match_elapsed, 0.0)

@rpc("any_peer", "call_remote", "reliable")
func player_quit_match() -> void:
	"""Called by a client when the player deliberately quits the match."""
	if not _Utils.authority():
		return
	var caller_id: int = multiplayer.get_remote_sender_id()
	for p_name in players:
		if players[p_name][2] == caller_id:
			if not _players_quit.has(p_name):
				_players_quit.append(p_name)
				print("Player ", p_name, " quit the match")
			break
	_check_all_players_quit(true)

func _check_all_players_quit(deliberate: bool = false) -> void:
	"""End the match if every non-bot player has quit or disconnected.
	deliberate=true means all remaining players used the in-game quit menu;
	the debug guard is bypassed so the match ends and cleanup runs normally."""
	if _debug_keep_alive and not deliberate:
		return  # Suppress abandon on transient disconnect while debugging
	if match_complete or match_ended:
		return
	if players.is_empty():
		return  # No players yet — match hasn't started
	for p_name in players:
		var ship: Ship = players[p_name][0]
		if not ship.team.is_bot and not _players_quit.has(p_name):
			return  # At least one human is still in the match
	print("All human players have left — stamping replay end and resetting")
	match_ended = true
	_end_match_abandoned()
	match_complete = true
	_reset_server()

func _end_match_abandoned() -> void:
	"""Write the replay end-stamp for a match that ended without a victor."""
	if not _Utils.authority():
		return
	var _rr = get_node_or_null("/root/ReplayRecorder")
	if _rr != null and _rr._match_active:
		_rr.end_match(255)  # 255 (u8) = no winner / match abandoned

var match_complete = false
var _players_quit: Array = []  # Player names who explicitly quit or disconnected mid-match

func _physics_process(_delta: float) -> void:
	if match_complete:
		return

	# Periodically re-register with matchmaker while idle (no match running)
	if not match_active and not match_ended:
		matchmaker_heartbeat_timer -= _delta
		if matchmaker_heartbeat_timer <= 0:
			_notify_matchmaker_available()
			matchmaker_heartbeat_timer = MATCHMAKER_HEARTBEAT_INTERVAL

	current_time = SimClock.now()
	if Engine.get_physics_frames() % 12 == 0 and PointTables.point_tables_on():
		PointTables.poll_runtime_tables()
	for t in teams:
		t.ships = _get_team(t.id)
	if match_active and not match_ended and BotTiming.on and Engine.get_physics_frames() % 12 == 0:
		ExposureStats.sample(teams.map(func(t): return t.ships), bot5_hub)

	# Update clusters and average positions
	_update_team_clusters()
	if _Utils.authority():
		_update_ship_registry()

	# Tick match timer (server advances elapsed time and broadcasts it)
	if _Utils.authority() and match_active and not match_ended:
		match_elapsed += _delta
		_points_accrued_s += _delta
		while _points_accrued_s >= POINTS_TICK_S:
			_points_accrued_s -= POINTS_TICK_S
			for t in teams:
				t.points += POINTS_TICK
		_match_timer_sync_timer -= _delta
		if _match_timer_sync_timer <= 0.0:
			_match_timer_sync_timer = MATCH_TIMER_SYNC_INTERVAL
			_sync_match_timer.rpc(match_elapsed)
			_sync_points.rpc(teams[0].points, teams[1].points)
		if match_elapsed >= MATCH_DURATION:
			match_ended = true
			match_end_timer = MATCH_END_DELAY
			print("Match ended! Time limit reached — points ", teams[0].points, ":", teams[1].points)

	if scenario != null and match_active and not match_ended and scenario.tick(self):
		match_ended = true
		match_end_timer = 0.01

	# Match end detection (server-side)
	if _Utils.authority() and match_active and not match_ended:
		var team_0_all = _get_team_ships(0)
		var team_1_all = _get_team_ships(1)
		# Only check if both teams have been populated
		if team_0_all.size() > 0 and team_1_all.size() > 0:
			if teams[0].ships.size() == 0 or teams[1].ships.size() == 0:
				match_ended = true
				var winning_team = 1 if teams[0].ships.size() == 0 else 0
				match_end_timer = MATCH_END_DELAY
				print("Match ended! Team ", winning_team, " wins!")
			elif teams.any(func(t: TeamState): return t.points <= 0 or t.points >= POINTS_WIN):
				match_ended = true
				match_end_timer = MATCH_END_DELAY
				print("Match ended! Points ", teams[0].points, ":", teams[1].points)

	# Match end delay timer (authority only — clients transition via the end screen)
	if _Utils.authority() and match_ended and match_end_timer > 0:
		match_end_timer -= _delta
		if match_end_timer <= 0:
			_broadcast_match_end()
			match_complete = true
			if bot_match:
				if spectators.is_empty():
					get_tree().quit()
				else:
					# Let the reliable match-end RPC flush before the peer drops.
					get_tree().create_timer(2.0, true, false, true).timeout.connect(get_tree().quit)
				return
			_reset_server()

	if !_Utils.authority():
		return

	visible_toggled.clear()
	if Engine.get_physics_frames() % SPOT_EVERY_FRAMES == 0:
		_spot_pass()

	for t in teams:
		for ship in t.contacts.keys():
			if not is_instance_valid(ship) or ship.health_controller.is_dead():
				t.erase_contact(ship)
		# A kill nobody saw still accounts for one of the unseen.
		for p_name in players:
			var dead: Ship = players[p_name][0]
			if dead.team != null and dead.team.team_id != t.id and dead.health_controller.is_dead():
				_identify(t.id, dead)
		# Without expiry a one-off bloom would override the spawn-line estimate
		# for the rest of the match.
		_prune_inferred_contacts(t.inferred_contacts)
		for fixes in [t.hydro, t.radar, t.air]:
			for ship in fixes.keys():
				if not is_instance_valid(ship) or ship.health_controller.is_dead():
					fixes.erase(ship)

	_apply_launch_reveals()

	if multiplayer.get_peers().is_empty():
		consumable_toggled.clear()
		sunk_toggled.clear()
	else:
		_sync_clients()


	for t in teams:
		t.valid_targets = _get_valid_targets(t.id)

	if Engine.get_physics_frames() % THREAT_UPDATE_INTERVAL == 0:
		_update_threat_registry()
	if Engine.get_physics_frames() % REACH_SWEEP_INTERVAL == 0:
		_sweep_reach_fields()


## Who sees whom this frame, and the contacts that appear or go dark with it.
func _spot_pass() -> void:
	for t in teams:
		t.clear_in_range()

	var alive_players: Array[Ship] = []
	for p in players.values():
		var ship: Ship = p[0]
		visible_toggled[ship] = ship.visible_to_enemy
		if ship.health_controller.is_dead() and !ship.health_controller.been_dead():
			ship.visible_to_enemy = true
		else:
			ship.visible_to_enemy = false
		ship.det_los = false
		ship.det_hydro = false
		ship.det_radar = false
		ship.det_air = false
		ship.concealment.begin_spot_frame()
		if ship.health_controller.is_alive():
			alive_players.append(ship)

	var lkps: Array = SpotPass.run(alive_players, get_tree().root.get_world_3d().direct_space_state,
		1 | (1 << 3) | (1 << 5))
	for k in range(0, lkps.size(), 3):
		match lkps[k]:
			0: _refresh_hydro_lkp(lkps[k + 1], lkps[k + 2])
			1: _refresh_radar_lkp(lkps[k + 1], lkps[k + 2])
			_: _refresh_air_lkp(lkps[k + 1], lkps[k + 2])

	handle_spot_attribution()

	# A team's picture is now made only of ships it has actually seen. There used
	# to be a bootstrap here that, the instant a team spotted anything at all,
	# handed it a free last-known position for every OTHER enemy as well - one
	# ship walking into view lit up the entire opposing fleet. It existed because
	# bots had no other way to believe in a ship nobody had seen; they now work
	# that out for themselves from the spawns and the clock, without being told
	# where anyone is (see EnemyPresumption).

	for p_name in players:
		var p: Ship = players[p_name][0]
		if visible_toggled[p] == p.visible_to_enemy:
			visible_toggled.erase(p)
		else:
			# Visibility changed - update unspotted enemy lists
			var enemy_team_id = 1 if p.team.team_id == 0 else 0

			if p.visible_to_enemy:
				_identify(enemy_team_id, p)
				# Ship became spotted - remove from unspotted list
				_erase_unspotted_lkp(enemy_team_id, p)
				# A sighting settles whatever was being deduced about it.
				get_inferred_contacts(enemy_team_id).erase(p)
			else:
				# Ship became unspotted - record the last known contact (position,
				# plus the velocity and heading it had at this instant, which is
				# the last moment anyone actually observed them)
				# Only add if ship has been spotted before (last_spotted_time > 0 means it was spotted at some point)
				if p.health_controller.is_alive() and p.concealment.last_spotted_time > 0:
					_write_unspotted_lkp(enemy_team_id, p, SimClock.now())


## Changed entries only; a new spectator clears the cache so it gets the full set.
func _send_spectator_params() -> void:
	if spectators.is_empty() or Time.get_ticks_msec() < _spectator_params_next_ms:
		return
	_spectator_params_next_ms = Time.get_ticks_msec() + SPECTATOR_PARAMS_INTERVAL_MS
	var changed: Dictionary = {}
	for p_name: String in players:
		var b: PackedByteArray = players[p_name][0].sync_params_data()
		if _spectator_params_sent.get(p_name, PackedByteArray()) != b:
			_spectator_params_sent[p_name] = b
			changed[p_name] = b
	if changed.is_empty():
		return
	for spectator_id in spectators:
		_sync_spectator_params.rpc_id(spectator_id, changed)

# Channel 0 so it stays ordered behind spawn_players_client.
@rpc("authority", "reliable", "call_remote")
func _sync_spectator_params(changed: Dictionary) -> void:
	for p_name in changed:
		if players.has(p_name) and is_instance_valid(players[p_name][0]):
			players[p_name][0].parse_params_data(changed[p_name])

## Ship state to every connected player and spectator, each seeing only what its team has spotted.
func _sync_clients() -> void:
	_send_hydro_syncs()
	_send_radar_syncs()
	_send_air_syncs()

	# if c > 2:
	# 	c = 0
	# 	# Prepare data for each team

	# var team_0_writer = StreamPeerBuffer.new()
	# var team_1_writer = StreamPeerBuffer.new()
	# var teams = [[], []] # team_id -> [ships]

	var team_0_bytes_list: Array = []
	var team_1_bytes_list: Array = []
	var partial_bytes_list: Array = []
	var spectator_records: Array[PackedByteArray] = []
	var spectator_reliable := PackedByteArray()
	var writer = StreamPeerBuffer.new()
	_sync_seq += 1

	for p_name: String in players:
		var p: Ship = players[p_name][0]
		var team_id = p.team.team_id
		var d0 = p.sync_ship_data2(p.visible_to_enemy, true) # friendly view
		var d1 = p.sync_ship_data2(p.visible_to_enemy, false) # enemy view
		writer.put_u8(2) # partial update
		writer.put_var(p_name)
		writer.put_var(p.sync_ship_transform())
		var dt_friendly: PackedByteArray = writer.data_array
		writer.clear()

		# This record reaches both teams, so the copy bound for the enemy is
		# reserialized without squadron routes. Only worth a second pass when
		# there is actually something to strip - with no route commanded the two
		# encodings are identical, which is the common case.
		var dt_enemy: PackedByteArray = dt_friendly
		if p.aviation_controller != null and p.aviation_controller.has_waypoints():
			writer.put_u8(2)
			writer.put_var(p_name)
			writer.put_var(p.sync_ship_transform(false))
			dt_enemy = writer.data_array
			writer.clear()
		partial_bytes_list.push_back([p, dt_friendly, dt_enemy])

		if not spectators.is_empty():
			writer.put_u8(1)
			writer.put_var(p_name)
			writer.put_var(d0)
			if sunk_toggled.has(p):
				spectator_reliable.append_array(writer.data_array)
			else:
				spectator_records.append(writer.data_array)
			writer.clear()

		if team_id == 0:
			# friendly
			writer.put_u8(1)
			writer.put_var(p_name)
			writer.put_var(d0)
			team_0_bytes_list.push_back([p, writer.data_array])
			writer.clear()

			# enemy
			writer.put_u8(0)
			writer.put_var(p_name)
			if p.visible_to_enemy:
				writer.put_var(d1)
			else:
				writer.put_var(null)
			# unspotted ships keep flying aircraft (squadrons live in the game
			# world, not under the hull) - sync them alongside the hide record
			if not p.visible_to_enemy and p.aviation_controller != null:
				writer.put_u8(3)
				writer.put_var(p_name)
				writer.put_var(p.sync_ship_aviation(false))
			team_1_bytes_list.push_back([p, writer.data_array])
			writer.clear()
		else:
			# friendly
			writer.put_u8(1)
			writer.put_var(p_name)
			writer.put_var(d0)
			team_1_bytes_list.push_back([p, writer.data_array])
			writer.clear()

			# enemy
			writer.put_u8(0)
			writer.put_var(p_name)
			if p.visible_to_enemy:
				writer.put_var(d1)
			else:
				writer.put_var(null)
			# unspotted ships keep flying aircraft (squadrons live in the game
			# world, not under the hull) - sync them alongside the hide record
			if not p.visible_to_enemy and p.aviation_controller != null:
				writer.put_u8(3)
				writer.put_var(p_name)
				writer.put_var(p.sync_ship_aviation(false))
			team_0_bytes_list.push_back([p, writer.data_array])
			writer.clear()


	# Send all team data to appropriate players
	# var team_0_bytes = team_0_writer.data_array
	# var team_1_bytes = team_1_writer.data_array

	_send_spectator_params()
	for spectator_id in spectators:
		if not spectator_reliable.is_empty():
			sync_game_state_reliable.rpc_id(spectator_id, spectator_reliable, _sync_seq)
		if not spectator_records.is_empty():
			_send_state_chunks(spectator_id, spectator_records, _sync_seq)

	for p_name in players:
		var p: Ship = players[p_name][0]
		var _p_id = players[p_name][2]
		var team_list = team_0_bytes_list if p.team.team_id == 0 else team_1_bytes_list
		if not p.team.is_bot:
			var unreliable_records: Array[PackedByteArray] = []
			var reliable_bytes := PackedByteArray()
			var i = 0
			for b in team_list:
				var b0: Ship = b[0]
				if p == b0:
					pass
				elif visible_toggled.has(b0) or consumable_toggled.has(b0) or sunk_toggled.has(b0):
					reliable_bytes.append_array(b[1])
				elif _is_ship_in_frustum(b0, p.frustum_planes):
					unreliable_records.append(b[1])
				elif b0.team.team_id == p.team.team_id or b0.visible_to_enemy:
					# Index 1 carries squadron routes, index 2 does not.
					unreliable_records.append(partial_bytes_list[i][1 if b0.team.team_id == p.team.team_id else 2])
				elif b0.aviation_controller != null:
					# unspotted carrier: always send its (hide + aviation) record
					unreliable_records.append(b[1])
				i += 1
			if not reliable_bytes.is_empty():
				sync_game_state_reliable.rpc_id(_p_id, reliable_bytes, _sync_seq)
			if not unreliable_records.is_empty():
				_send_state_chunks(_p_id, unreliable_records, _sync_seq)
	consumable_toggled.clear()
	sunk_toggled.clear()

	# Sync individual player data
	for p_name in players:
		var p: Ship = players[p_name][0]
		var p_id = players[p_name][2]
		if p.team.is_bot:
			continue
		var d = p.sync_player_data()
		p.sync_player.rpc_id(p_id, d)


## Gun tables (ReachField) cached per map and gun kind by the table thread
## itself: read and written only with --gun-matrix-cache (sims); without it,
## as in production and editor play, every match builds them at runtime. --no-gun-matrix: none, rays only.
const GUN_MATRIX_DIR := "user://gun_matrix"
var _gun_matrix_cache_set: bool = false
var _gun_matrix_reported: Dictionary = {}
var _edge_sim_next: float = 0.0

func _sync_gun_matrices(field: ReachField) -> void:
	if not _gun_matrix_cache_set:
		_gun_matrix_cache_set = true
		if CmdArgs.has("--no-gun-matrix"):
			field.disable_gun_matrix()
		field.set_gun_matrix_cache(ProjectSettings.globalize_path(GUN_MATRIX_DIR),
			NavigationMapManager.get_visibility_signature(), CmdArgs.has("--gun-matrix-cache"), CmdArgs.has("--gun-matrix-cache"))
	if match_elapsed >= _edge_sim_next:
		_edge_sim_next = match_elapsed + 60.0
		var es: PackedInt64Array = field.edge_sim_stats()
		print("[EdgeSim] at %.0f s: %d sims, %d cached, %.1f ms" % [match_elapsed, es[0], es[1], es[2] / 1e6])
		var et: PackedInt64Array = field.edge_tree_stats()
		print("[EdgeTree] at %.0f s: %d of %d answered, %d sectors built (%.1f ms each), %d held, %d queued; check tree/sim nn %d ny %d yn %d yy %d, past range %d/%d" % [
			match_elapsed, et[1], et[0], et[2], et[3] / 1e6 / maxi(et[2], 1), et[6], et[7], et[8], et[9], et[10], et[11], et[13], et[12] + et[13]])
	for st in field.gun_matrix_status():
		var state := "loaded" if int(st.file) == 1 else "saved" if int(st.file) == 3 \
			else "complete" if int(st.done) == int(st.rows) else ""
		if state != "" and _gun_matrix_reported.get(st.key, "") != state:
			_gun_matrix_reported[st.key] = state
			print("[GunMatrix] %016x %s at %.0f s" % [int(st.key), state, match_elapsed])

## What each team BELIEVES about the enemy (live contacts, decayed last-known
## positions, presumed contacts), for the reach field's on-demand queries.
func _sweep_reach_fields() -> void:
	var field: ReachField = NavigationMapManager.get_reach_field()
	if field == null or not field.is_built():
		return
	if not _any_v4_bot():
		_sync_gun_matrices(field)
		return
	var team_ships := [teams[0].ships, teams[1].ships]
	if not _reach_prebuilt:
		_reach_prebuilt = true
		_prebuild_reach_tables(field, team_ships)
	var smoke: Dictionary = SmokeManager.get_smoke_discs()
	field.set_smoke(smoke.centres, smoke.radii)
	for team_id in range(2):
		var hull_keys := PackedInt64Array()
		var hull_speeds := PackedFloat32Array()
		var hull_drags := PackedFloat32Array()
		var hull_ranges := PackedFloat32Array()
		var hull_heights := PackedFloat32Array()
		var seen: Dictionary = {}
		var los_range := 0.0
		for ship in team_ships[team_id]:
			los_range = maxf(los_range, NavigationMapManager.reach_conceal_radius(ship))
			var g: Dictionary = NavigationMapManager.reach_gun(ship)
			if g.is_empty():
				continue
			var key: int = NavigationMapManager.reach_hull_key(g)
			if seen.has(key):
				continue
			seen[key] = true
			hull_keys.append(key)
			hull_speeds.append(g.speed)
			hull_drags.append(g.drag)
			hull_ranges.append(g.range)
			hull_heights.append(g.gun_h)
		field.set_team_hulls(team_id, hull_keys, hull_speeds, hull_drags, hull_ranges, hull_heights)
		var ids := PackedInt64Array()
		var origins := PackedVector2Array()
		var speeds := PackedFloat32Array()
		var drags := PackedFloat32Array()
		var ranges := PackedFloat32Array()
		var heights := PackedFloat32Array()
		var spreads := PackedFloat32Array()
		var weights := PackedFloat32Array()
		var force_spots := PackedFloat32Array()
		for c in _team_belief(team_id):
			var enemy: Ship = c.ship
			var g: Dictionary = NavigationMapManager.reach_gun(enemy)
			ids.append(enemy.get_instance_id())
			origins.append(c.pos)
			speeds.append(g.get("speed", 0.0))
			drags.append(g.get("drag", 0.0))
			ranges.append(g.get("range", 0.0))
			heights.append(g.get("gun_h", 0.0))
			spreads.append(c.spread)
			weights.append(c.weight)
			force_spots.append(c.force_spot)
		# Gunless: a reference is somewhere to reach, never a gun on us.
		for r in anonymous_refs(team_id):
			ids.append(int(r.id))
			origins.append(r.pos)
			speeds.append(0.0)
			drags.append(0.0)
			ranges.append(0.0)
			heights.append(0.0)
			spreads.append(0.0)
			force_spots.append(0.0)
			weights.append(REF_WEIGHT)
		field.update_team(team_id, ids, origins, speeds, drags, ranges, heights,
			spreads, weights, force_spots, maxf(los_range, 2000.0), 0.0, REACH_MOVE_THRESHOLD_M)
		# Only v4's shot checks read the trees.
		if _team_has_v4_bot(team_id):
			_prefetch_edge_trees(field, team_ships[team_id], origins)
	_sync_gun_matrices(field)


func _team_has_v4_bot(team_id: int) -> bool:
	for ship in teams[team_id].ships:
		if is_instance_valid(ship) and ship.is_alive() and ship.get_node_or_null("Modules/BotController") != null:
			return true
	return false


func _any_v4_bot() -> bool:
	for t in teams:
		for ship in t.ships:
			if is_instance_valid(ship) and ship.is_alive() and ship.get_node_or_null("Modules/BotController") != null:
				return true
	return false


## Our guns' EdgeTrees sectors round every enemy the team believes in, facing the ships carrying them, built before the
## shooting needs them.
func _prefetch_edge_trees(field: ReachField, ships: Array, at: PackedVector2Array) -> void:
	if CmdArgs.has("--no-edge-sim"):
		return
	var guns := {}
	for ship in ships:
		if not is_instance_valid(ship) or not ship.is_alive() or ship.artillery_controller == null:
			continue
		var shell: Resource = ship.artillery_controller.get_shell_params()
		if shell == null:
			continue
		var g: Dictionary = NavigationMapManager.reach_gun(ship)
		var key := "%d|%.1f" % [shell.get_instance_id(), float(g.get("gun_h", 5.0))]
		if not guns.has(key):
			guns[key] = [shell, g, PackedVector2Array()]
		(guns[key][2] as PackedVector2Array).append(Vector2(ship.global_position.x, ship.global_position.z))
	for v in guns.values():
		var g: Dictionary = v[1]
		field.edge_prefetch(v[0], float(g.get("gun_h", 5.0)), float(g.get("range", 0.0)), at, v[2])


func _prebuild_reach_tables(field: ReachField, team_ships: Array) -> void:
	var speeds := PackedFloat32Array()
	var drags := PackedFloat32Array()
	var heights := PackedFloat32Array()
	var ranges := PackedFloat32Array()
	for team in team_ships:
		for ship in team:
			var g: Dictionary = NavigationMapManager.reach_gun(ship)
			if g.is_empty():
				continue
			for i in 2:
				var shell: ShellParams = ship.artillery_controller.shell_at(i)
				if shell == null or shell.speed <= 0.0 or shell.drag <= 0.0:
					continue
				speeds.append(shell.speed)
				drags.append(shell.drag)
				heights.append(g.gun_h)
				ranges.append(g.range)
	field.prebuild_tables(speeds, drags, heights, ranges, 0.0)


## Team id -> [physics frame, belief]. Callers must not mutate the entries.
var _belief_cache: Dictionary = {}
var _forecast := EnemyForecast.new()

## What `team_id` believes about the enemy, one entry per hull it has any
## opinion on: {ship, pos: Vector2, weight, spread, force_spot, source}.
## source: 0 in sight, 1 last-known position, 2 presumption, 3 inferred spotter. Same tables and
## weights as _publish_team_threats.
func _team_belief(team_id: int) -> Array[Dictionary]:
	var frame: int = Engine.get_physics_frames()
	var held: Array = _belief_cache.get(team_id, [])
	if not held.is_empty() and int(held[0]) == frame:
		return held[1]
	var out := _build_team_belief(team_id)
	_belief_cache[team_id] = [frame, out]
	return out

func _build_team_belief(team_id: int) -> Array[Dictionary]:
	var _tb0 := Time.get_ticks_usec()
	var out: Array[Dictionary] = []
	var published: Dictionary = {}
	var t := teams[team_id]
	var now: float = SimClock.now()
	for enemy in t.valid_targets:
		if is_instance_valid(enemy) and enemy.is_alive():
			published[enemy] = true
			out.append({"ship": enemy, "pos": Vector2(enemy.global_position.x, enemy.global_position.z),
				"weight": 1.0, "spread": 0.0, "force_spot": _force_spot_reach(enemy), "source": 0,
				"fc": _forecast.of(enemy, now)})
	var contacts := t.contacts
	# A spotter deduced from being detected is newer evidence than an older
	# sighting of the same ship, and says for certain that it has eyes on us.
	var inferred: Dictionary = get_inferred_contacts(team_id)
	for enemy_ship in inferred.keys():
		if not is_instance_valid(enemy_ship) or not enemy_ship.is_alive() or published.has(enemy_ship):
			continue
		var inf: Dictionary = inferred[enemy_ship]
		var inf_t: float = float(inf.get("time", -INF))
		if contacts.has(enemy_ship) and contacts[enemy_ship].time >= inf_t:
			continue
		var certainty: float = 1.0 - clampf((now - inf_t) / INFERRED_DECAY_SECONDS, 0.0, 1.0)
		if certainty <= 0.0:
			continue
		published[enemy_ship] = true
		var ip: Vector3 = inf.position
		out.append({"ship": enemy_ship, "pos": Vector2(ip.x, ip.z), "weight": maxf(certainty, 0.05),
			"spread": float(inf.get("radius", 0.0)), "force_spot": 0.0, "source": 3, "since": inf_t})
	for enemy_ship in contacts:
		if not is_instance_valid(enemy_ship) or not enemy_ship.is_alive() or published.has(enemy_ship):
			continue
		var c: TeamState.Contact = contacts[enemy_ship]
		var age: float = now - c.time
		var decay: float = 1.0 - clampf(age / THREAT_STALE_DECAY_SECONDS, 0.0, 1.0)
		var force_spot: float = _force_spot_reach(enemy_ship) \
			* lerpf(1.0, RADAR_DECAY_FLOOR, clampf(age / RADAR_DECAY_SECONDS, 0.0, 1.0))
		if decay <= 0.0 and force_spot <= 0.0:
			continue
		published[enemy_ship] = true
		var lp: Vector3 = c.pos
		var entry := {"ship": enemy_ship, "pos": Vector2(lp.x, lp.z), "weight": maxf(decay, 0.05),
			"spread": EnemyPresumption.lead_spread(age), "force_spot": force_spot, "source": 1, "since": c.time}
		var fc := _forecast.of_sighting(enemy_ship, Vector2(lp.x, lp.z), Vector2(c.vel.x, c.vel.z), c.rot, c.time, now)
		if not fc.is_empty():
			entry["fc"] = fc
		out.append(entry)
	BotTiming.add(&"tb_seen", _tb0)
	var _tb1 := Time.get_ticks_usec()
	var guesses = teams[team_id].presumption.contacts(team_id, self)
	BotTiming.add(&"tb_presume", _tb1)
	for guess in guesses:
		var enemy_ship: Ship = guess.ship
		if not is_instance_valid(enemy_ship) or published.has(enemy_ship):
			continue
		var weight: float = lerpf(PRESUMED_THREAT_WEIGHT_MIN, PRESUMED_THREAT_WEIGHT_MAX,
			EnemyPresumption.certainty(guess))
		var at: Vector3 = guess.position
		out.append({"ship": enemy_ship, "pos": Vector2(at.x, at.z), "weight": weight,
			"spread": EnemyPresumption.guess_spread(guess), "force_spot": 0.0, "source": 2})
	var _tb2 := Time.get_ticks_usec()
	var water := _searched(team_id)
	for b in out:
		if int(b.source) != 0:
			var e: Ship = b.ship
			var hide: float = (e.concealment.params.p() as ConcealmentParams).radius if e.concealment != null and e.concealment.params != null else 0.0
			b.pos = water.relocate(b.pos, hide, float(b.get("since", -INF)), now)
		b.erase("since")
	BotTiming.add(&"tb_water", _tb2)
	return out


## Publish the latest per-team enemy position + decay lists to the shared
## ThreatRegistry.  Called once per THREAT_UPDATE_INTERVAL frames globally;
## bots read their bin's zones on-demand (no per-ship gathering).
func _update_threat_registry() -> void:
	if threat_registry == null:
		return
	_publish_team_threats(0)
	_publish_team_threats(1)


func _publish_team_threats(team_id: int) -> void:
	var ids := PackedInt32Array()
	var data := PackedVector3Array()
	var force_spots := PackedFloat32Array()
	var grows := PackedFloat32Array()
	var published: Dictionary = {}
	var contacts := teams[team_id].contacts
	for enemy in teams[team_id].valid_targets:
		if is_instance_valid(enemy) and enemy.is_alive():
			published[enemy] = true
			ids.append(int(enemy.get_instance_id()))
			data.append(Vector3(enemy.global_position.x, enemy.global_position.z, 1.0))
			force_spots.append(_force_spot_reach(enemy))
			grows.append(enemy.movement_controller.max_speed * THREAT_LEAD_S if enemy.movement_controller != null else 0.0)

	var now: float = SimClock.now()
	for enemy_ship in contacts:
		if not is_instance_valid(enemy_ship) or not enemy_ship.is_alive():
			continue
		# A last-known position may never displace a live sighting. The registry
		# matches entries by ship id, so a second append for a ship already
		# published above does not add a contact - it OVERWRITES the real one with
		# a frozen position and a decaying radius, and the ship sails out of its
		# own threat circle while everyone can see it.
		#
		# Several paths can leave an LKP on a ship that is currently visible - a
		# sensor ping (see SpotPass), a carrier launching aircraft, a
		# salvo flash recorded at its muzzle position. Each is legitimate intel in
		# its own table; none of them is news about where the ship is, when the
		# team is looking straight at it. This is the same rule EnemyPresumption
		# already applies to guesses, applied to observations that have aged.
		if published.has(enemy_ship):
			continue
		var c: TeamState.Contact = contacts[enemy_ship]
		var age: float = now - c.time
		var decay: float = 1.0 - clamp(age / THREAT_STALE_DECAY_SECONDS, 0.0, 1.0)
		var force_spot: float = _force_spot_reach(enemy_ship) \
			* lerpf(1.0, RADAR_DECAY_FLOOR, clampf(age / RADAR_DECAY_SECONDS, 0.0, 1.0))
		if decay <= 0.0 and force_spot <= 0.0:
			continue
		published[enemy_ship] = true
		var lp: Vector3 = c.pos
		ids.append(int(enemy_ship.get_instance_id()))
		# Unseen, it may be anywhere it could have sailed since: the circle grows, never shrinks.
		data.append(Vector3(lp.x, lp.z, 1.0 if decay > 0.0 else 0.0))
		force_spots.append(force_spot)
		grows.append(snappedf(EnemyPresumption.lead_spread(age), THREAT_GROW_STEP_M) if decay > 0.0 else 0.0)

	# Everything left: ships never seen at all, and ships whose last known
	# position has decayed away to nothing. Routing that avoids only the enemies
	# somebody happens to be looking at is routing that sails straight into the
	# rest of the fleet - the whole point of moving unseen is to stay clear of
	# where the enemy IS, not of where they have been observed to be. Weighted
	# by how well the guess is pinned down, and never as strongly as a sighting.
	for guess in teams[team_id].presumption.contacts(team_id, self):
		var enemy_ship: Ship = guess.ship
		if published.has(enemy_ship):
			continue
		var weight: float = lerpf(PRESUMED_THREAT_WEIGHT_MIN, PRESUMED_THREAT_WEIGHT_MAX,
			EnemyPresumption.certainty(guess))
		var at: Vector3 = guess.position
		ids.append(int(enemy_ship.get_instance_id()))
		data.append(Vector3(at.x, at.z, weight))
		grows.append(0.0)
		# No force-spot reach for a pure presumption, latent or lit. A guess
		# about a ship nobody has ever seen carries no claim about what that
		# ship is running or even carrying, and inventing one would let a bot
		# route around a radar nobody has any evidence of - anchored, at that,
		# to a position that is itself only a guess.
		force_spots.append(0.0)

	threat_registry.update_team(team_id, ids, data, force_spots, grows)


## How far `enemy` can force-spot regardless of anyone's concealment: radar or
## hydroacoustic search, whichever is further.
##
## This is the half of a threat circle that concealment cannot answer. A
## destroyer sizes its standoff on its own concealment radius and is right to,
## until a cruiser eight kilometres away turns on radar - at which point the
## whole calculation is void and the only number that matters is the cruiser's.
## Routing that models only concealment sends that destroyer confidently into a
## bubble it cannot hide in.
##
## A consumable that is merely CARRIED counts too, at
## LATENT_FORCE_SPOT_FACTOR of its reach (see _latent_force_spot_reach). A
## spotter that only respects a radar once the button is pressed has already
## lost: by then it is deep inside the bubble with a turn and several kilometres
## of run between it and the edge, which is exactly the water a radar cruiser is
## carrying the consumable to catch it in. Discounting the latent bubble rather
## than stamping it full-size keeps the standoff honest - the danger is real but
## conditional, so it should cost less to approach than a radar already lit.
##
## Read live, and only for ships the team has a real position for (see the
## caller). Whether a consumable is RUNNING is arguably not something an
## unspotted contact should broadcast - but the moment it matters it has
## force-spotted us anyway, so modelling it is the difference between a bot that
## avoids radar and one that only ever discovers it from inside.
func _force_spot_reach(enemy: Ship) -> float:
	if enemy == null or enemy.concealment == null or enemy.concealment.params == null:
		return 0.0
	var cp := enemy.concealment.params.p() as ConcealmentParams
	if cp == null:
		return 0.0
	var active: float = maxf(maxf(cp.spotting_range_override, cp.radar_spotting_range_override), 0.0)
	return maxf(active, _latent_force_spot_reach(enemy) * LATENT_FORCE_SPOT_FACTOR)


## The reach of the radar / hydroacoustic search `enemy` is carrying but has not
## turned on, undiscounted; zero when it carries neither.
##
## Charges are checked: a consumable with none left is never coming on again, so
## its bubble stops existing rather than haunting the threat picture for the
## rest of the match. Ranges come off p() so upgrades and skills that extend
## radar are included, same as every other consumable read.
func _latent_force_spot_reach(enemy: Ship) -> float:
	var mgr: ConsumableManager = enemy.consumable_manager
	if mgr == null:
		return 0.0
	var best: float = 0.0
	for item in mgr.equipped_consumables:
		var reach: float = 0.0
		if item is Radar:
			reach = (item.p() as Radar).spotting_range
		elif item is HydroacousticSearch:
			reach = (item.p() as HydroacousticSearch).spotting_range
		else:
			continue
		var ip := item.p() as ConsumableItem
		if ip.max_stack != -1 and ip.max_stack - item.used <= 0:
			continue
		best = maxf(best, reach)
	return best


func _refresh_hydro_lkp(team_id: int, ship: Ship) -> void:
	if TeamState.refresh_fix(teams[team_id].hydro, ship, current_time, HYDRO_LKP_INTERVAL):
		_write_unspotted_lkp(team_id, ship, current_time)


func _refresh_radar_lkp(team_id: int, ship: Ship) -> void:
	if TeamState.refresh_fix(teams[team_id].radar, ship, current_time, HYDRO_LKP_INTERVAL):
		_write_unspotted_lkp(team_id, ship, current_time)


## One-directional: team_id is always the spotting plane's team.
func _refresh_air_lkp(team_id: int, ship: Ship) -> void:
	if TeamState.refresh_fix(teams[team_id].air, ship, current_time, HYDRO_LKP_INTERVAL):
		_write_unspotted_lkp(team_id, ship, current_time)


## Called by AviationController when a squadron leaves the deck. Putting aircraft
## up gives the carrier away: it is reported to the enemy team as a single air
## contact, frozen where the launch happened, for AIRCRAFT_LAUNCH_REVEAL_TIME.
##
## Routed through the air LKP tables rather than inventing a parallel channel, so
## it inherits the whole source = 3 pipeline already in place - _send_air_syncs()
## pings enemy humans (3-D ghost via Ship._update_radar_ghost, amber marker via
## the minimap's AIR_CONTACT state), and the _write_unspotted_lkp() call puts the
## same intel in front of the bots. Both sides of the enemy team learn it at once.
func report_aircraft_launch(ship: Ship) -> void:
	if not is_instance_valid(ship) or ship.team == null:
		return
	if ship.health_controller == null or not ship.health_controller.is_alive():
		return
	var enemy_team_id: int = 1 if ship.team.team_id == 0 else 0
	var t := teams[enemy_team_id]
	# Written once here and never refreshed for the life of the reveal - that is
	# what makes it a single ping rather than a live track. A carrier that keeps
	# launching keeps re-reporting itself, which is the intent.
	var fix: TeamState.SensorFix = t.air.get(ship)
	if fix == null:
		fix = TeamState.SensorFix.new()
		t.air[ship] = fix
	fix.pos = ship.global_position
	fix.time = current_time
	t.launch_reveals[ship] = current_time + AIRCRAFT_LAUNCH_REVEAL_TIME
	_write_unspotted_lkp(enemy_team_id, ship, current_time)


## Re-asserts still-live launch reveals into this frame's air-contact set.
## SensorFix.in_range is wiped at the top of every detection pass and refilled
## only by aircraft that actually hold line of sight, so a reveal has to be put
## back each frame until it lapses. Letting it fall out on expiry is precisely
## what makes _send_air_syncs() emit the clear packet and retire the contact -
## no separate teardown needed.
func _apply_launch_reveals() -> void:
	for t in teams:
		var reveals := t.launch_reveals
		for ship in reveals.keys():
			if not is_instance_valid(ship) or ship.health_controller.is_dead() \
					or current_time >= reveals[ship]:
				reveals.erase(ship)
				continue
			var fix: TeamState.SensorFix = t.air.get(ship)
			if fix != null:
				fix.in_range = true
			# Reported to the enemy as an air contact, so the carrier is detected
			# and must know it — a bot carrier stops acting as though it were
			# dark. No spotting provider: the launch gave it away, not an enemy.
			ship.det_air = true


func _send_hydro_syncs() -> void:
	for t in teams:
		_send_sensor_syncs(t.id, t.hydro, 1)


func _send_radar_syncs() -> void:
	for t in teams:
		_send_sensor_syncs(t.id, t.radar, 2)


func _send_air_syncs() -> void:
	for t in teams:
		_send_sensor_syncs(t.id, t.air, 3)


## Pings every in-range fix to the team's humans each frame; a fix that left
## range gets one clear packet and is dropped.
func _send_sensor_syncs(team_id: int, fixes: Dictionary[Ship, TeamState.SensorFix], source: int) -> void:
	for ship in fixes:
		var fix: TeamState.SensorFix = fixes[ship]
		if not fix.in_range or not is_instance_valid(ship):
			continue
		# A LOS-visible ship uses its real position so the ping does not fight the normal sync.
		var pos: Vector3 = ship.global_position if ship.visible_to_enemy else fix.pos
		_send_unspotted_to_team(team_id, ship, ship.sync_ship_lkp(pos, _lkp_marker_rotation(team_id, ship), true, source))

	for ship in fixes.keys():
		var fix: TeamState.SensorFix = fixes[ship]
		if fix.in_range:
			continue
		if is_instance_valid(ship) and not ship.health_controller.is_dead():
			_send_unspotted_to_team(team_id, ship, ship.sync_ship_lkp(fix.pos, _lkp_marker_rotation(team_id, ship), false, source))
		fixes.erase(ship)


func _send_unspotted_to_team(team_id: int, ship: Ship, bytes: PackedByteArray) -> void:
	for p_name in players:
		var p_entry = players[p_name]
		var p_ship: Ship = p_entry[0]
		if p_ship.team.team_id == team_id and not p_ship.team.is_bot:
			ship.sync_unspotted.rpc_id(p_entry[2], bytes)
