extends Skill

## Secondary Pyrotechnician — all classes, Tier 1.
## Incendiary shell preparation improves secondary fire-starting ability.

const FIRE_CHANCE_BONUS: float = 0.01

func _init() -> void:
	skill_id = "spyro"
	name = "Secondary Pyrotechnician"
	tier = 1
	cost = 1
	flavor_text = "Incendiary shell preparation improves secondary fire-starting ability."
	tooltip_stats = [
		{"stat": "Secondary Fire Chance", "value": "+%.0f%%" % (FIRE_CHANCE_BONUS * 100.0), "positive": true},
	]

func _a(ship: Ship) -> void:
	for sec: SecSubController in ship.secondary_controller.sub_controllers:
		var params := sec.params.dynamic_mod as GunParams
		if params.shell1 != null:
			params.shell1.fire_chance += FIRE_CHANCE_BONUS
		if params.shell2 != null:
			params.shell2.fire_chance += FIRE_CHANCE_BONUS
