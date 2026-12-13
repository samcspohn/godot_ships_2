extends Node

var available_servers = []
var min_players = 2
var connecting_clients = {}
var available_ports = []  # List to track available ports
var port_range_start = 28970  # Starting port for game servers
var port_range_end = 29000    # Ending port for game servers

# Ship class constants matching Ship.ShipClass enum
const SHIP_CLASS_BB = 0  # Battleship
const SHIP_CLASS_CA = 1  # Cruiser
const SHIP_CLASS_DD = 2  # Destroyer
const SHIP_CLASS_CV = 3  # Carrier
const NUM_SHIPS_PER_TEAM = 12

# Ship data: path -> {class, tier}
const SHIP_DATA = {
	"res://assets/Ships/Bismarck/Bismarck3.tscn": {"class": SHIP_CLASS_BB, "tier": 8},
	# "res://assets/Ships/H45/H45.tscn": {"class": SHIP_CLASS_BB, "tier": 11},
	"res://assets/Ships/H44/H44.2.tscn": {"class": SHIP_CLASS_BB, "tier": 11},
	"res://assets/Ships/H42/H42.tscn": {"class": SHIP_CLASS_BB, "tier": 10},
	"res://assets/Ships/SP1/SP1.tscn": {"class": SHIP_CLASS_DD, "tier": 10},
	"res://assets/Ships/SP1_t11.tscn": {"class": SHIP_CLASS_DD, "tier": 11},
	"res://assets/Ships/Yamato/Yamato.tscn": {"class": SHIP_CLASS_BB, "tier": 10},
	"res://assets/Ships/Montana/Montana.tscn": {"class": SHIP_CLASS_BB, "tier": 10},
	"res://assets/Ships/Vermont/Montana_t11.tscn": {"class": SHIP_CLASS_BB, "tier": 11},
	"res://assets/Ships/DesMoines/DesMoines.tscn": {"class": SHIP_CLASS_CA, "tier": 10},
	"res://assets/Ships/Shimakaze/Shimakaze.tscn": {"class": SHIP_CLASS_DD, "tier": 10},
	"res://assets/Ships/GrafZeppelin/GrafZeppelin.tscn": {"class": SHIP_CLASS_CV, "tier": 10},
	"res://assets/Ships/MLK-16-130/MLK-16-130.tscn": {"class": SHIP_CLASS_CA, "tier": 10},
	"res://assets/Ships/Bigensk.tscn": {"class": SHIP_CLASS_CA, "tier": 11}
}

var _ship_data_cache: Dictionary = {}

# Available ships by class for bot team generation
const SHIPS_BY_CLASS = {
	SHIP_CLASS_BB: [
		# "res://assets/Ships/Bismarck/Bismarck3.tscn",
		# "res://assets/Ships/H45/H45.tscn",
		"res://assets/Ships/H44/H44.2.tscn",
		"res://assets/Ships/H42/H42.tscn",
		"res://assets/Ships/Vermont/Montana_t11.tscn",
		"res://assets/Ships/Yamato/Yamato.tscn",
		"res://assets/Ships/Montana/Montana.tscn"
	],
	SHIP_CLASS_CA: [
		"res://assets/Ships/DesMoines/DesMoines.tscn",
		"res://assets/Ships/MLK-16-130/MLK-16-130.tscn"
	],
	SHIP_CLASS_DD: [
		"res://assets/Ships/Shimakaze/Shimakaze.tscn",
		"res://assets/Ships/SP1/SP1.tscn"
	],
	SHIP_CLASS_CV: [
		"res://assets/Ships/GrafZeppelin/GrafZeppelin.tscn"
	]
}
var udp
func _ready():
	# Available ports start empty — servers register themselves via UDP
	available_ports = []

	# Setup UDP beacon for server discovery
	udp = PacketPeerUDP.new()
	udp.bind(28961)  # Matchmaker port

