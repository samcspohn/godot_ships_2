use godot::prelude::*;
use std::collections::HashMap;
use std::sync::Arc;

use crate::projectile::ev_store::EvChunks;
use crate::projectile::manager::ev::{ev_levels, ev_lookup, guarantee_share};

/// HpParams defaults: light, pen, citadel repair.
const DEFAULT_REPAIR: [f32; 3] = [0.95, 0.5, 0.15];
/// Per range sample: descent and pen for each ammo, then half-dispersion h, v.
const CURVE_STRIDE: usize = 6;
/// HE lights this many fires before AP takes over while they burn.
const FIRES_BEFORE_AP: f32 = 2.0;
const GRID_RANGE_STEP_M: f32 = 500.0;
const GRID_ASPECT_STEP_DEG: f32 = 15.0;
const GRID_ASPECTS: usize = 13;

struct Ammo {
    overmatch: f32,
    is_he: bool,
    damage: f32,
    fire_buildup: f32,
    caliber: f32,
    auto_bounce: f32,
}

struct Shooter {
    step: f32,
    curve: Vec<f32>,
    rate: f32,
    /// DispersionParams.sigma of the battery, the EV chunks' fourth axis.
    sigma: f32,
    /// Citadel guarantee ellipse in half-dispersions (DispersionCalculator).
    ellipse: (f32, f32),
    /// guarantee_share of the battery.
    guar_share: f32,
    ammo: [Option<Ammo>; 2],
    /// Shells a salvo fires.
    salvo: f32,
}

struct Hull {
    /// Baked chunks by aspect bucket * n_descent + descent bucket.
    chunks: Arc<EvChunks>,
    max_hp: f32,
    max_buildup: f32,
    fire_dps: f32,
    /// Seconds a fire burns before damage control: BotGunnery.fire_burn_s.
    fire_burn_s: f32,
    fire_zones: f32,
    /// Repairable share of light, medium and heavy damage (HpParams).
    repair: [f32; 3],
    /// Shooters' lead error on this hull, 1-sigma metres along its track and across it, per LEAD_BAND_M band.
    lead: Vec<f32>,
    mass: f32,
    /// [weight, current pool] per HP section, the hull section first; HP as max_hp counts it.
    pools: Vec<f32>,
}

/// HPManager's damage rules the payouts leave out: size_mod and section/hull pool saturation.
#[derive(Clone, Copy)]
struct HpRules {
    size_ref: f32,
    size_small: f32,
    size_small_ratio: f32,
    section_share: f32,
    floor: f32,
    pen: f32,
}

impl HpRules {
    fn size_mod(&self, mass: f32, caliber: f32) -> f32 {
        if self.size_ref <= 0.0 {
            return 1.0;
        }
        let ratio = mass / (caliber * caliber).max(1.0) / self.size_ref;
        (self.size_small + (ratio - self.size_small_ratio) / (1.0 - self.size_small_ratio) * (1.0 - self.size_small)).min(1.0)
    }

    /// What a penetration of an `alpha` shell pays on the hull's pools as they stand, over what it pays on full ones.
    fn pen_scale(&self, pools: &[f32], alpha: f32) -> f32 {
        if pools.len() < 2 || alpha <= 0.0 || self.pen <= 0.0 {
            return 1.0;
        }
        let d = alpha * self.pen;
        let hull = pools[1];
        let (mut paid, mut weight) = (0.0, 0.0);
        for (i, c) in pools.chunks_exact(2).enumerate() {
            let absorbed = if i == 0 {
                hull.min(d)
            } else {
                c[1].min(d * self.section_share) + hull.min(d * (1.0 - self.section_share))
            };
            paid += c[0] * absorbed.max(alpha * self.floor);
            weight += c[0];
        }
        if weight > 0.0 { paid / weight / d } else { 1.0 }
    }
}

/// Spread of the guarantee's moved shell, in ellipse half-axes: uniform across, pow(u, 1.6) of a
/// half-ellipse up and down.
const GUAR_H_SD: f32 = 0.577;
const GUAR_V_SD: f32 = 0.40;

