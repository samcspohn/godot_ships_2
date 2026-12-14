extends SceneTree

func _initialize() -> void:
	await process_frame
	var r = load("res://src/replay/replay_file_reader.gd").new()
	if r.load_file(CmdArgs.value("--replay", "")) != OK:
		quit(1)
		return
	var t := 0.0
	var end: float = r.snapshot_index[-1].timestamp
	while t < end:
		var snap: Dictionary = r.read_snapshot_at(t)
		for id in snap:
			var i: int = r.bot_debug_index(id, t)
			if i < 0:
				continue
			var b: Dictionary = r.bot_debug_record(id, i)
			var dp: Vector2 = b.get("dest_pos", Vector2.INF)
			if not dp.is_finite():
				continue
			var p := Vector2(snap[id].pos.x, snap[id].pos.z)
			print("%.0f %d %.0f %.0f %.0f %.0f %.0f %s | %s" % [t, id, p.x, p.y, dp.x, dp.y, p.distance_to(dp), b.get("skill", ""), String(b.get("st_text", "")).left(90)])
		t += 5.0
	quit(0)
