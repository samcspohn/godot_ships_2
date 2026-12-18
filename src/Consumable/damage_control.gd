# src/consumables/damage_control_party.gd
extends ConsumableItem
class_name DamageControl
@export var duration_reduction = 0.35
@export var damage_reduction = 0.35
@export var chance_reduction = 0.35

func _init():
	type = ConsumableType.DAMAGE_CONTROL

func _ready() -> void:
	# Initialize any necessary variables or states
	pass

func effect(ship: Ship) -> void:
	var p := self.p() as DamageControl
	var fire_params := ship.fire_manager.fparams.dynamic_mod as DOTParams
	var resist_params := ship.fire_manager.rparams.dynamic_mod as ResistanceParams
	fire_params.dur *= p.duration_reduction
	fire_params.dmg_rate *= p.damage_reduction
	resist_params.resistance = 1.0 - (1.0 - resist_params.resistance) * p.chance_reduction
	resist_params.buildup_reduction_rate *= 10.0
	resist_params.reduction_block_rate *= 0.0

	var flood_params := ship.flood_manager.dot_params.dynamic_mod as DOTParams
	var flood_rparams := ship.flood_manager.rparams.dynamic_mod as ResistanceParams
	flood_params.dur *= p.duration_reduction
	flood_params.dmg_rate *= p.damage_reduction
	flood_rparams.resistance = 1.0 - (1.0 - flood_rparams.resistance) * p.chance_reduction
	flood_rparams.buildup_reduction_rate *= 10.0
	flood_rparams.reduction_block_rate *= 0.0

func apply_effect(ship: Ship) -> void:
	ship.add_dynamic_mod(effect)

func remove_effect(ship: Ship) -> void:
	ship.remove_dynamic_mod(effect)

func can_use(_ship: Ship) -> bool:
	# Can always use damage control (it will reduce existing fire damage/duration)
	return true

func _get_stat_lines(_ship: Ship = null) -> Array[String]:
	var p := self.p() as DamageControl
	return [
		"Fire/flood duration: -%.0f%%" % ((1 - p.duration_reduction) * 100.0),
		"Fire/flood damage: -%.0f%%" % ((1 - p.damage_reduction) * 100.0),
		"Fire/flood chance: -%.0f%%" % ((1 - p.chance_reduction) * 100.0),
		"Buildup reduction: 10x",
	]

func to_bytes() -> PackedByteArray:
	var writer := StreamPeerBuffer.new()
	writer.put_var(super.to_bytes())
	writer.put_float(dynamic_mod.duration_reduction)
	writer.put_float(dynamic_mod.damage_reduction)
	writer.put_float(dynamic_mod.chance_reduction)
	return writer.get_data_array()

func from_bytes(data: PackedByteArray) -> void:
	var reader := StreamPeerBuffer.new()
	reader.data_array = data
	super.from_bytes(reader.get_var())
	dynamic_mod.duration_reduction = reader.get_float()
	dynamic_mod.damage_reduction = reader.get_float()
	dynamic_mod.chance_reduction = reader.get_float()
