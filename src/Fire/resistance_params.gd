extends Moddable
class_name ResistanceParams

const PITY_MIN: float = 0.33
const PITY_MAX: float = 1.33

@export_range(0.0, 1.0, 0.01) var resistance: float = 0.5
@export var buildup_reduction_rate: float = 0.005
@export_storage var reduction_block_rate: float = 1.0

static func pity_cdf(pity: float, pity_min: float = PITY_MIN, pity_max: float = PITY_MAX) -> float:
	if pity <= pity_min:
		return 0.0
	if pity >= pity_max:
		return 1.0
	var t: float = (pity - pity_min) / (pity_max - pity_min)
	return 1.0 - pow(1.0 - t * t * t, 6.0)

func to_bytes() -> PackedByteArray:
	var writer = StreamPeerBuffer.new()
	writer.put_float(dynamic_mod.resistance)
	return writer.get_data_array()

func from_bytes(data: PackedByteArray) -> void:
	var reader = StreamPeerBuffer.new()
	reader.data_array = data
	dynamic_mod.resistance = reader.get_float()
