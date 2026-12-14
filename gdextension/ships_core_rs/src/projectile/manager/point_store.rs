//! Point tables held natively: the runtime worker writes buckets straight in, file-mode tables are put in once,
//! and `best` answers a lookup (PointTable.best_sorted's corner blend and early-exit walk) without GDScript.

use godot::classes::file_access::{CompressionMode, ModeFlags};
use godot::classes::FileAccess;
use godot::prelude::*;
use std::collections::HashMap;
use std::hash::Hasher;
use std::sync::{Arc, RwLock};

use crate::shm::{self, Shared};

/// Aim roles per bucket: superstructure twice (fore and aft of its middle, so a fire on one leaves the other),
/// casemate, citadel, bow, stern.
pub(crate) const ROLES: usize = 6;
/// Saturable sections, PointTable.SAT_SECTIONS order: one mask bit each.
const SAT_SECTIONS: [i32; 4] = [2, 3, 4, 5];
const SEC_CITADEL: i32 = 1;
const SEC_SUPER: i32 = 5;
pub(crate) const MASKS: usize = 1 << SAT_SECTIONS.len();
const NO_POINT: u32 = u32::MAX;
/// Every role of a mapped bucket the file did not build.
const UNBUILT: u32 = u32::MAX - 1;
/// Any edit to this file (layout, `reduce`, the decode) renames every mapped table.
fn source_hash() -> u64 {
    static H: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *H.get_or_init(|| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        h.write(include_str!("point_store.rs").as_bytes());
        h.finish()
    })
}

/// One role's best point in a bucket: its value per shot (payout units, before shell damage) under each
/// saturation mask, and the share of its shells that land.
#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct Slot {
    pub point: u32,
    pub v: [f32; MASKS],
    pub landed: f32,
}

impl Slot {
    const NONE: Slot = Slot { point: NO_POINT, v: [0.0; MASKS], landed: 0.0 };

    /// Section i's saturable share per shot: what its pool pays on top of the hull's.
    pub fn draw(&self, i: usize) -> f32 {
        (self.v[0] - self.v[1 << i]).max(0.0)
    }

    /// Value per shot when section i's pool has `room[i]` per shot left (payout units); components are additive,
    /// so a mask is the case room 0 or unbounded.
    pub fn at_room(&self, room: &[f32; 4]) -> f32 {
        self.v[0] - (0..SAT_SECTIONS.len()).map(|i| (self.draw(i) - room[i]).max(0.0)).sum::<f32>()
    }
}

/// A saturation mask as room: drained sections have none.
pub(crate) fn mask_room(sat: i64) -> [f32; 4] {
    std::array::from_fn(|i| if sat.max(0) & (1 << i) != 0 { 0.0 } else { f32::INFINITY })
}

/// Room per shot (payout units) that `pools` (section HP left, SAT_SECTIONS order) leave a salvo of `shells`.
pub(crate) fn pool_room(pools: &[f32; 4], shells: f32, damage: f32) -> [f32; 4] {
    std::array::from_fn(|i| pools[i].max(0.0) / (shells * damage).max(1e-3))
}

/// The native code that builds point tables; PointTable.cache_path folds it in so an edit rebuilds them.
pub(crate) fn build_source_hash() -> u64 {
    const SOURCES: [&str; 14] = [include_str!("survey.rs"), include_str!("point_worker.rs"), include_str!("util.rs"),
        include_str!("../armor/mod.rs"), include_str!("../armor/mesh.rs"), include_str!("../armor/walk.rs"),
        include_str!("../armor/closure.rs"), include_str!("../armor/travel.rs"), include_str!("../armor/registry.rs"),
        include_str!("../data.rs"), include_str!("../../ballistics/drag_v2/mod.rs"), include_str!("../../ballistics/drag_v2/api3d.rs"),
        include_str!("../../ballistics/drag_v2/core2d.rs"), include_str!("../../ballistics/physics.rs")];
    static H: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *H.get_or_init(|| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        SOURCES.iter().for_each(|s| h.write(s.as_bytes()));
        h.finish()
    })
}