func _process(_delta: float) -> void:
		if udp.get_available_packet_count() > 0:
			var packet = udp.get_packet()
			var sender_ip = udp.get_packet_ip()
			var sender_port = udp.get_packet_port()

			var info = {"ip": sender_ip, "port": sender_port}
			var packet_str = packet.get_string_from_utf8()
			var json = JSON.new()
			var err = json.parse(packet_str)
			if err != OK:
				push_error("Failed to parse packet data")
				return
			var packet_result = json.data
			if packet_result["request"] == "request_server":
				# Track this connecting client
				var client_data = {
					"ship": packet_result['selected_ship'],
					"single_player": packet_result.get('single_player', false),
					"player_name": packet_result.get('player_name', 'Player'),
					"scenario": packet_result.get('scenario', {}),
					"control": str(packet_result.get('control', ''))
				}
				connecting_clients[info] = client_data
			elif packet_result["request"] == "leave_queue":
				connecting_clients.erase(info)
			elif packet_result["request"] == "server_available":
				var port = int(packet_result.get("port", 0))
				if port > 0:
					release_port(port)
					print("Matchmaker: Server on port ", port, " is now available")
					return
			elif packet_result["request"] == "server_register":
				var port = int(packet_result.get("port", 0))
				if port > 0:
					release_port(port)
					print("Matchmaker: Server registered on port ", port)
					return

			# Check if we have a single player request
			var single_player_client = null
			for client in connecting_clients:
				if connecting_clients[client]["single_player"]:
					single_player_client = client
					break

			# Handle single player mode
			if single_player_client != null:
				# Find an available port for the server
				var server_port = find_available_port()
				if server_port == -1:
					push_error("No available ports for game server!")
					return

				var team = {}
				var client_data = connecting_clients[single_player_client]

				if not client_data["scenario"].is_empty():
					team = scenario_team(client_data["scenario"], client_data["control"], client_data["player_name"])
				elif true:
					team = create_balanced_single_player_teams(client_data["player_name"], client_data["ship"])
				elif false:
					# --- TEMPORARY: player ship on team 0, H44 bot on team 1 ---
					team = {
						client_data["player_name"]: {
							"team": "0",
							"player_id": client_data["player_name"],
							"ship": client_data["ship"],
							"is_bot": false,
							"spawn_position": 0
						},
						"1001": {
							"team": "1",
							"player_id": "1001",
							"ship": "res://assets/Ships/H44/H44.2.tscn",
							# "ship": "res://assets/Ships/DesMoines/DesMoines.tscn",
							"is_bot": true,
							"spawn_position": 0
						}
					}
				elif true:
					# --- TEMPORARY: all bots H42 ---
					team = {
						client_data["player_name"]: {
							"team": "0",
							"player_id": client_data["player_name"],
							"ship": client_data["ship"],
							"is_bot": false,
							"spawn_position": 0
						}}
					for i in range(11):
						var bot_id = str(1001 + i)
						team[bot_id] = {
							"team": "0",
							"player_id": bot_id,
							"ship": "res://assets/Ships/H42/H42.tscn",
							"is_bot": true,
							"spawn_position": i + 1
						}
					for i in range(12):
						var bot_id = str(1012 + i)
						team[bot_id] = {
							"team": "1",
							"player_id": bot_id,
							"ship": "res://assets/Ships/H42/H42.tscn",
							"is_bot": true,
							"spawn_position": i
						}

				var team_info = {
					"team": team
				}
				if client_data["scenario"].has("scenario"):
					team_info["scenario"] = client_data["scenario"]["scenario"]

				print("Single player team info created: ", team_info)

				# Save team info
				var team_file_path = "user://team_info.json"
				var file = FileAccess.open(team_file_path, FileAccess.WRITE)
				file.store_string(JSON.stringify(team_info))
				file.close()

				# Mark this port as in use
				mark_port_as_used(server_port)

				# Send server info to the single player
				var server_info = {
					"ip": "127.0.0.1",
					"port": server_port,
					"player_id": "0",
					"max_players": GameSettings.MAX_PLAYERS
				}

				udp.set_dest_address(single_player_client["ip"], single_player_client["port"])
				udp.put_packet(var_to_bytes(server_info))

				# Remove the single player client from queue
				connecting_clients.erase(single_player_client)
				return

			# Check if we have enough multiplayer clients to start a game
			if connecting_clients.size() >= min_players:
				# Check if all clients are multiplayer (not single player)
				var multiplayer_clients = []
				for client in connecting_clients:
					if not connecting_clients[client]["single_player"]:
						multiplayer_clients.append(client)

				if multiplayer_clients.size() < min_players:
					return  # Not enough multiplayer clients yet

				# Find an available port for the server
				var server_port = find_available_port()
				if server_port == -1:
					push_error("No available ports for game server!")
					return

				# Send team info to the server (as a file for simplicity)
				var team = {}
				for i in range(min_players):
					var client = multiplayer_clients[i]
					# Get the ship type from the client
					var ship_type = connecting_clients[client]["ship"]
					var player_name = connecting_clients[client]["player_name"]
					# Assign a team ID to each client
					var team_id = i % 2  # Simple round-robin assignment
					team[player_name] = {
						"team": str(team_id),
						"player_id": player_name,
						"ship": ship_type,
						"is_bot": false
					}
				var team_info = {
					"team": team
				}
				var team_file_path = "user://team_info.json"
				var file = FileAccess.open(team_file_path, FileAccess.WRITE)
				file.store_string(JSON.stringify(team_info))
				file.close()


				# Mark this port as in use
				mark_port_as_used(server_port)

				# Notify all connecting clients
				for i in range(min_players):
					var client = multiplayer_clients[i]

					# Get server info with the newly assigned port
					var server_info = {
						"ip": "127.0.0.1",
						"port": server_port,
						"player_id": str(i),
						"max_players": GameSettings.MAX_PLAYERS
					}

					# Reply with server connection details
					udp.set_dest_address(client["ip"], client["port"])
					udp.put_packet(var_to_bytes(server_info))

				# Remove the clients that have been assigned to a server
				for i in range(min_players):
					var client = multiplayer_clients[i]
					connecting_clients.erase(client)