const LEAD_BAND_M: f32 = 5000.0;

/// Lead error on the hull at this range, 1-sigma metres (horizontal, vertical) at the aim: along-track error
/// lies across the line of fire as the hull turns broadside; what lies along the line of fire falls into the
/// vertical by the descent. A kernel's standard deviation is its half-width over sigma, so misses add as
/// hypot(half, sigma * lead).
fn lead_axes(desc_deg: f32, aspect_deg: f32, range: f32, lead: &[f32]) -> (f32, f32) {
    let bands = lead.len() / 2;
    if bands == 0 {
        return (0.0, 0.0);
    }
    let t = (range / LEAD_BAND_M - 0.5).clamp(0.0, (bands - 1) as f32);
    let i = (t.floor() as usize).min(bands.saturating_sub(2));
    let j = (i + 1).min(bands - 1);
    let f = t - i as f32;
    let al = lead[2 * i] + (lead[2 * j] - lead[2 * i]) * f;
    let ac = lead[2 * i + 1] + (lead[2 * j + 1] - lead[2 * i + 1]) * f;
    let (sa, ca) = aspect_deg.to_radians().sin_cos();
    ((al * sa).hypot(ac * ca), (al * ca).hypot(ac * sa) * desc_deg.to_radians().sin())
}

/// dps of one shooter on one hull by range and aspect, sampled off expected().
pub(crate) struct DpsGrid {
    rows: usize,
    dps: Vec<f32>,
}