pub(crate) struct PtTable {
    pub ranges: Vec<f64>,
    pub aspects: Vec<f64>,
    pub points: Vec<Vector3>,
    pub n_comp: usize,
    /// Per point, its ArmorPart.Type section; -1 unknown.
    pub sections: Vec<i32>,
    /// Weight of a saturated section's component per pen-code slot (PointTable.PEN_CODES order).
    pub sat_w: [f32; 4],
    /// bucket (range_i * n_aspect + aspect_i) -> per point n_comp values then landed (probes); runtime tables only.
    pub buckets: HashMap<usize, Vec<f32>>,
    slots: Slots,
}

enum Slots {
    Built(HashMap<usize, [Slot; ROLES]>),
    /// File tables: one entry per bucket, shared across processes; with the count built.
    Mapped(Shared<[Slot; ROLES]>, usize),
}

pub(crate) type Store = Arc<RwLock<HashMap<String, Arc<RwLock<PtTable>>>>>;

pub(crate) struct Best {
    pub point: usize,
    pub value: f64,
    pub damage: f64,
    pub landed: f64,
    pub visited: usize,
}

impl PtTable {
    pub fn new(ranges: Vec<f64>, aspects: Vec<f64>, points: Vec<Vector3>, n_comp: usize, sections: Vec<i32>, sat_w: [f32; 4]) -> Self {
        PtTable { ranges, aspects, points, n_comp, sections, sat_w, buckets: HashMap::new(), slots: Slots::Built(HashMap::new()) }
    }

    pub fn insert(&mut self, bucket: usize, vals: Vec<f32>) {
        let slots = self.reduce(&vals);
        let Slots::Built(m) = &mut self.slots else { panic!("point table {bucket}: insert into a file table") };
        m.insert(bucket, slots);
        self.buckets.insert(bucket, vals);
    }

    fn bucket(&self, b: usize) -> Option<&[Slot; ROLES]> {
        match &self.slots {
            Slots::Built(m) => m.get(&b),
            Slots::Mapped(s, _) => s.get(b).filter(|r| r[0].point != UNBUILT),
        }
    }

    pub fn built(&self) -> usize {
        match &self.slots {
            Slots::Built(m) => m.len(),
            Slots::Mapped(_, n) => *n,
        }
    }