## The scenario roster with `control` handed to the player under their name.
static func scenario_team(scenario: Dictionary, control: String, player_name: String) -> Dictionary:
	var team: Dictionary = {}
	for key in scenario["team"]:
		var e: Dictionary = scenario["team"][key].duplicate(true)
		if key == control:
			e["is_bot"] = false
			e["player_id"] = player_name
			e.erase("fixed")
			team[player_name] = e
		else:
			e["is_bot"] = true
			team[key if key != player_name else key + "_bot"] = e
	return team

# Initialize the list of available ports
func initialize_available_ports():
	# Legacy: no longer called. Servers register themselves via UDP.
	for port in range(port_range_start, port_range_end + 1):
		available_ports.append(port)

# Find an available port for a new game server
func find_available_port():
	if available_ports.size() > 0:
		return available_ports[0]  # Return the first available port
	return -1  # No ports available

# Mark a port as being in use (remove from available ports)
func mark_port_as_used(port):
	available_ports.erase(port)

# Release a port when a server shuts down (could be called from a signal)
func release_port(port):
	if port >= port_range_start and port <= port_range_end and not port in available_ports:
		available_ports.append(port)
		# Sort to keep order
		available_ports.sort()

func find_best_game_server():
	# This function is now only used as a fallback
	var port = find_available_port()
	if port == -1:
		port = GameSettings.DEFAULT_PORT

	return {
		"ip": "127.0.0.1",
		"port": port,
		"max_players": GameSettings.MAX_PLAYERS
	}

# Create balanced teams for single player mode
# Each team will have 3-4 destroyers, 3-4 cruisers, and 3-4 battleships (10 total)
# The player's ship class is accounted for to ensure balance
# Both teams will have identical ship compositions (mirrored) for tier balance
# Spawn positions: Ships are grouped into 3 clusters (left flank, center, right flank)
# Each cluster contains one of each class (DD, CA, BB), with the bonus class adding a 4th to one cluster
# Cluster order is shuffled so the player can end up on either flank or in the middle
## Aptitude for the bots in a single-player lineup - see BotAptitude.
##
## Empty means deal each side a spread (BotAptitude.deal): mostly regulars, a few
## recruits, a few veterans, an ace or two. Both sides are dealt separately from
## the same weights, so neither gets a handicap and neither gets the same team
## twice.
##
## Put a tier name here ("ACE", "RECRUIT", ...) to force every bot to it instead,
## which is the knob to reach for when tuning one tier and wanting a whole match
## of it to watch.
const SINGLE_PLAYER_BOT_APTITUDE: String = ""