impl DpsGrid {
    /// 0 beyond the shooter's range; `aspect_deg` in [0, 180], 0 bow-on.
    pub(crate) fn at(&self, range: f32, aspect_deg: f32) -> f32 {
        let r = (range / GRID_RANGE_STEP_M).round() as usize;
        if r >= self.rows {
            return 0.0;
        }
        let a = (aspect_deg.clamp(0.0, 180.0) / GRID_ASPECT_STEP_DEG).min((GRID_ASPECTS - 1) as f32);
        let (a0, f) = (a.floor() as usize, a.fract());
        let a1 = (a0 + 1).min(GRID_ASPECTS - 1);
        let row = &self.dps[r * GRID_ASPECTS..(r + 1) * GRID_ASPECTS];
        row[a0] + (row[a1] - row[a0]) * f
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Expected {
    pub ap_ev: f32,
    pub he_ev: f32,
    pub he_fire_ev: f32,
    pub ap_dps: f32,
    pub he_dps: f32,
    /// Shares of ap_dps / he_dps a repair party can win back.
    pub ap_heal: f32,
    pub he_heal: f32,
    /// Shares of ap_dps / he_dps that are citadel hits.
    pub ap_cit: f32,
    pub he_cit: f32,
    /// Fire's share of ap_dps when lighting fires first beats AP alone; else 0.
    pub ap_fire_dps: f32,
    /// Share of shells that land on the hull at the best aim.
    pub ap_landed: f32,
    pub he_landed: f32,
    /// AP alone, without lighting fires first.
    pub ap_pure_dps: f32,
}

impl Expected {
    pub(crate) fn dps(&self) -> f32 {
        self.ap_dps.max(self.he_dps)
    }

    fn lerp(&self, o: &Expected, f: f32) -> Expected {
        let l = |a: f32, b: f32| a + (b - a) * f;
        Expected { ap_ev: l(self.ap_ev, o.ap_ev), he_ev: l(self.he_ev, o.he_ev), he_fire_ev: l(self.he_fire_ev, o.he_fire_ev),
            ap_dps: l(self.ap_dps, o.ap_dps), he_dps: l(self.he_dps, o.he_dps), ap_heal: l(self.ap_heal, o.ap_heal),
            he_heal: l(self.he_heal, o.he_heal), ap_cit: l(self.ap_cit, o.ap_cit), he_cit: l(self.he_cit, o.he_cit),
            ap_fire_dps: l(self.ap_fire_dps, o.ap_fire_dps), ap_landed: l(self.ap_landed, o.ap_landed),
            he_landed: l(self.he_landed, o.he_landed), ap_pure_dps: l(self.ap_pure_dps, o.ap_pure_dps) }
    }
}

/// BotGunnery.expected() with every per-call input prepared once, for
/// callers that ask many times per tick.
#[derive(GodotClass)]
#[class(base = RefCounted, init)]
pub struct DamageModel {
    base: Base<RefCounted>,
    aspect_edges: Vec<f64>,
    descent_edges: Vec<f64>,
    bucket_stride: usize,
    shooters: HashMap<i64, Shooter>,
    hulls: HashMap<i64, Hull>,
    grids: HashMap<(i64, i64), DpsGrid>,
    rules: Option<HpRules>,
    /// One chunk image per hull table key, shared by every ship of that hull.
    tables: HashMap<String, Arc<EvChunks>>,
}

fn upper(edges: &[f64], x: f64) -> usize {
    edges.partition_point(|e| *e <= x).min(edges.len().saturating_sub(1))
}

/// Matches BotGunnery.ev_bucket_index: the summary lives on even descent buckets.
fn even(i: usize, n: usize) -> usize {
    (2 * ((i as f64 / 2.0).round() as usize)).min(2 * ((n.max(1) - 1) / 2))
}

impl DamageModel {
    pub(crate) fn grid(&self, shooter: i64, hull: i64) -> Option<&DpsGrid> {
        self.grids.get(&(shooter, hull))
    }

    /// Builds the pair's grid once; false when either side is unknown.
    pub(crate) fn ensure_grid(&mut self, shooter: i64, hull: i64) -> bool {
        if !self.grids.contains_key(&(shooter, hull)) {
            let (Some(s), Some(_)) = (self.shooters.get(&shooter), self.hulls.get(&hull)) else { return false };
            let top = s.step * (s.curve.len() / CURVE_STRIDE) as f32;
            let rows = (top / GRID_RANGE_STEP_M) as usize + 1;
            let mut dps = Vec::with_capacity(rows * GRID_ASPECTS);
            for r in 0..rows {
                for a in 0..GRID_ASPECTS {
                    let e = self.expected(shooter, hull, (r as f32 * GRID_RANGE_STEP_M).max(s.step), a as f32 * GRID_ASPECT_STEP_DEG);
                    dps.push(e.map_or(0.0, |e| e.dps()));
                }
            }
            self.grids.insert((shooter, hull), DpsGrid { rows, dps });
        }
        true
    }

    /// Between the two aspect buckets round `aspect_deg`, by their centres.
    pub(crate) fn expected(&self, shooter: i64, hull: i64, range: f32, aspect_deg: f32) -> Option<Expected> {
        let n = self.aspect_edges.len();
        if n == 0 {
            return None;
        }
        let top = n - 1;
        let centre = |i: usize| (if i == 0 { 0.0 } else { self.aspect_edges[i - 1] } + self.aspect_edges[i]) / 2.0;
        let x = aspect_deg as f64;
        let i = upper(&self.aspect_edges, x);
        let mut e0 = i.min(top);
        if x < centre(e0) && e0 >= 1 {
            e0 -= 1;
        }
        let e1 = (e0 + 1).min(top);
        let a = self.expected_at(shooter, hull, range, aspect_deg, e0)?;
        if e1 == e0 {
            return Some(a);
        }
        let (c0, c1) = (centre(e0), centre(e1));
        let f = ((x - c0) / (c1 - c0)).clamp(0.0, 1.0) as f32;
        match self.expected_at(shooter, hull, range, aspect_deg, e1) {
            Some(b) => Some(a.lerp(&b, f)),
            None => Some(a),
        }
    }

    fn expected_at(&self, shooter: i64, hull: i64, range: f32, aspect_deg: f32, ai: usize) -> Option<Expected> {
        let (s, h) = (self.shooters.get(&shooter)?, self.hulls.get(&hull)?);
        let n_asp = self.aspect_edges.len();
        let n_desc = self.descent_edges.len();
        if n_asp == 0 || n_desc == 0 || s.step <= 0.0 {
            return None;
        }
        let rows = s.curve.len() / CURVE_STRIDE;
        let t = range / s.step - 1.0;
        if rows == 0 || t > rows as f32 {
            return None;
        }
        let i0 = (t.floor().max(0.0) as usize).min(rows - 1);
        let i1 = (i0 + 1).min(rows - 1);
        let f = (t - i0 as f32).clamp(0.0, 1.0);
        let at = |k: usize| s.curve[i0 * CURVE_STRIDE + k] + (s.curve[i1 * CURVE_STRIDE + k] - s.curve[i0 * CURVE_STRIDE + k]) * f;
        let (hd_h, hd_v) = (at(4), at(5));
        let mut value = [0.0f32; 2];
        let mut heal = [h.repair[1]; 2];
        let mut cit = [0.0f32; 2];
        let mut landed_he = 0.0f32;
        let mut landed_ap = 0.0f32;
        for (k, ammo) in s.ammo.iter().enumerate() {
            let Some(a) = ammo else { continue };
            let (desc, pen) = (at(2 * k), at(2 * k + 1));
            if !desc.is_finite() || desc as f64 > self.descent_edges[n_desc - 1] {
                continue;
            }
            let di = even(upper(&self.descent_edges, desc as f64), n_desc);
            let Some(chunk) = h.chunks.get(ai * self.bucket_stride + di) else { continue };
            let (perp, los) = lead_axes(desc, aspect_deg, range, &h.lead);
            let (sp, sl) = (s.sigma * perp, s.sigma * los);
            let look = |dh: f32, dv: f32| -> Option<(f32, f32, (f32, f32))> {
                let bo = a.auto_bounce as f64;
                let (v, l) = ev_lookup(chunk, pen as f64, a.overmatch as f64, a.is_he, bo, dh, dv, s.sigma)?;
                Some((v, l, ev_levels(chunk, pen as f64, a.overmatch as f64, a.is_he, bo, dh, dv, s.sigma).unwrap_or((0.0, 0.0))))
            };
            let Some((mut v, mut l, (va_h, va_m))) = look(hd_h.hypot(sp), hd_v.hypot(sl)) else { continue };
            let (mut heavy_v, mut medium_v) = (v * va_h, v * va_m);
            // The guarantee's shell lands in a small ellipse round the aim, which the lead error carries off.
            let g = s.guar_share;
            if g > 0.0 {
                let gh = (hd_h * s.ellipse.0 * GUAR_H_SD * s.sigma).hypot(sp);
                let gv = (hd_v * s.ellipse.1 * GUAR_V_SD * s.sigma).hypot(sl);
                if let Some((gv_, gl, (gh_h, gh_m))) = look(gh, gv) {
                    heavy_v = (1.0 - g) * heavy_v + g * gv_ * gh_h;
                    medium_v = (1.0 - g) * medium_v + g * gv_ * gh_m;
                    v = (1.0 - g) * v + g * gv_;
                    l = (1.0 - g) * l + g * gl;
                }
            }
            let (size, pen_scale) = self.rules.map_or((1.0, 1.0), |r| {
                let size = r.size_mod(h.mass, a.caliber);
                (size, r.pen_scale(&h.pools, a.damage * size))
            });
            let paid = v - medium_v + medium_v * pen_scale;
            value[k] = paid * a.damage * size;
            if paid > 0.0 {
                let (heavy, medium) = (heavy_v / paid, medium_v * pen_scale / paid);
                let light = (1.0 - heavy - medium).max(0.0);
                heal[k] = light * h.repair[0] + medium * h.repair[1] + heavy * h.repair[2];
                cit[k] = heavy;
            }
            if k == 0 {
                landed_ap = l;
            } else {
                landed_he = l;
            }
        }
        let mut ap_ev = value[0];
        let ap_pure_dps = value[0] * s.rate;
        let fires_per_s = s.ammo[1].as_ref().map_or(0.0, |a| {
            let chance = if h.max_buildup > 0.0 { (a.fire_buildup / h.max_buildup).clamp(0.0, 1.0) } else { 0.0 };
            // A salvo's shells at one aim point build up one zone, which lights once: one fire a salvo at most.
            (chance * landed_he * s.salvo).min(1.0) * s.rate / s.salvo
        });
        let burning = fires_per_s * h.fire_burn_s;
        let capped = if burning > h.fire_zones { h.fire_zones / burning } else { 1.0 };
        let fire_value = h.fire_dps * h.fire_burn_s;
        let fire_ev = if s.rate > 0.0 { fires_per_s / s.rate * fire_value * capped } else { 0.0 };
        // HE until FIRES_BEFORE_AP are lit, then AP while they burn, then again.
        let mut ap_fire_dps = 0.0;
        let lit = FIRES_BEFORE_AP.min(h.fire_zones);
        if fires_per_s > 0.0 && lit > 0.0 && h.fire_burn_s > 0.0 {
            let t_light = lit / fires_per_s;
            let cycle = t_light + h.fire_burn_s;
            let fire = lit * fire_value / cycle;
            let mixed = (value[1] * s.rate * t_light + ap_ev * s.rate * h.fire_burn_s) / cycle + fire;
            if mixed > ap_ev * s.rate {
                ap_fire_dps = fire;
                ap_ev = mixed / s.rate;
            }
        }
        let he_ev = value[1] + fire_ev;
        let he_heal = if he_ev > 0.0 { (value[1] * heal[1] + fire_ev * h.repair[0]) / he_ev } else { heal[1] };
        Some(Expected { ap_ev, he_ev, he_fire_ev: fire_ev, ap_dps: ap_ev * s.rate, he_dps: he_ev * s.rate,
            ap_heal: heal[0], he_heal, ap_cit: cit[0], he_cit: if he_ev > 0.0 { value[1] * cit[1] / he_ev } else { 0.0 }, ap_fire_dps, ap_landed: landed_ap, he_landed: landed_he,
            ap_pure_dps })
    }
}

#[godot_api]
impl DamageModel {
    /// BotGunnery's aspect and descent bucket edges, in degrees.
    #[func]
    fn set_edges(&mut self, aspect: PackedFloat64Array, descent: PackedFloat64Array) {
        self.aspect_edges = aspect.to_vec();
        self.descent_edges = descent.to_vec();
        // BotGunnery.bucket_id is aspect * 64 + descent.
        self.bucket_stride = 64;
    }

    /// `curve`: per `step` metres from `step`, [desc0, pen0, desc1, pen1, half_h, half_v]
    /// (NaN for a missing ammo). `ammo`: [overmatch, is_he, damage, fire_buildup, caliber, auto_bounce] x 2,
    /// damage <= 0 where the slot is empty. `rate`: shells per second.
    #[func]
    fn set_shooter(&mut self, id: i64, step: f32, curve: PackedFloat32Array, rate: f32, sigma: f32, guarantee: f32,
        ellipse: Vector2, ammo: PackedFloat32Array, salvo: f32) {
        let a = ammo.as_slice();
        let slot = |k: usize| -> Option<Ammo> {
            let b = &a.get(6 * k..6 * k + 6)?;
            (b[2] > 0.0).then(|| Ammo { overmatch: b[0], is_he: b[1] != 0.0, damage: b[2], fire_buildup: b[3], caliber: b[4],
                auto_bounce: b[5] })
        };
        self.grids.retain(|k, _| k.0 != id);
        let guar_share = guarantee_share(guarantee as f64, (ellipse.x as f64, ellipse.y as f64), sigma as f64) as f32;
        self.shooters.insert(id, Shooter { step, curve: curve.to_vec(), rate, sigma, ellipse: (ellipse.x, ellipse.y), guar_share,
            ammo: [slot(0), slot(1)], salvo: salvo.max(1.0) });
    }

    /// HPManager's size_mod (DMG_MOD_*) and pool rules (SECTION_SHARE, the saturated floor and a penetration's
    /// share of alpha).
    #[func]
    fn set_hp_rules(&mut self, size_ref: f32, size_small: f32, size_small_ratio: f32, section_share: f32, floor: f32, pen: f32) {
        self.rules = Some(HpRules { size_ref, size_small, size_small_ratio, section_share, floor, pen });
        self.grids.clear();
    }

    /// [weight, current pool] per HP section of hull `id`, the hull section first, in max_hp's units.
    #[func]
    fn set_pools(&mut self, id: i64, pools: PackedFloat32Array) {
        if let Some(h) = self.hulls.get_mut(&id) {
            h.pools = pools.to_vec();
        }
    }

    /// `ev`: the hull table's "ev" dictionary, bucket id -> chunk. `key` names the table's content; empty for none.
    #[func]
    fn set_hull(&mut self, id: i64, ev: VarDictionary, max_hp: f32, max_buildup: f32, fire_dps: f32, fire_burn_s: f32, fire_zones: f32,
        lead: PackedFloat32Array, mass: f32, key: GString) {
        let key = key.to_string();
        let chunks = match self.tables.get(&key) {
            Some(c) => c.clone(),
            None => {
                let c = Arc::new(EvChunks::build(&ev));
                if !key.is_empty() {
                    self.tables.insert(key, c.clone());
                }
                c
            }
        };
        self.grids.retain(|k, _| k.1 != id);
        let repair = self.hulls.get(&id).map_or(DEFAULT_REPAIR, |h| h.repair);
        let pools = self.hulls.get(&id).map_or(Vec::new(), |h| h.pools.clone());
        self.hulls.insert(id, Hull { chunks, max_hp, max_buildup, fire_dps, fire_burn_s, fire_zones, repair, lead: lead.to_vec(), mass, pools });
    }

    /// Repairable shares of light, medium and heavy damage on hull `id` (HpParams).
    #[func]
    fn set_repair(&mut self, id: i64, light: f32, medium: f32, heavy: f32) {
        if let Some(h) = self.hulls.get_mut(&id) {
            h.repair = [light, medium, heavy];
        }
    }

    #[func]
    fn has_shooter(&self, id: i64) -> bool {
        self.shooters.contains_key(&id)
    }

    #[func]
    fn has_hull(&self, id: i64) -> bool {
        self.hulls.contains_key(&id)
    }

    /// Builds every pair's dps grid among `ids` (shooter != hull) now, so the
    /// first engagement does not stall a frame building them.
    #[func]
    fn warm_grids(&mut self, ids: PackedInt64Array) {
        for &a in ids.as_slice() {
            for &b in ids.as_slice() {
                if a != b {
                    self.ensure_grid(a, b);
                }
            }
        }
    }

    #[func]
    fn forget(&mut self, id: i64) {
        self.shooters.remove(&id);
        self.hulls.remove(&id);
        self.grids.retain(|k, _| k.0 != id && k.1 != id);
    }

    /// {ap_ev, he_ev, he_fire_ev, ap_dps, he_dps, ap_heal, he_heal, ap_cit, he_cit}, or empty when either side is unknown.
    #[func]
    fn get_expected(&self, shooter: i64, hull: i64, range: f32, aspect_deg: f32) -> VarDictionary {
        let mut d = VarDictionary::new();
        if let Some(e) = self.expected(shooter, hull, range, aspect_deg) {
            d.set("ap_ev", e.ap_ev);
            d.set("he_ev", e.he_ev);
            d.set("he_fire_ev", e.he_fire_ev);
            d.set("ap_dps", e.ap_dps);
            d.set("he_dps", e.he_dps);
            d.set("ap_heal", e.ap_heal);
            d.set("he_heal", e.he_heal);
            d.set("ap_cit", e.ap_cit);
            d.set("he_cit", e.he_cit);
            d.set("ap_fire_dps", e.ap_fire_dps);
            d.set("ap_landed", e.ap_landed);
            d.set("he_landed", e.he_landed);
            d.set("ap_pure_dps", e.ap_pure_dps);
        }
        d
    }
}