    pub fn built_slots(&self) -> Box<dyn Iterator<Item = (usize, &[Slot; ROLES])> + '_> {
        match &self.slots {
            Slots::Built(m) => Box::new(m.iter().map(|(&k, v)| (k, v))),
            Slots::Mapped(s, _) => Box::new(s.iter().enumerate().filter(|(_, r)| r[0].point != UNBUILT)),
        }
    }

    /// The table in the user:// file at `path`, reduced once per machine and mapped; None without a readable file of
    /// `version`. `cand`/`cand_sec`: the target's candidate points and their sections (PointTable.candidate_*).
    #[allow(clippy::too_many_arguments)]
    pub fn load(key: &str, path: &str, version: i64, aspects: Vec<f64>, n_comp: usize, cand: &[Vector3], cand_sec: &[i32],
            sat_w: [f32; 4]) -> Option<Self> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        h.write(key.as_bytes());
        h.write_u64(source_hash());
        h.write_i64(version);
        h.write(&std::fs::read(path).ok()?);
        h.write_usize(n_comp);
        aspects.iter().for_each(|a| h.write_u64(a.to_bits()));
        cand.iter().for_each(|c| [c.x, c.y, c.z].iter().for_each(|v| h.write_u32(v.to_bits())));
        cand_sec.iter().for_each(|&c| h.write_i32(c));
        sat_w.iter().for_each(|w| h.write_u32(w.to_bits()));
        let id = h.finish();
        if let (Some(m), Some(slots)) = (shm::find::<f64>("ptm", id), shm::find::<[Slot; ROLES]>("pts", id)) {
            let n = slots.iter().filter(|r| r[0].point != UNBUILT).count();
            return Self::from_meta(&m, aspects, n_comp, sat_w, Slots::Mapped(slots, n));
        }
        let (t, slots) = Self::read(path, version, aspects, n_comp, cand, cand_sec, sat_w)?;
        let mut m = vec![t.ranges.len() as f64, t.points.len() as f64];
        m.extend(&t.ranges);
        m.extend(t.points.iter().flat_map(|p| [p.x as f64, p.y as f64, p.z as f64]));
        m.extend(t.sections.iter().map(|&s| s as f64));
        shm::put("ptm", id, m);
        let n = slots.iter().filter(|r| r[0].point != UNBUILT).count();
        Some(PtTable { slots: Slots::Mapped(shm::put("pts", id, slots), n), ..t })
    }

    fn from_meta(m: &[f64], aspects: Vec<f64>, n_comp: usize, sat_w: [f32; 4], slots: Slots) -> Option<Self> {
        let (nr, np) = (*m.first()? as usize, *m.get(1)? as usize);
        let ranges = m.get(2..2 + nr)?.to_vec();
        let pts = m.get(2 + nr..2 + nr + 3 * np)?;
        let points = pts.chunks_exact(3).map(|c| Vector3::new(c[0] as f32, c[1] as f32, c[2] as f32)).collect();
        let sections = m.get(2 + nr + 3 * np..2 + nr + 4 * np)?.iter().map(|&s| s as i32).collect();
        Some(PtTable { ranges, aspects, points, n_comp, sections, sat_w, buckets: HashMap::new(), slots })
    }

    /// PointTable.load_from + _decode, each bucket reduced to its slots (UNBUILT where the file has none).
    #[allow(clippy::too_many_arguments)]
    fn read(path: &str, version: i64, aspects: Vec<f64>, n_comp: usize, cand: &[Vector3], cand_sec: &[i32], sat_w: [f32; 4])
            -> Option<(Self, Vec<[Slot; ROLES]>)> {
        let mut f = FileAccess::open_compressed_ex(path, ModeFlags::READ).compression_mode(CompressionMode::ZSTD).done()?;
        let d = f.get_var().try_to::<VarDictionary>().ok()?;
        if d.get("version").and_then(|v| v.try_to::<i64>().ok()) != Some(version) {
            return None;
        }
        let points: Vec<Vector3> = d.get("points")?.try_to::<PackedVector3Array>().ok()?.to_vec();
        let ranges: Vec<f64> = d.get("ranges")?.try_to::<PackedFloat32Array>().ok()?.as_slice().iter().map(|&r| r as f64).collect();
        let n_aspect = d.get("n_aspect")?.try_to::<i64>().ok()? as usize;
        if n_aspect != aspects.len() {
            godot_error!("point table {path}: {n_aspect} aspects in the file, {} expected", aspects.len());
            return None;
        }
        let sections = points.iter().map(|p| cand.iter().position(|c| c.distance_squared_to(*p) < 1e-4).map_or(-1, |i| cand_sec[i])).collect();
        let t = PtTable::new(ranges, aspects, points, n_comp, sections, sat_w);
        let stride = n_comp + 1;
        let dq = |q: u8| { let x = q as f64 / 255.0; (x * x) as f32 };
        let mut slots = vec![[Slot { point: UNBUILT, ..Slot::NONE }; ROLES]; t.ranges.len() * n_aspect];
        for (k, v) in d.get("enc")?.try_to::<VarDictionary>().ok()?.iter_shared() {
            let (b, e) = (k.try_to::<i64>().ok()? as usize, v.try_to::<PackedByteArray>().ok()?);
            let e = e.as_slice();
            let mut vals = vec![0.0f32; t.points.len() * stride];
            let mut o = 0;
            for p in 0..t.points.len() {
                vals[p * stride + n_comp] = dq(*e.get(o)?);
                let n = *e.get(o + 1)? as usize;
                o += 2;
                for _ in 0..n {
                    *vals.get_mut(p * stride + *e.get(o)? as usize)? = dq(*e.get(o + 1)?);
                    o += 2;
                }
            }
            *slots.get_mut(b)? = t.reduce(&vals);
        }
        Some((t, slots))
    }

    /// Each role's best point at full pools, priced under every mask.
    fn reduce(&self, vals: &[f32]) -> [Slot; ROLES] {
        let stride = self.n_comp + 1;
        let n = self.points.len().min(vals.len() / stride.max(1));
        let comps = |k: usize| &vals[k * stride..k * stride + self.n_comp];
        let full: Vec<f32> = (0..n).map(|k| comps(k).iter().map(|v| v.max(0.0)).sum()).collect();
        let sec = |k: usize| self.sections.get(k).copied().unwrap_or(-1);
        let best_of = |pick: &dyn Fn(usize) -> bool| (0..n).filter(|&k| pick(k)).max_by(|&a, &b| full[a].total_cmp(&full[b]));
        let sup: Vec<usize> = (0..n).filter(|&k| sec(k) == SEC_SUPER).collect();
        let mid = if sup.is_empty() { 0.0 } else {
            let (lo, hi) = sup.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(l, h), &k| (l.min(self.points[k].z), h.max(self.points[k].z)));
            0.5 * (lo + hi)
        };
        let a = best_of(&|k| sec(k) == SEC_SUPER);
        let b = a.and_then(|a| {
            let fore = self.points[a].z < mid;
            best_of(&|k| sec(k) == SEC_SUPER && (self.points[k].z < mid) != fore)
        });
        let picks = [a, b, best_of(&|k| sec(k) == 2), best_of(&|k| sec(k) == SEC_CITADEL), best_of(&|k| sec(k) == 3),
            best_of(&|k| sec(k) == 4)];
        let mut out = [Slot::NONE; ROLES];
        for (r, p) in picks.iter().enumerate() {
            let Some(k) = *p else { continue };
            let c = comps(k);
            let mut v = [0.0f32; MASKS];
            for (m, vm) in v.iter_mut().enumerate() {
                *vm = c.iter().enumerate().map(|(j, &x)| {
                    let x = x.max(0.0);
                    if j == 0 { return x; }
                    let (si, ci) = ((j - 1) / 4, (j - 1) % 4);
                    if si < SAT_SECTIONS.len() && m & (1 << si) != 0 { x * self.sat_w[ci] } else { x }
                }).sum();
            }
            out[r] = Slot { point: k as u32, v, landed: vals[k * stride + self.n_comp].max(0.0) };
        }
        out
    }

    /// (lower index, fraction to the next) of `x` in ascending `xs`, clamped: PointTable._frac.
    fn frac(xs: &[f64], x: f64) -> (usize, f64) {
        if xs.len() < 2 || x <= xs[0] {
            return (0, 0.0);
        }
        if x >= xs[xs.len() - 1] {
            return (xs.len() - 1, 0.0);
        }
        let i = xs.partition_point(|&e| e < x) - 1;
        (i, (x - xs[i]) / (xs[i + 1] - xs[i]))
    }

    /// The four weighted corner buckets, or None while any one with weight is not built.
    fn corners(&self, range_m: f64, aspect_deg: f64) -> Option<Vec<(usize, f64)>> {
        if self.ranges.is_empty() {
            return None;
        }
        let (ri, rf) = Self::frac(&self.ranges, range_m);
        let (ai, af) = Self::frac(&self.aspects, aspect_deg);
        let na = self.aspects.len();
        let mut out = Vec::with_capacity(4);
        for corner in 0..4 {
            let wt = (if corner & 1 != 0 { rf } else { 1.0 - rf }) * (if corner >> 1 != 0 { af } else { 1.0 - af });
            if wt <= 0.0 {
                continue;
            }
            let key = (ri + (corner & 1)).min(self.ranges.len() - 1) * na + (ai + (corner >> 1)).min(na - 1);
            self.bucket(key)?;
            out.push((key, wt));
        }
        Some(out)
    }

    /// The best role under saturation mask `sat` (bit i: SAT_SECTIONS[i] drained), each role's value and landed
    /// blended over the corners and its point taken from the heaviest; `fires`: target-local fire positions with
    /// whether each is burning (a point's nearest fire alight means no new fire there).
    #[allow(clippy::too_many_arguments)]
    pub fn best(&self, range_m: f64, aspect_deg: f64, sat: i64, damage: f64, raw_fire: f64, fire_k: f64,
            fires: &[(Vector3, bool)]) -> Option<Best> {
        self.best_room(range_m, aspect_deg, &mask_room(sat), damage, raw_fire, fire_k, fires)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn best_room(&self, range_m: f64, aspect_deg: f64, room: &[f32; 4], damage: f64, raw_fire: f64, fire_k: f64,
            fires: &[(Vector3, bool)]) -> Option<Best> {
        let roles = self.roles_room(range_m, aspect_deg, room, damage, raw_fire, fire_k, fires)?;
        let visited = roles.iter().flatten().count();
        let mut best: Option<Best> = None;
        for b in roles.into_iter().flatten() {
            if best.as_ref().is_none_or(|x| b.value > x.value) {
                best = Some(b);
            }
        }
        best.map(|mut b| {
            b.visited = visited;
            b
        })
    }

    /// Each role's blended value at its heaviest corner's point; None where a corner lacks the role.
    #[allow(clippy::too_many_arguments)]
    pub fn roles(&self, range_m: f64, aspect_deg: f64, sat: i64, damage: f64, raw_fire: f64, fire_k: f64,
            fires: &[(Vector3, bool)]) -> Option<[Option<Best>; ROLES]> {
        self.roles_room(range_m, aspect_deg, &mask_room(sat), damage, raw_fire, fire_k, fires)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn roles_room(&self, range_m: f64, aspect_deg: f64, room: &[f32; 4], damage: f64, raw_fire: f64, fire_k: f64,
            fires: &[(Vector3, bool)]) -> Option<[Option<Best>; ROLES]> {
        let cs = self.corners(range_m, aspect_deg)?;
        let heavy = cs.iter().max_by(|a, b| a.1.total_cmp(&b.1))?.0;
        let mut out: [Option<Best>; ROLES] = Default::default();
        for (r, slot) in out.iter_mut().enumerate() {
            let mut v = 0.0f64;
            let mut l = 0.0f64;
            let mut ok = true;
            for &(key, wt) in &cs {
                let s = &self.bucket(key)?[r];
                if s.point == NO_POINT {
                    ok = false;
                    break;
                }
                v += s.at_room(room) as f64 * wt;
                l += s.landed as f64 * wt;
            }
            let k = self.bucket(heavy)?[r].point;
            if !ok || k == NO_POINT {
                continue;
            }
            let p = self.points[k as usize];
            let chance = if fire_k <= 0.0 {
                0.0
            } else {
                let near = fires.iter().min_by(|a, b| {
                    a.0.distance_squared_to(p).partial_cmp(&b.0.distance_squared_to(p)).unwrap_or(std::cmp::Ordering::Equal)
                });
                if near.is_some_and(|f| f.1) { 0.0 } else { raw_fire }
            };
            let dmg = v * damage;
            *slot = Some(Best { point: k as usize, value: dmg + chance * fire_k * l, damage: dmg, landed: l, visited: 0 });
        }
        Some(out)
    }
}