## Tiers for `count` bots: the forced tier if one is set above, otherwise a dealt
## spread.
func _deal_bot_aptitudes(count: int) -> Array:
	if not SINGLE_PLAYER_BOT_APTITUDE.is_empty():
		var forced: Array = []
		for i in range(count):
			forced.append(SINGLE_PLAYER_BOT_APTITUDE)
		return forced
	var dealt: Array = []
	for lv in BotAptitude.deal(count):
		dealt.append(lv)
	return dealt

func _get_ship_data(ship_path: String) -> Dictionary:
	if SHIP_DATA.has(ship_path):
		return SHIP_DATA[ship_path]
	if _ship_data_cache.has(ship_path):
		return _ship_data_cache[ship_path]
	var ship_class: int = SHIP_CLASS_CA
	var tier: int = 10
	var found_class := false
	var found_tier := false
	if ResourceLoader.exists(ship_path):
		var scene: PackedScene = load(ship_path) as PackedScene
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
			scene = state.get_node_instance(0)
	var data := {"class": ship_class, "tier": tier}
	_ship_data_cache[ship_path] = data
	return data

func create_balanced_single_player_teams(player_name: String, player_ship: String) -> Dictionary:
	var team = {}

	# Determine player's ship class
	var player_ship_data = _get_ship_data(player_ship)
	var player_ship_class = player_ship_data["class"]

	# # Define team composition: 10 ships per team
	# # Randomly choose which class gets 4 ships (others get 3)
	# var class_counts = {
	# 	SHIP_CLASS_BB: floor(NUM_SHIPS_PER_TEAM / 3.0),
	# 	SHIP_CLASS_CA: floor(NUM_SHIPS_PER_TEAM / 3.0),
	# 	SHIP_CLASS_DD: floor(NUM_SHIPS_PER_TEAM / 3.0)
	# }
	# var left_over = NUM_SHIPS_PER_TEAM - (class_counts[SHIP_CLASS_BB] + class_counts[SHIP_CLASS_CA] + class_counts[SHIP_CLASS_DD])
	# var classes = [SHIP_CLASS_BB, SHIP_CLASS_CA, SHIP_CLASS_DD]
	# # var bonus_class = classes[randi() % classes.size()]
	# var bonus_class = SHIP_CLASS_BB
	# # for i in range(left_over):
	# # 	var bonus_class = classes[i % classes.size()]
	# # 	class_counts[bonus_class] += 1
	# # var bonus_class = SHIP_CLASS_BB
	# class_counts[bonus_class] += 1

	# # Build the ship list for each class
	# # This ensures both teams have identical tier compositions
	# var ships_by_class_list = {
	# 	SHIP_CLASS_BB: [],
	# 	SHIP_CLASS_CA: [],
	# 	SHIP_CLASS_DD: []
	# }

	# for ship_class in [SHIP_CLASS_BB, SHIP_CLASS_CA, SHIP_CLASS_DD]:
	# 	var ships_available = SHIPS_BY_CLASS[ship_class]
	# 	var count = class_counts[ship_class]

	# 	# If this is the player's class, ensure player's exact ship is included first
	# 	if ship_class == player_ship_class:
	# 		ships_by_class_list[ship_class].append(player_ship)
	# 		var remaining = count - 1
	# 		var ship_index = 0
	# 		while remaining > 0:
	# 			var ship_path = ships_available[ship_index % ships_available.size()]
	# 			ships_by_class_list[ship_class].append(ship_path)
	# 			ship_index += 1
	# 			remaining -= 1
	# 	else:
	# 		for i in range(count):
	# 			var ship_path = ships_available[i % ships_available.size()]
	# 			ships_by_class_list[ship_class].append(ship_path)

	# # Build 3 clusters, each with one ship per class
	# # A cluster is an array of {"class": ship_class, "ship": ship_path, "is_player": bool}
	# var num_clusters = ceili(NUM_SHIPS_PER_TEAM / 3.0)
	# var clusters = []

	# # Track consumption index per class
	# var class_consume_index = {
	# 	SHIP_CLASS_BB: 0,
	# 	SHIP_CLASS_CA: 0,
	# 	SHIP_CLASS_DD: 0
	# }

	# # Fill base clusters: one DD, one CA, one BB each
	# for cluster_idx in range(num_clusters):
	# 	clusters.append([])
	# 	for ship_class in [SHIP_CLASS_DD, SHIP_CLASS_CA, SHIP_CLASS_BB]:
	# 		var idx = class_consume_index[ship_class]
	# 		if idx < ships_by_class_list[ship_class].size():
	# 			var ship_path = ships_by_class_list[ship_class][idx]
	# 			var is_player = (ship_path == player_ship and idx == 0 and ship_class == player_ship_class)
	# 			clusters[cluster_idx].append({
	# 				"class": ship_class,
	# 				"ship": ship_path,
	# 				"is_player": is_player
	# 			})
	# 			class_consume_index[ship_class] = idx + 1

	# # Add the bonus (4th) ship from the bonus class to a random cluster
	# var bonus_idx = class_consume_index[bonus_class]
	# if bonus_idx < ships_by_class_list[bonus_class].size():
	# 	var ship_path = ships_by_class_list[bonus_class][bonus_idx]
	# 	var is_player = (ship_path == player_ship and bonus_idx == 0 and bonus_class == player_ship_class)
	# 	var bonus_cluster = randi() % num_clusters
	# 	clusters[bonus_cluster].append({
	# 		"class": bonus_class,
	# 		"ship": ship_path,
	# 		"is_player": is_player
	# 	})

	# # Shuffle order within each cluster (so DD/CA/BB positions vary within the group)
	# for cluster in clusters:
	# 	cluster.shuffle()

	# # Shuffle the order of the 3 clusters (left flank, center, right flank)
	# clusters.shuffle()

	# # Flatten clusters into a single ordered spawn list
	# var spawn_list = []  # Array of {"class", "ship", "is_player"} in spawn position order
	# for cluster in clusters:
	# 	for entry in cluster:
	# 		spawn_list.append(entry)

	# print("=== Spawn Order (positions 0-%d) ===" % (spawn_list.size() - 1))
	# for i in range(spawn_list.size()):
	# 	var class_label = ["BB", "CA", "DD"][spawn_list[i]["class"]]
	# 	var player_marker = " [PLAYER]" if spawn_list[i]["is_player"] else ""
	# 	print("  Position %d: %s (%s)%s" % [i, class_label, spawn_list[i]["ship"].get_file(), player_marker])

	# Only BB/CA/DD are dealt round-robin as filler; the carrier slot is placed
	# explicitly below so there is exactly one per team rather than however many
	# the rotation happens to land on.
	var classes = [SHIP_CLASS_BB, SHIP_CLASS_CA, SHIP_CLASS_DD]
	var spawn_classes = [[], [], [], []]  # indexed by ship class, carrier included
	# var player_class_index = classes.find(player_ship_class)
	spawn_classes[player_ship_class].append({
		"class": player_ship_class,
		"ship": player_ship,
		"is_player": true
	})

	# One carrier per team. Both teams are built from this same spawn list, so a
	# single entry here yields one carrier per side. When the player is already
	# in a carrier their own entry fills their team's slot and the mirrored bot
	# fills the enemy's - adding another would put two carriers on their team.
	var bot_cv_count := 0
	# if player_ship_class != SHIP_CLASS_CV:
	# 	var cv_pool: Array = SHIPS_BY_CLASS[SHIP_CLASS_CV]
	# 	spawn_classes[SHIP_CLASS_CV].append({
	# 		"class": SHIP_CLASS_CV,
	# 		"ship": cv_pool[randi() % cv_pool.size()],
	# 		"is_player": false
	# 	})
	# 	bot_cv_count = 1

	var class_index = (classes.find(player_ship_class) + 1) % classes.size()
	# the carrier takes one of the team's slots rather than adding to them
	for i in range(NUM_SHIPS_PER_TEAM - 1 - bot_cv_count):
		var ship_class = classes[class_index]
		var ship_path = SHIPS_BY_CLASS[ship_class][randi() % SHIPS_BY_CLASS[ship_class].size()]  # Just take a random ship of that class
		# var is_player = (ship_class == player_ship_class)
		spawn_classes[ship_class].append({
			"class": ship_class,
			"ship": ship_path,
			"is_player": false
		})
		class_index = (class_index + 1) % classes.size()

	for class_list in spawn_classes:
		class_list.shuffle()
	spawn_classes.shuffle()

	var spawn_list = []
	var max_class_size := 0
	for cls in spawn_classes:
		max_class_size = maxi(max_class_size, cls.size())
	for i in range(max_class_size):
		for cls in spawn_classes:
			if i < cls.size():
				spawn_list.append(cls[i])

	# Randomize which team the player is on
	var player_team_id = randi() % 2
	# var player_team_id = 0  # For testing, put player on team 0
	var enemy_team_id = 1 - player_team_id
	print("Player assigned to team %d" % player_team_id)

	var bot_id_counter = 1001

	# One spread per side. The player's team is a bot short - the player is in it
	# - so the two deals are for different counts and are drawn separately.
	var player_team_bot_count: int = 0
	for entry in spawn_list:
		if not entry["is_player"]:
			player_team_bot_count += 1
	var player_team_aptitudes: Array = _deal_bot_aptitudes(player_team_bot_count)
	var enemy_team_aptitudes: Array = _deal_bot_aptitudes(spawn_list.size())
	var player_team_apt_idx: int = 0
	var enemy_team_apt_idx: int = 0

	# Fill player's team using the spawn list
	for spawn_pos in range(spawn_list.size()):
		var entry = spawn_list[spawn_pos]
		if entry["is_player"]:
			team[player_name] = {
				"team": str(player_team_id),
				"player_id": player_name,
				"ship": entry["ship"],
				"is_bot": false,
				"spawn_position": spawn_pos
			}
		else:
			var bot_id = str(bot_id_counter)
			bot_id_counter += 1
			team[bot_id] = {
				"team": str(player_team_id),
				"player_id": bot_id,
				"ship": entry["ship"],
				"is_bot": true,
				"aptitude": player_team_aptitudes[player_team_apt_idx],
				"spawn_position": spawn_pos
			}
			player_team_apt_idx += 1

	# Fill enemy team - same spawn list for mirrored tier balance
	for spawn_pos in range(spawn_list.size()):
		var entry = spawn_list[spawn_pos]
		var bot_id = str(bot_id_counter)
		bot_id_counter += 1
		team[bot_id] = {
			"team": str(enemy_team_id),
			"player_id": bot_id,
			"ship": entry["ship"],
			"is_bot": true,
			"aptitude": enemy_team_aptitudes[enemy_team_apt_idx],
			"spawn_position": spawn_pos
		}
		enemy_team_apt_idx += 1

	# Log team composition for debugging
	_log_team_composition(team)

	return team

