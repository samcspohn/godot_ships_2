@tool
class_name ShipEntry
extends Resource

@export var id: String = "":
	set(value):
		id = value
		_sync_resource_name()

@export var display_name: String = "":
	set(value):
		display_name = value
		_sync_resource_name()

@export_file("*.tscn") var scene_path: String = ""
@export var ship_class: Ship.ShipClass = Ship.ShipClass.BB
@export var tier: int = 10
@export var in_port: bool = true
@export var in_bot_pool: bool = true


func _sync_resource_name() -> void:
	if display_name.is_empty():
		resource_name = id
	elif id.is_empty() or display_name == id:
		resource_name = display_name
	else:
		resource_name = "%s (%s)" % [display_name, id]
	emit_changed()