func _log_team_composition(team: Dictionary) -> void:
	var team0_tiers = []
	var team1_tiers = []
	var team0_classes = {SHIP_CLASS_BB: 0, SHIP_CLASS_CA: 0, SHIP_CLASS_DD: 0, SHIP_CLASS_CV: 0}
	var team1_classes = {SHIP_CLASS_BB: 0, SHIP_CLASS_CA: 0, SHIP_CLASS_DD: 0, SHIP_CLASS_CV: 0}

	for key in team:
		var ship_path = team[key]["ship"]
		var ship_data = _get_ship_data(ship_path)
		var tier = ship_data["tier"]
		var ship_class = ship_data["class"]

		if team[key]["team"] == "0":
			team0_tiers.append(tier)
			team0_classes[ship_class] += 1
		else:
			team1_tiers.append(tier)
			team1_classes[ship_class] += 1

	print("=== Team Composition ===")
	print("Team 0: %d ships (BB:%d CA:%d DD:%d CV:%d) - Tiers: %s (avg: %.1f)" % [
		team0_tiers.size(),
		team0_classes[SHIP_CLASS_BB],
		team0_classes[SHIP_CLASS_CA],
		team0_classes[SHIP_CLASS_DD],
		team0_classes[SHIP_CLASS_CV],
		str(team0_tiers),
		_array_average(team0_tiers)
	])
	print("Team 1: %d ships (BB:%d CA:%d DD:%d CV:%d) - Tiers: %s (avg: %.1f)" % [
		team1_tiers.size(),
		team1_classes[SHIP_CLASS_BB],
		team1_classes[SHIP_CLASS_CA],
		team1_classes[SHIP_CLASS_DD],
		team1_classes[SHIP_CLASS_CV],
		str(team1_tiers),
		_array_average(team1_tiers)
	])
	print("========================")

func _array_average(arr: Array) -> float:
	if arr.is_empty():
		return 0.0
	var total = 0.0
	for val in arr:
		total += val
	return total / arr.size()
