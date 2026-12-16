use godot::prelude::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

use crate::nav::visibility::VisibilityGrid;
use crate::projectile::manager::point_store::{pool_room, PtTable, Store, ROLES};

use super::features::Features;
use super::field::{has, or_span, Layout, TeamField};
use super::hive::wrap;
use super::snapshot::{rot_y, ShipState};
use crate::nav::sail_table::NO_NEIGHBOUR;

/// An incomplete curve is re-read from its table at most this often, and only once the table has grown.
const CURVE_RETRY_S: f64 = 5.0;
/// A station is scored over the sail there plus this long held.
const DWELL_S: f32 = 120.0;
const LIVE_FLOOR: f32 = 0.05;
pub const SOFT_SECTOR_W: f32 = 0.25;
const PREFER_CAP: f32 = 2.0;
const SPACE_M: f32 = 2000.0;
const SPACE_W: f32 = 0.25;
/// Water route over straight-line metres the route search allows for.
const ROUTE_DETOUR: f32 = 1.5;
/// Targets after the best count this much each: a station with options outlasts one with a single target.
const OPTION_W: [f32; 3] = [0.5, 0.25, 0.125];
/// Enemies in gun range a station needs, fewer only when fewer are in view.
const MIN_IN_RANGE: usize = 2;
/// Berths searched on an island's side away from the enemy, each way.
const LEE_HALF: f32 = std::f32::consts::FRAC_PI_3;
/// Fallback water around a station that is also covered makes it defensible.
const DEF_R: f32 = 900.0;
const DEF_W: f32 = 0.25;
/// v4's window: every station lies within this of us.
pub const WINDOW_M: f32 = 8000.0;
pub const FIRE_CONE_HALF: f32 = 45.0 * std::f32::consts::PI / 180.0;
pub const MATE_SEP_M: f32 = 1000.0;
/// v4 Disengage: cells within this of the threat axis (toward or away) only.
pub const CONE_HALF: f32 = 35.0 * std::f32::consts::PI / 180.0;
/// v4 kite leg: straight away, swung in KITE_SWING steps up to KITE_SWING_MAX while the point is off the water.
const KITE_REACH_M: f32 = 3000.0;
const KITE_REACH_TURNS: f32 = 8.0;
const KITE_SWING: f32 = 15.0 * std::f32::consts::PI / 180.0;
const KITE_SWING_MAX: f32 = 150.0 * std::f32::consts::PI / 180.0;
/// Value gained for standing off from the nearest flank-mate's bearing round the anchor, full at SPREAD_FULL.
const SPREAD_W: f32 = 0.5;
const SPREAD_FULL: f32 = std::f32::consts::FRAC_PI_3;
/// Candidates scored in full (both moments, dark, defensibility) after a now-only pass over all.
const REFINE: usize = 24;
const KEEP_MARGIN: f32 = 0.1;
const MOVE_ON_M: f32 = 1500.0;
/// v4 FightStation move cost: per weighted metre from the last station, of its score (floored, HP share per minute);
/// route weights per metre seen and shot, hidden with a target in reach, hidden.
const MOVE_COST_PER_M: f32 = 0.1 / 1000.0;
const MOVE_COST_FLOOR: f32 = 0.002 * 60.0;
const ROUTE_W: [f32; 3] = [3.0, 0.2, 0.4];
/// Candidates exact-checked for a shot, best first, before the scan gives up on fighting from here.
const VERIFY: usize = 32;
const RING_BEARINGS: usize = 36;
/// Guns that reach a station from bearings spread wider than this crossfire it (v4's brawl limit).
const CROSSFIRE: f32 = std::f32::consts::FRAC_PI_3;
const UNCROSS_STEP_M: f32 = 300.0;
const UNCROSS_STEPS: usize = 80;
/// No contact yet: HP share per minute a station is worth for being hidden from the anchor, and for flanking it.
const OPEN_COVER_W: f32 = 0.05;
const OPEN_FLANK_W: f32 = 0.05;
/// Off our team's line to the anchor by this much is a full flank.
const OPEN_FLANK_RAD: f32 = std::f32::consts::FRAC_PI_4;
/// Curves are resampled on this range step, so a lookup is an index.
const LUT_M: f32 = 100.0;
/// An attack station needs, within this many seconds at full speed, water the rock hides from every enemy or a clear run
/// straight away from the guns on it.
const ESCAPE_S: f32 = 60.0;
const ESCAPE_FAN: [f32; 5] = [0.0, 0.35, -0.35, 0.7, -0.7];
/// Curve rebuilds per hive pass while the point-table worker is still filling tables.
pub const REBUILDS_PER_PASS: usize = 4;

/// A point table flattened at damage 1, no fire: per shot value by (range, aspect), LUT at no saturation.
pub struct Curve {
    ranges: Vec<f32>,
    aspects: Vec<f32>,
    v: Vec<f32>,
    /// Per node then role: [value at full pools, each saturable section's share], per shot; -inf value: no such role.
    rv: Vec<[f32; 5]>,
    /// Per (range, aspect) node: the best aim's damage per hit, share of alpha.
    hit: Vec<f32>,
    mean: Vec<f32>,
    /// Per LUT_M step: per aspect value, and the aspect mean.
    lut: Vec<f32>,
    lut_mean: Vec<f32>,
    /// >0 when `aspects` is uniform starting at 0; enables O(1) aspect lookup in `at()`.
    inv_aspect_step: f32,
    aspect_max: f32,
    done: bool,
    at: f64,
    buckets: usize,
}

impl Curve {
    fn build(t: &PtTable, now: f64) -> Curve {
        let (nr, na) = (t.ranges.len(), t.aspects.len());
        let mut v = vec![0.0; nr * na];
        let mut hit = vec![0.0; nr * na];
        let mut rv = vec![[0.0f32; 5]; nr * na * ROLES];
        // At a bucket's own node `best` blends that bucket alone: its best role's unsaturated value per shot.
        let mut has_row = vec![false; nr];
        for (key, slots) in t.built_slots() {
            if key < v.len() {
                has_row[key / na.max(1)] = true;
                let best = slots.iter().filter(|s| s.point != u32::MAX).max_by(|a, b| a.v[0].total_cmp(&b.v[0]));
                v[key] = best.map_or(0.0, |s| s.v[0].max(0.0));
                hit[key] = best.filter(|s| s.landed > 1e-3).map_or(0.0, |s| s.v[0].max(0.0) / s.landed);
                for (r, s) in slots.iter().enumerate() {
                    rv[key * ROLES + r] = if s.point == u32::MAX { [f32::NEG_INFINITY, 0.0, 0.0, 0.0, 0.0] } else {
                        [s.v[0].max(0.0), s.draw(0), s.draw(1), s.draw(2), s.draw(3)]
                    };
                }
            }
        }
        if has_row.iter().any(|&b| b) && has_row.iter().any(|&b| !b) {
            for ri in 0..nr {
                if has_row[ri] {
                    continue;
                }
                let Some(src) = (0..nr).filter(|&j| has_row[j]).min_by(|&a, &b| (t.ranges[a] - t.ranges[ri]).abs().total_cmp(&(t.ranges[b] - t.ranges[ri]).abs())) else { break };
                for ai in 0..na {
                    v[ri * na + ai] = v[src * na + ai];
                    hit[ri * na + ai] = hit[src * na + ai];
                    for r in 0..ROLES {
                        rv[(ri * na + ai) * ROLES + r] = rv[(src * na + ai) * ROLES + r];
                    }
                }
            }
        }
        let done = t.built() >= nr * na;
        let mean = (0..nr).map(|ri| v[ri * na..(ri + 1) * na].iter().sum::<f32>() / na.max(1) as f32).collect();
        let mut c = Curve { ranges: t.ranges.iter().map(|&r| r as f32).collect(), aspects: t.aspects.iter().map(|&a| a as f32).collect(),
            v, rv, hit, mean, lut: Vec::new(), lut_mean: Vec::new(), inv_aspect_step: 0.0, aspect_max: 0.0, done, at: now, buckets: t.built() };
        c.resample();
        c
    }

    /// Damage per hit (share of alpha) at `range`, `aspect` degrees off our bow.
    pub fn hit_at(&self, range: f32, aspect: f32) -> f32 {
        let (na, nr) = (self.aspects.len(), self.ranges.len());
        if self.hit.len() < na * nr || na == 0 {
            return 0.0;
        }
        let (ri, rf) = Self::frac(&self.ranges, range);
        let (ai, af) = Self::frac(&self.aspects, aspect);
        let node = |r: usize, a: usize| self.hit[r.min(nr - 1) * na + a.min(na - 1)];
        let row = |r: usize| node(r, ai) * (1.0 - af) + node(r, ai + 1) * af;
        row(ri) * (1.0 - rf) + row(ri + 1) * rf
    }

    fn resample(&mut self) {
        let n = (self.ranges.last().copied().unwrap_or(0.0) / LUT_M) as usize + 2;
        let na = self.aspects.len();
        self.lut = (0..n).flat_map(|i| (0..na).map(move |ai| (i as f32 * LUT_M, ai))).map(|(r, ai)| self.exact_at(r, ai)).collect();
        self.lut_mean = (0..n).map(|i| self.exact_mean(i as f32 * LUT_M)).collect();
        self.inv_aspect_step = 0.0;
        self.aspect_max = self.aspects.last().copied().unwrap_or(0.0);
        if na >= 2 && self.aspects[0].abs() < 1e-4 {
            let step = self.aspects[1] - self.aspects[0];
            if step > 1e-4 && self.aspects.iter().enumerate().all(|(i, &a)| (a - i as f32 * step).abs() < 1e-3) {
                self.inv_aspect_step = 1.0 / step;
            }
        }
    }

    fn exact_at(&self, range: f32, ai: usize) -> f32 {
        let (na, nr) = (self.aspects.len(), self.ranges.len());
        let (ri, rf) = Self::frac(&self.ranges, range);
        self.v[ri * na + ai] * (1.0 - rf) + self.v[(ri + 1).min(nr - 1) * na + ai] * rf
    }

    fn exact_mean(&self, range: f32) -> f32 {
        let (ri, rf) = Self::frac(&self.ranges, range);
        let n = self.mean.len();
        self.mean[ri] * (1.0 - rf) + self.mean[(ri + 1).min(n - 1)] * rf
    }

    #[inline]
    fn step(&self, range: f32) -> usize {
        let i = if range <= 0.0 { 0 } else { (range * (1.0 / LUT_M) + 0.5) as usize };
        i.min(self.lut_mean.len() - 1)
    }

    fn frac(xs: &[f32], x: f32) -> (usize, f32) {
        if xs.len() < 2 || x <= xs[0] {
            return (0, 0.0);
        }
        if x >= xs[xs.len() - 1] {
            return (xs.len() - 1, 0.0);
        }
        let i = xs.partition_point(|&e| e < x) - 1;
        (i, (x - xs[i]) / (xs[i + 1] - xs[i]))
    }

    #[inline]
    pub fn at(&self, range: f32, aspect: f32) -> f32 {
        let na = self.aspects.len();
        let row = &self.lut[self.step(range) * na..][..na];
        if self.inv_aspect_step > 0.0 {
            if aspect <= 0.0 {
                return row[0];
            }
            if aspect >= self.aspect_max {
                return row[na - 1];
            }
            let f = aspect * self.inv_aspect_step;
            let ai = (f as usize).min(na - 2);
            let af = f - ai as f32;
            return row[ai] * (1.0 - af) + row[ai + 1] * af;
        }
        let (ai, af) = Self::frac(&self.aspects, aspect);
        row[ai] * (1.0 - af) + row[(ai + 1).min(na - 1)] * af
    }

    /// The best role's value per shot when section i has `room[i]` per shot left (payout units), and that role's
    /// draw on each section per shot.
    pub fn at_room(&self, range: f32, aspect: f32, room: &[f32; 4]) -> (f32, [f32; 4]) {
        let (na, nr) = (self.aspects.len(), self.ranges.len());
        if self.rv.len() < na * nr * ROLES || na == 0 {
            return (self.at(range, aspect), [0.0; 4]);
        }
        let (ri, rf) = Self::frac(&self.ranges, range);
        let (ai, af) = Self::frac(&self.aspects, aspect);
        let corners = [(ri, ai, (1.0 - rf) * (1.0 - af)), (ri + 1, ai, rf * (1.0 - af)), (ri, ai + 1, (1.0 - rf) * af), (ri + 1, ai + 1, rf * af)];
        let mut best = (0.0f32, [0.0f32; 4]);
        for r in 0..ROLES {
            let mut x = [0.0f32; 5];
            let mut ok = true;
            for &(cr, ca, w) in corners.iter().filter(|c| c.2 > 0.0) {
                let n = self.rv[(cr.min(nr - 1) * na + ca.min(na - 1)) * ROLES + r];
                if !n[0].is_finite() {
                    ok = false;
                    break;
                }
                for j in 0..5 {
                    x[j] += n[j] * w;
                }
            }
            if !ok {
                continue;
            }
            let draw: [f32; 4] = std::array::from_fn(|i| x[1 + i].min(room[i]).max(0.0));
            let v = x[0] - (0..4).map(|i| x[1 + i] - draw[i]).sum::<f32>();
            if v > best.0 {
                best = (v, draw);
            }
        }
        best
    }

    /// Averaged over aspect: the shooter does not know how we will lie.
    pub fn mean_at(&self, range: f32) -> f32 {
        self.lut_mean[self.step(range)]
    }
}

/// Curves by table key: pairs sharing a table share one curve.
#[derive(Default)]
pub struct Curves {
    map: HashMap<String, Curve>,
}

impl Curves {
    /// True when it rebuilt a curve already built: only those count against a budget.
    pub(crate) fn refresh(&mut self, store: &Store, key: &str, now: f64) -> bool {
        if self.map.get(key).is_some_and(|c| c.done || now - c.at < CURVE_RETRY_S) {
            return false;
        }
        let Some(t) = store.read().ok().and_then(|s| s.get(key).cloned()) else { return false };
        let Ok(t) = t.read() else { return false };
        if t.ranges.is_empty() || t.aspects.is_empty() {
            return false;
        }
        let all = t.ranges.len() * t.aspects.len();
        let first = match self.map.get_mut(key) {
            Some(c) if t.built() < all && t.built() < c.buckets + (all / 10).max(1) => {
                c.at = now;
                return false;
            }
            c => c.is_none(),
        };
        self.map.insert(key.to_string(), Curve::build(&t, now));
        // First builds are not budgeted: the opening's presumed threats need every curve before any shot.
        !first
    }

    pub fn get(&self, key: &str) -> Option<&Curve> {
        self.map.get(key)
    }

    /// Every key's curve built from a full table.
    pub fn done(&self, keys: &[Option<String>; 2]) -> bool {
        keys.iter().flatten().all(|k| self.map.get(k).is_some_and(|c| c.done))
    }
}

/// Damage per minute from a shooter's AP/HE curves (the better shell at each range) plus its secondaries in their reach.
#[derive(Clone, Copy)]
pub struct Fire<'a> {
    curves: [Option<&'a Curve>; 2],
    gun: &'a ShipState,
    /// Whose pose sets the aspect: the target, or the shooter itself for fire on us.
    pub ship: &'a ShipState,
    per_min: f32,
    /// Calibration books mains only.
    pub sec_on: bool,
}

impl<'a> Fire<'a> {
    #[inline]
    pub fn new(curves: [Option<&'a Curve>; 2], gun: &'a ShipState, ship: &'a ShipState) -> Self {
        let per_min = if gun.reload <= 0.0 { 0.0 } else { gun.barrels * 60.0 / gun.reload };
        Fire { curves, gun, ship, per_min, sec_on: true }
    }

    /// Only `ammo`'s curve (0 AP, 1 HE) when it has one; None keeps the worse of the two.
    #[inline]
    pub fn read(self, ammo: Option<usize>) -> Self {
        match ammo.filter(|&a| self.curves[a].is_some()) {
            Some(a) => {
                let mut c = self.curves;
                c[1 - a] = None;
                Fire { curves: c, ..self }
            }
            None => self,
        }
    }

    #[inline]
    pub fn mains(self) -> Self {
        Fire { sec_on: false, ..self }
    }

    #[inline]
    pub fn gun_range(&self) -> f32 {
        self.gun.gun_range
    }

    #[inline]
    pub fn sec_at(&self, d: f32) -> f32 {
        if self.sec_on && d <= self.gun.sec_range { self.gun.sec_dpm } else { 0.0 }
    }

    #[inline]
    pub fn mean_at(&self, d: f32) -> f32 {
        let v = match self.curves {
            [Some(c0), Some(c1)] => (c0.mean_at(d) * self.gun.damage[0]).max(c1.mean_at(d) * self.gun.damage[1]),
            [Some(c0), None] => c0.mean_at(d) * self.gun.damage[0],
            [None, Some(c1)] => c1.mean_at(d) * self.gun.damage[1],
            [None, None] => 0.0,
        };
        v * self.per_min + self.sec_at(d)
    }

    #[inline]
    pub fn at(&self, d: f32, aspect: f32) -> f32 {
        let v = match self.curves {
            [Some(c0), Some(c1)] => (c0.at(d, aspect) * self.gun.damage[0]).max(c1.at(d, aspect) * self.gun.damage[1]),
            [Some(c0), None] => c0.at(d, aspect) * self.gun.damage[0],
            [None, Some(c1)] => c1.at(d, aspect) * self.gun.damage[1],
            [None, None] => 0.0,
        };
        v * self.per_min + self.sec_at(d)
    }

    /// One main salvo of `shells` against `pools` (section HP left, SAT_SECTIONS order): its damage, and the HP it
    /// takes from each section's pool.
    pub fn salvo(&self, d: f32, aspect: f32, pools: &[f32; 4], shells: f32) -> (f32, [f32; 4]) {
        let mut best = (0.0f32, [0.0f32; 4]);
        for a in 0..2 {
            let (Some(c), dmg) = (self.curves[a], self.gun.damage[a]) else { continue };
            if dmg <= 0.0 || shells <= 0.0 {
                continue;
            }
            let (v, draw) = c.at_room(d, aspect, &pool_room(pools, shells, dmg));
            if v * dmg * shells > best.0 {
                best = (v * dmg * shells, draw.map(|x| x * dmg * shells));
            }
        }
        best
    }
}

#[derive(Clone, Copy)]
pub struct Threat<'a> {
    pub at: Vector2,
    pub range: f32,
    pub row: Option<&'a [AtomicU64]>,
    pub fire: Fire<'a>,
    /// Both shells, when `fire` is narrowed to the one it has been reading: what it switches to once we turn.
    pub free: Option<Fire<'a>>,
    /// Share of its fire we draw, from where we are now.
    pub aim: f32,
    /// No station inside this; 0 for none.
    pub ring: f32,
    pub spread: f32,
    pub certainty: f32,
    pub seen: bool,
    pub presumed: bool,
    /// Harm price share: 1, or v4's presumed-mode certainty weight.
    pub weight: f32,
    /// v4 _front: its range to our nearest lit ally (INF none), and our HP over that ally's when we are the tankier (else 0).
    pub front: f32,
    pub front_hp: f32,
    /// v4 _aggro: 1 while it shoots us, else one over our lit ships its guns reach, us included.
    pub aggro: f32,
    /// Not on us: its farm value on the ally it would keep shooting; we draw its fire full where our mean_at beats it.
    pub focus: Option<f32>,
}

/// v4 FARM_HP_S as a per-minute cap: a target is worth at most its HP over 30 s.
pub const FARM_CAP_PER_MIN: f32 = 2.0;

/// v4 farm_value of a target on its mean curve.
pub fn farm(fire: &Fire, d: f32, hp: f32) -> f32 {
    fire.mean_at(d).min(hp * FARM_CAP_PER_MIN)
}


pub struct Target<'a> {
    pub ship: &'a ShipState,
    pub at: Vector2,
    pub fire: Fire<'a>,
}

impl Target<'_> {
    pub fn value_at(&self, p: Vector2) -> f32 {
        value_from(&self.fire, self.at, p)
    }
}

/// Per minute from `p` on the ship at `at`: at its aspect from there when seen, else its aspect mean.
fn value_from(fire: &Fire, at: Vector2, p: Vector2) -> f32 {
    let d = p.distance_to(at);
    if !fire.ship.seen {
        return fire.mean_at(d);
    }
    let rel = rot_y(Vector3::new(p.x - at.x, 0.0, p.y - at.y), -fire.ship.rot);
    fire.at(d, rel.x.abs().atan2(-rel.z).to_degrees())
}

/// Per minute in cell k: every threat whose shells land there, while some enemy sees the cell; `aimed` weighs each by its aim on us.
pub fn exposure_at(threats: &[Threat], seen: bool, k: usize, p: Vector2) -> f32 {
    exposure_w(threats, seen, k, p, false)
}

pub fn exposure_w(threats: &[Threat], seen: bool, k: usize, p: Vector2, aimed: bool) -> f32 {
    if !seen {
        return 0.0;
    }
    threats.iter().filter_map(|t| {
        let d = t.at.distance_to(p);
        let hit = d <= t.range && t.row.is_none_or(|r| r[k / 64].load(Relaxed) >> (k % 64) & 1 != 0);
        hit.then(|| t.fire.mean_at(d) * t.weight * if aimed { t.aim } else { 1.0 })
    }).sum()
}

const HARM_FOCUS: f32 = 0.25;
const HARM_CROSSFIRE: f32 = 1.0;
const CROSSFIRE_FREE: f32 = std::f32::consts::FRAC_PI_3;
const CROSSFIRE_FULL: f32 = std::f32::consts::PI;
const CROSSFIRE_MIN_SHARE: f32 = 0.1;

/// v4 fight_search exposure_by, per minute in cell k while seen: each threat whose shells land there in full where we
/// would be its nearest target (less what a tankier lit ally there would take), else at its aggro; grown by HARM_FOCUS
/// per shooter past the first and by HARM_CROSSFIRE as their arc widens past CROSSFIRE_FREE.
pub fn harm_at(threats: &[Threat], seen: bool, k: usize, p: Vector2) -> f32 {
    harm_by(threats, seen, k, p, None)
}

fn threat_h(t: &Threat, d: f32) -> (f32, f32) {
    let dps = t.fire.mean_at(d) * t.weight;
    if dps <= 0.0 {
        return (0.0, 0.0);
    }
    let h = if let Some(v) = t.focus {
        if t.fire.mean_at(d) > v { dps } else { t.aggro * dps }
    } else if d < t.front {
        let spared = if t.front.is_finite() { t.fire.mean_at(t.front) * t.weight * t.front_hp } else { 0.0 };
        (dps - spared).max(0.0)
    } else {
        t.aggro * dps
    };
    (dps, h)
}

/// harm_at sailing `heading`: each shooter's fire at the angle we show it, not averaged over every angle.
pub fn harm_by(threats: &[Threat], seen: bool, k: usize, p: Vector2, heading: Option<f32>) -> f32 {
    if !seen {
        return 0.0;
    }
    let (mut harm, mut shooters) = (0.0f32, 0.0f32);
    let mut b_buf = [(0.0f32, 0.0f32); 32];
    let mut nb = 0usize;
    let mut top = 0.0f32;
    let w_idx = k / 64;
    let w_bit = k % 64;
    for t in threats {
        let d2 = t.at.distance_squared_to(p);
        if d2 > t.range * t.range || !t.row.is_none_or(|r| r[w_idx].load(Relaxed) >> w_bit & 1 != 0) {
            continue;
        }
        let d = d2.sqrt();
        let (dps, h) = threat_h(t, d);
        if dps <= 0.0 {
            continue;
        }
        let need_brg = heading.is_some() || h > 0.0;
        let brg = if need_brg { (t.at.x - p.x).atan2(t.at.y - p.y) } else { 0.0 };
        let shown = heading.map_or(1.0, |hd| t.fire.at(d, wrap(brg - hd).abs().to_degrees()) * t.weight / dps);
        harm += shown * h;
        shooters += h / dps;
        if h > 0.0 {
            if h > top {
                top = h;
            }
            if nb < b_buf.len() {
                b_buf[nb] = (brg, h);
                nb += 1;
            }
        }
    }
    if nb == 0 {
        return 0.0;
    }
    let mut arc_buf = [0.0f32; 32];
    let mut na = 0usize;
    let thresh = top * CROSSFIRE_MIN_SHARE;
    for &(brg, h) in &b_buf[..nb] {
        if h >= thresh {
            arc_buf[na] = brg;
            na += 1;
        }
    }
    let spread = ((arc_of(&mut arc_buf[..na]) - CROSSFIRE_FREE) / (CROSSFIRE_FULL - CROSSFIRE_FREE)).clamp(0.0, 1.0);
    harm * (1.0 + HARM_FOCUS * (shooters - 1.0).max(0.0)) * (1.0 + HARM_CROSSFIRE * spread)
}

pub struct Req {
    pub anchor: Vector2,
    /// The hive's target: a station must have it in gun range with a shot.
    pub target: Option<i64>,
    pub lo: f32,
    pub hi: f32,
    pub keep: Option<Vector2>,
    /// Arrived or blocked: the next station lies at least MOVE_ON_M from here.
    pub avoid: Option<Vector2>,
    /// Score only this station, no search.
    pub only: Option<Vector2>,
    /// Cover first: a station may carry at most this exposure (HP share per minute), at its worse moment.
    pub cover: Option<f32>,
    /// Disengage: least exposure within reach of `anchor` (us), no offence.
    pub escape: bool,
    /// Disengage cones: (bearing from us, transit multiplier); a cell must lie within CONE_HALF of one. Empty: no limit.
    pub cones: Vec<(f32, f32)>,
    /// v4 island cover instead of a fighting station.
    pub hide: Option<super::cover::CoverArgs>,
    /// Engaging under fire: a station only within FIRE_CONE_HALF of one of these bearings from us. Empty: no limit.
    pub fire_cones: Vec<f32>,
    /// v4 anchor: the last station (else us) and its net; cells pay the move cost from it.
    pub moved_from: Option<(Vector2, f32)>,
    /// Held-station re-check after the anchor moved: any foe in range will do, no band.
    pub loose: bool,
    /// Where this bot views the target; the anchor may be its flank's centre.
    pub aim: Option<Vector2>,
}

/// A believed enemy position at one moment.
pub struct Pos {
    pub at: Vector2,
    pub cell: usize,
    /// Our gun-matrix column at its cell; None while unbuilt.
    pub col: Option<Arc<[u64]>>,
}

pub struct Foe<'a> {
    pub fire: Fire<'a>,
    pub hp: f32,
    pub k_out: f32,
    pub primary: bool,
    /// Allies' fire on it (HP share per minute) that waits on us lighting it: 0 when another ally lights it.
    pub spot: f32,
    /// Range band a station holds to it: the trade's, or a spotter's spot band.
    pub band: (f32, f32),
    /// The spotter's spot target: every station must be in its band with line of sight to it.
    pub must: bool,
    pub chase: bool,
    /// Now, and FORECAST_S ahead.
    pub at: [Pos; 2],
}

const DIAL_CARD: u32 = 70;
const DIAL_DIAG: u32 = 99;
const DIAL_BUCKETS: usize = 128;
const DIR_HDG: [f32; 8] = [
    std::f32::consts::FRAC_PI_2,
    -std::f32::consts::FRAC_PI_2,
    0.0,
    std::f32::consts::PI,
    std::f32::consts::FRAC_PI_4,
    3.0 * std::f32::consts::FRAC_PI_4,
    -std::f32::consts::FRAC_PI_4,
    -3.0 * std::f32::consts::FRAC_PI_4,
];

pub struct RouteTree {
    dist: Vec<f32>,
    parent: Vec<u32>,
    dir: Vec<u8>,
}

fn dial_tree(lay: &Layout, vis: &VisibilityGrid, from: Vector2, clearance: f32, max_m: f32) -> RouteTree {
    let n = vis.centres.len();
    let mut dist = vec![f32::INFINITY; n];
    let mut parent = vec![NO_NEIGHBOUR; n];
    let mut dir = vec![0u8; n];
    let Some(start) = vis.cell_of(from) else {
        return RouteTree { dist, parent, dir };
    };
    let max_u = ((max_m / vis.cell) * DIAL_CARD as f32).floor().max(0.0) as u32;
    let mut dist_u = vec![u32::MAX; n];
    let mut buckets: [Vec<u32>; DIAL_BUCKETS] = std::array::from_fn(|_| Vec::new());
    dist_u[start] = 0;
    dist[start] = 0.0;
    buckets[0].push(start as u32);
    let mut queued = 1usize;
    let mut cur_d = 0u32;
    let adj = &lay.adj;
    let sdf_c = &vis.sdf_c;
    let cell = vis.cell;
    let diag_m = cell * std::f32::consts::SQRT_2;
    while queued > 0 && cur_d <= max_u {
        let b = (cur_d as usize) & (DIAL_BUCKETS - 1);
        while let Some(ku) = buckets[b].pop() {
            queued -= 1;
            let k = ku as usize;
            if cur_d > dist_u[k] {
                continue;
            }
            let dk = dist[k];
            for (slot, &nu) in adj[k].iter().enumerate() {
                if nu == NO_NEIGHBOUR {
                    continue;
                }
                let m = nu as usize;
                if sdf_c[m] < clearance {
                    continue;
                }
                let nd_u = cur_d + if slot < 4 { DIAL_CARD } else { DIAL_DIAG };
                if nd_u < dist_u[m] && nd_u <= max_u {
                    let nd = dk + if slot < 4 { cell } else { diag_m };
                    if nd <= max_m {
                        dist_u[m] = nd_u;
                        dist[m] = nd;
                        parent[m] = ku;
                        dir[m] = slot as u8;
                        buckets[(nd_u as usize) & (DIAL_BUCKETS - 1)].push(nu);
                        queued += 1;
                    }
                }
            }
        }
        cur_d += 1;
    }
    RouteTree { dist, parent, dir }
}

fn dial_dist(lay: &Layout, vis: &VisibilityGrid, from: Vector2, clearance: f32, max_m: f32) -> Vec<f32> {
    let n = vis.centres.len();
    let mut dist = vec![f32::INFINITY; n];
    let Some(start) = vis.cell_of(from) else {
        return dist;
    };
    let max_u = ((max_m / vis.cell) * DIAL_CARD as f32).floor().max(0.0) as u32;
    let mut dist_u = vec![u32::MAX; n];
    let mut buckets: [Vec<u32>; DIAL_BUCKETS] = std::array::from_fn(|_| Vec::new());
    dist_u[start] = 0;
    dist[start] = 0.0;
    buckets[0].push(start as u32);
    let mut queued = 1usize;
    let mut cur_d = 0u32;
    let adj = &lay.adj;
    let sdf_c = &vis.sdf_c;
    let cell = vis.cell;
    let diag_m = cell * std::f32::consts::SQRT_2;
    while queued > 0 && cur_d <= max_u {
        let b = (cur_d as usize) & (DIAL_BUCKETS - 1);
        while let Some(ku) = buckets[b].pop() {
            queued -= 1;
            let k = ku as usize;
            if cur_d > dist_u[k] {
                continue;
            }
            let dk = dist[k];
            for (slot, &nu) in adj[k].iter().enumerate() {
                if nu == NO_NEIGHBOUR {
                    continue;
                }
                let m = nu as usize;
                if sdf_c[m] < clearance {
                    continue;
                }
                let nd_u = cur_d + if slot < 4 { DIAL_CARD } else { DIAL_DIAG };
                if nd_u < dist_u[m] && nd_u <= max_u {
                    let nd = dk + if slot < 4 { cell } else { diag_m };
                    if nd <= max_m {
                        dist_u[m] = nd_u;
                        dist[m] = nd;
                        buckets[(nd_u as usize) & (DIAL_BUCKETS - 1)].push(nu);
                        queued += 1;
                    }
                }
            }
        }
        cur_d += 1;
    }
    dist
}

pub struct Scan<'a> {
    pub lay: &'a Layout,
    pub vis: &'a VisibilityGrid,
    pub feats: &'a Features,
    pub foes: Vec<Foe<'a>>,
    /// Now, and ahead.
    pub threats: [Vec<Threat<'a>>; 2],
    /// [moment][firing, dark]: cells some enemy sees us in, built lazily on first full-scan read.
    pub seen: [[std::cell::OnceCell<Vec<u64>>; 2]; 2],
    /// True on single-cell `req.only` probes: checks sources directly instead of building full-map seen bitsets.
    pub single_cell: bool,
    /// Team field: some enemy's shells land here.
    pub shot: &'a [u64],
    pub field: &'a TeamField,
    pub island: Option<&'a super::edge::IslandMesh>,
    pub arc: Option<super::edge::Flight>,
    /// Hull-deep water at a point, finer than the cells.
    pub nav_ok: &'a dyn Fn(Vector2) -> bool,
    /// Metres to land.
    pub land: &'a dyn Fn(Vector2) -> f32,
    /// Presumed and lost enemies and the flank centre, with our gun-matrix column there: cover's targets before any contact.
    pub aims: Vec<(Vector2, Arc<[u64]>)>,
    pub route: std::cell::OnceCell<Vec<f32>>,
    pub moved: std::cell::OnceCell<Vec<f32>>,
    pub window: std::cell::OnceCell<f32>,
    /// Shared shortest-path tree for `path_x`; `transit_acc[dark]` lazily memoizes accumulated harm along parent chains.
    pub route_tree: std::cell::OnceCell<RouteTree>,
    pub transit_acc: [std::cell::RefCell<Vec<f32>>; 2],
    /// 1 where the cell can reach rock-hidden water within the escape run.
    pub shadow: std::cell::OnceCell<Vec<u8>>,
    pub no_escape: std::cell::Cell<bool>,
    pub escape: bool,
    /// Defense: dark water with no escape route pays cover::DARK_BACKED_M.
    pub dark_backed: bool,
    /// Why a fighting scan found nothing, for telemetry.
    pub why: std::cell::RefCell<Vec<&'static str>>,
    pub my: Vector2,
    pub speed: f32,
    pub conceal: f32,
    pub clearance: f32,
    pub length: f32,
    /// Defense cover: coast stations finished by a ram win by this many route metres; 0 offers none.
    pub brake: f32,
    pub turn_radius: f32,
    pub risk: f32,
    pub reach: f32,
    pub my_hp: f32,
    pub k_in: f32,
    /// May hold fire to spot unseen: destroyers, and cruisers that hide well inside their gun range.
    pub dark_ok: bool,
    /// v4 gunboat reach_needs_los: its gun stations see what they shoot, so they spot it too.
    pub needs_los: bool,
    /// Where the rest of our team is.
    pub allies: Option<Vector2>,
    /// Flank-mates' stations.
    pub mates: Vec<Vector2>,
    /// Every ally's engage station.
    pub taken: Vec<Vector2>,
    /// Own spawn and the unit vector toward the enemy's: no station past the nearest enemy that reaches it.
    pub front: Option<(Vector2, Vector2)>,
    /// The bot's strip of the battle line: no station, cover or kite leg outside it.
    pub column: Option<super::line::Column>,
    /// Soft sectors: the bot's own sector, its stations' score docked SOFT_SECTOR_W of itself per half-width off the midline.
    pub prefer: Option<super::line::Column>,
}

#[derive(Clone, Copy, Debug)]
pub struct Found {
    pub station: Vector2,
    pub shot: bool,
    pub value: f32,
    pub exposure: f32,
    /// Worse of now and ahead, HP share per minute, before transit.
    pub net: f32,
    pub dark: bool,
    /// Nothing passed net >= 0: the best of the rest.
    pub negative: bool,
    pub candidates: usize,
    /// The kite leg: sailed straight away, recomputed every tick.
    pub kite: bool,
    pub deep: bool,
    /// Cover: targets in reach from the station.
    pub targets: u32,
    /// Cover hold: the soft test the station fails (seen ahead, no target); it is kept, not dropped.
    pub soft: Option<&'static str>,
    /// Cover: water-route metres from us.
    pub route: f32,
    /// Nothing scanned passed: we hold where we are, shooting or spotting from it, or march into our column.
    pub sit: bool,
}

#[derive(Clone, Copy, Debug)]
struct Eval {
    value: f32,
    spot: f32,
    exposure: f32,
    net: f32,
    dark: bool,
    /// The cell scored: the one asked for, or where it walked to out of crossfire.
    at: usize,
    walked: bool,
}

#[derive(Clone, Copy)]
struct Cand {
    k: usize,
    p: Vector2,
    e: Eval,
    score: f32,
    transit_s: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct DiagCell {
    pub p: Vector2,
    pub range: f32,
    pub value: f32,
    pub exposure: f32,
    pub transit_s: f32,
    pub score: f32,
}

/// SHIPS_BOT5_SCAN_TRACE: what the scan looked at, its pick, and the best zero-exposure station against it.
#[derive(Default, Debug)]
pub struct Diag {
    /// Candidates from berths, gaps, lattice.
    pub kinds: [usize; 3],
    pub evaluated: usize,
    pub passing: usize,
    pub hidden: usize,
    pub shielded: usize,
    pub us: u64,
    pub pick: Option<(DiagCell, bool)>,
    pub cover: Option<(DiagCell, &'static str)>,
}

impl Scan<'_> {
    pub(super) fn seen_bits(&self, m: usize, dark: bool) -> &[u64] {
        self.seen[m][dark as usize].get_or_init(|| {
            let r = if dark { self.conceal * super::snapshot::SPOT_SAFE } else { self.conceal.max(self.reach) };
            self.field.seen_by(self.lay, self.vis, r, |s| m != 0 || !s.ahead)
        })
    }

    #[inline]
    pub(super) fn is_seen(&self, m: usize, dark: bool, k: usize) -> bool {
        if let Some(bits) = self.seen[m][dark as usize].get() {
            return has(bits, k);
        }
        if self.single_cell {
            let r = if dark { self.conceal * super::snapshot::SPOT_SAFE } else { self.conceal.max(self.reach) };
            let r2 = r * r;
            let p = self.vis.centres[k];
            return self.field.sources.iter().filter(|s| m != 0 || !s.ahead).any(|s| {
                let d2 = s.at.distance_squared_to(p);
                let force = if s.force > 0.0 { s.force + super::snapshot::SENSOR_MARGIN_M } else { 0.0 };
                (force > 0.0 && d2 <= force * force) || (d2 <= r2 && self.vis.visible_idx(s.cell, k))
            });
        }
        has(self.seen_bits(m, dark), k)
    }

    /// Gun value over our targets at moment m (best full, the rest as options), the spot value, and the gate counts.
    fn offence(&self, k: usize, p: Vector2, m: usize, req: &Req, dark: bool) -> (f32, f32, usize, usize, bool) {
        let (mut primary, mut rest, mut spot, mut n_range, mut n_band) = (None, [0.0f32; 4], 0.0, 0, 0);
        for f in &self.foes {
            let pos = &f.at[m];
            let d = p.distance_to(pos.at);
            if f.spot > 0.0 && d <= f.fire.ship.conceal && self.vis.visible_idx(k, pos.cell) {
                spot += f.spot;
            }
            if dark || d > self.reach || pos.col.as_ref().is_some_and(|c| !has(c, k)) || (self.needs_los && !self.vis.visible_idx(k, pos.cell)) {
                continue;
            }
            n_range += 1;
            let in_band = d >= f.band.0 && d <= f.band.1;
            n_band += in_band as usize;
            let v = value_from(&f.fire, pos.at, p) * f.k_out / f.hp;
            if f.primary {
                primary = Some(v);
            } else if v > rest[3] {
                rest[3] = v;
                rest.sort_unstable_by(|a, b| b.total_cmp(a));
            }
        }
        let value = match primary {
            Some(v) => v + rest.iter().zip(OPTION_W).map(|(r, w)| r * w).sum::<f32>(),
            None => rest[0] + rest[1..].iter().zip(OPTION_W).map(|(r, w)| r * w).sum::<f32>(),
        };
        (value, spot, n_range, n_band, !self.hard_primary(req) || primary.is_some())
    }

    /// Best of firing and staying dark at cell k: each scored at the worse of now and ahead. None when neither passes its gate.
    /// `full` false: now only, no defensibility; a cheap estimate for ranking.
    fn eval(&self, k: usize, req: &Req, need: usize, full: bool) -> Option<Eval> {
        let p = self.vis.centres[k];
        if self.foes.is_empty() {
            // Nothing believed in reach: approach the anchor's band, out of the field's sight and fire.
            let d = p.distance_to(req.anchor);
            let x = if self.is_seen(0, false, k) && has(self.shot, k) { 1.0 } else { 0.0 };
            let hidden = self.vis.cell_of(req.anchor).is_some_and(|a| !self.vis.visible_idx(a, k)) as u8 as f32;
            let flank = self.allies.map_or(0.0, |c| {
                let (u, v) = (p - req.anchor, c - req.anchor);
                (u.angle_to(v).abs() / OPEN_FLANK_RAD).min(1.0)
            });
            let net = OPEN_COVER_W * hidden + OPEN_FLANK_W * flank - x;
            return (d >= req.lo && d <= req.hi).then_some(Eval { value: 0.0, spot: 0.0, exposure: x, net, dark: false, at: k, walked: false });
        }
        if req.escape {
            let dark = self.dark_ok;
            let x = (0..1 + full as usize).map(|m| exposure_at(&self.threats[m], self.is_seen(m, dark, k), k, p))
                .fold(0.0, f32::max) * self.k_in / self.my_hp;
            return Some(Eval { value: 0.0, spot: 0.0, exposure: x, net: -self.risk * x, dark, at: k, walked: false });
        }
        let (at, walked) = self.uncross(k, full)?;
        let (k, p) = (at, self.vis.centres[at]);
        if self.escape && !self.escapes(k, p) {
            if !self.no_escape.replace(true) {
                self.why.borrow_mut().push("station_no_escape");
            }
            return None;
        }
        let spread = self.spread(p, req.anchor);
        let mut best: Option<Eval> = None;
        for dark in [false, true] {
            // Dark is not shooting: only a spotter's station may be dark.
            if dark && (!self.dark_ok || !self.foes.iter().any(|f| f.must)) {
                continue;
            }
            let mut e = Eval { value: 0.0, spot: 0.0, exposure: 0.0, net: f32::INFINITY, dark, at: k, walked };
            let mut worst_x = 0.0f32;
            for m in 0..1 + full as usize {
                let (value, spot, n_range, n_band, primary) = self.offence(k, p, m, req, dark);
                // A walked station is where the engagement range must end: it keeps whatever shots it still has.
                if m == 0 && !walked && !(if dark { spot > 0.0 } else { primary && n_range >= need && (req.loose || n_band >= 1) }) {
                    e.net = f32::NEG_INFINITY;
                    break;
                }
                let is_s = self.is_seen(m, dark, k);
                let x = harm_at(&self.threats[m], is_s, k, p) * self.k_in / self.my_hp;
                if m == 0 {
                    (e.value, e.spot, e.exposure) = (value, spot, x);
                }
                if req.cover.is_some() {
                    worst_x = worst_x.max(exposure_w(&self.threats[m], is_s, k, p, true) * self.k_in / self.my_hp);
                }
                e.net = e.net.min(value * spread + spot - self.risk * x);
            }
            if req.cover.is_some_and(|c| worst_x > c) {
                continue;
            }
            if e.net.is_finite() {
                if full {
                    e.net += DEF_W * self.defensible(p, dark) * (e.value + e.spot);
                }
                if best.is_none_or(|b| e.net > b.net) {
                    best = Some(e);
                }
            }
        }
        best
    }

    fn spread(&self, p: Vector2, anchor: Vector2) -> f32 {
        let b = |q: Vector2| (q.x - anchor.x).atan2(q.y - anchor.y);
        let sep = self.mates.iter().map(|&m| wrap(b(p) - b(m)).abs()).fold(f32::INFINITY, f32::min);
        if sep.is_finite() { 1.0 + SPREAD_W * (sep / SPREAD_FULL).min(1.0) } else { 1.0 }
    }

    /// Inside some enemy's ring where its shells land; when `only` is set, only that enemy's ring applies.
    fn ringed_cell(&self, k: Option<usize>, p: Vector2, only: Option<i64>) -> bool {
        self.threats.iter().flatten().any(|t| only.is_none_or(|id| t.fire.ship.id == id)
            && t.ring > 0.0 && t.at.distance_squared_to(p) < t.ring * t.ring
            && k.is_none_or(|k| t.row.is_none_or(|r| r[k / 64].load(Relaxed) >> (k % 64) & 1 != 0)))
    }

    fn ringed_for(&self, p: Vector2, only: Option<i64>) -> bool {
        self.ringed_cell(self.vis.cell_of(p), p, only)
    }

    fn chase_cell(&self, p: Vector2, target: Option<i64>) -> Option<i64> {
        self.foes.iter().find(|f| f.chase && (target.is_none() || f.primary) && {
            let d = p.distance_to(f.at[0].at);
            d >= f.band.0 && d <= f.band.1
        }).map(|f| f.fire.ship.id)
    }

    fn ringed(&self, p: Vector2, target: Option<i64>) -> bool {
        self.ringed_for(p, self.chase_cell(p, target))
    }

    /// The transit multiplier of the disengage cone cell p lies in; None outside every cone.
    fn cone_ratio(&self, req: &Req, p: Vector2) -> Option<f32> {
        let b = (p.x - self.my.x).atan2(p.y - self.my.y);
        if !req.fire_cones.is_empty() && !req.fire_cones.iter().any(|&c| wrap(b - c).abs() <= FIRE_CONE_HALF) {
            return None;
        }
        if req.cones.is_empty() {
            return Some(1.0);
        }
        req.cones.iter().filter(|c| wrap(b - c.0).abs() <= CONE_HALF).map(|c| c.1).reduce(f32::min)
    }

    /// v4's kite leg: KITE_REACH ahead along the first cone, swung either way until the point is open water.
    fn kite(&self, req: &Req, turn_radius: f32, ok: &mut dyn FnMut(Vector2) -> bool) -> Option<Vector2> {
        let axis = req.cones.first()?.0;
        let reach = KITE_REACH_M.max(KITE_REACH_TURNS * turn_radius);
        let n = (KITE_SWING_MAX / KITE_SWING).round() as i32;
        (0..=n).flat_map(|k| [k, -k]).map(|k| axis + k as f32 * KITE_SWING).map(|a| self.my + Vector2::new(a.sin(), a.cos()) * reach)
            .find(|&p| self.in_column(p) && self.vis.cell_of(p).is_some_and(|k| self.vis.sdf_c[k] >= self.clearance) && ok(p))
    }

    /// A spotter's station: in its spot target's band with line of sight to it.
    fn spots_must(&self, p: Vector2) -> bool {
        self.foes.iter().find(|f| f.must).is_none_or(|f| {
            let d = p.distance_to(f.at[0].at);
            d >= f.band.0 && d <= f.band.1 && self.vis.cell_of(p).is_some_and(|k| self.vis.visible_idx(k, f.at[0].cell))
        })
    }

    /// Nearest open water on the target's band (any distance from us) with a shot, for when nothing in the window has one.
    fn shot_ring(&self, req: &Req, ok: &mut dyn FnMut(Vector2) -> bool) -> Option<Vector2> {
        let hi = req.hi.min(self.reach);
        let lo = req.lo.min(hi);
        let mut pts: Vec<Vector2> = [lo, 0.5 * (lo + hi), hi].iter().filter(|&&r| r > 0.0).flat_map(|&r| {
            (0..RING_BEARINGS).map(move |i| req.aim.unwrap_or(req.anchor) + Vector2::from_angle(i as f32 * std::f32::consts::TAU / RING_BEARINGS as f32) * r)
        }).filter(|&p| self.in_column(p) && self.vis.cell_of(p).is_some_and(|k| self.vis.sdf_c[k] >= self.clearance) && !self.ringed(p, req.target)
            && p.distance_to(self.entry()) <= self.window() && !self.past_front(p) && self.taken.iter().all(|q| q.distance_to(p) >= MATE_SEP_M)
            && self.cone_ratio(req, p).is_some() && self.spots_must(p)).collect();
        pts.sort_unstable_by(|a, b| a.distance_to(self.my).total_cmp(&b.distance_to(self.my)));
        pts.into_iter().take(VERIFY).find(|&p| ok(p))
    }

    /// Where the window is measured from: our nearest point of the column.
    fn entry(&self) -> Vector2 {
        self.column.map_or(self.my, |c| c.clamp(self.my))
    }

    pub(super) fn in_column(&self, p: Vector2) -> bool {
        self.column.is_none_or(|c| c.contains(p))
    }

    pub(super) fn past_front(&self, p: Vector2) -> bool {
        let Some((o, f)) = self.front else { return false };
        let my_d = (self.my - o).dot(f);
        let depth = self.threats[0].iter()
            .filter(|t| t.at.distance_to(p) <= t.range && (t.at - o).dot(f) > my_d)
            .map(|t| (t.at - o).dot(f)).fold(f32::INFINITY, f32::min);
        (p - o).dot(f) > depth
    }

    /// Narrowest arc holding the bearings of every threat whose shells land on cell k while it is seen; 0 for one or none.
    /// Cell k, or the first cell walking away from the guns reaching it (slid back into our column) whose guns span at
    /// most CROSSFIRE, now and, when `full`, ahead; when that walk fails, the first such cell from k toward us.
    /// The flag: walked away, so the offence gate is waived.
    fn uncross(&self, k: usize, full: bool) -> Option<(usize, bool)> {
        let why = match self.uncross_away(k, full) {
            Ok(j) => return Some((j, j != k)),
            Err(w) => w,
        };
        self.why.borrow_mut().push(why);
        if !super::station_walk_on() {
            return None;
        }
        let j = self.toward_me(k, full);
        self.why.borrow_mut().push(if j.is_some() { "walk_me" } else { "walk_me_none" });
        j.map(|j| (j, false))
    }

    fn crossed(&self, j: usize, full: bool) -> bool {
        (0..1 + full as usize).any(|m| self.crossfire(m, j, self.vis.centres[j], false) > CROSSFIRE)
    }

    fn uncross_away(&self, k: usize, full: bool) -> Result<usize, &'static str> {
        let (mut j, mut p) = (k, self.vis.centres[k]);
        for _ in 0..UNCROSS_STEPS {
            if !self.crossed(j, full) {
                return Ok(j);
            }
            let away = self.threats[0].iter().filter(|t| self.reaches(t, j, p))
                .fold(Vector2::ZERO, |a, t| a + (p - t.at).normalized_or_zero()).normalized_or_zero();
            if away == Vector2::ZERO {
                return Err("uncross_no_away");
            }
            let q = self.column.map_or(p + away * UNCROSS_STEP_M, |c| c.clamp(p + away * UNCROSS_STEP_M));
            if q.distance_to(p) < UNCROSS_STEP_M * 0.25 {
                return Err("uncross_stall");
            }
            p = q;
            j = self.vis.cell_of(p).filter(|&c| self.vis.sdf_c[c] >= self.clearance).ok_or("uncross_land")?;
        }
        Err("uncross_steps")
    }

    /// First cell stepping from k to us that is water, in our column and out of crossfire.
    fn toward_me(&self, k: usize, full: bool) -> Option<usize> {
        let from = self.vis.centres[k];
        let n = (from.distance_to(self.my) / UNCROSS_STEP_M).ceil().max(1.0) as usize;
        (1..=n).map(|i| from.lerp(self.my, i as f32 / n as f32))
            .filter_map(|p| self.vis.cell_of(p).filter(|&c| c != k && self.vis.sdf_c[c] >= self.clearance && self.in_column(p)))
            .find(|&j| !self.crossed(j, full))
    }

    /// Where we sit: here, or out of our column the first water stepping from its nearest point back to us.
    fn sit_at(&self) -> Vector2 {
        let Some(to) = self.column.filter(|c| !c.contains(self.my)).map(|c| c.clamp(self.my)) else { return self.my };
        let n = (to.distance_to(self.my) / UNCROSS_STEP_M).ceil().max(1.0) as usize;
        let p = (0..n).map(|i| to.lerp(self.my, i as f32 / n as f32))
            .find(|&p| self.vis.cell_of(p).is_some_and(|k| self.vis.sdf_c[k] >= self.clearance));
        self.why.borrow_mut().push(if p.is_some() { "sit_march" } else { "sit_march_land" });
        p.unwrap_or(self.my)
    }

    /// We shoot (in reach, our matrix hits, seen if we need it) or spot something from where we are.
    fn busy_here(&self) -> bool {
        let Some(k) = self.vis.cell_of(self.my) else { return false };
        self.foes.iter().any(|f| {
            let d = self.my.distance_to(f.at[0].at);
            let sees = self.vis.visible_idx(k, f.at[0].cell);
            d <= self.reach && f.at[0].col.as_ref().is_some_and(|c| has(c, k)) && (!self.needs_los || sees) || d <= f.fire.ship.conceal && sees
        })
    }

    #[inline]
    fn reaches(&self, t: &Threat, k: usize, p: Vector2) -> bool {
        t.at.distance_squared_to(p) <= t.range * t.range && t.row.is_none_or(|r| r[k / 64].load(Relaxed) >> (k % 64) & 1 != 0)
    }

    pub(super) fn escapes(&self, k: usize, p: Vector2) -> bool {
        let mut away = Vector2::ZERO;
        let mut any = false;
        for t in &self.threats[0] {
            if self.reaches(t, k, p) {
                any = true;
                away += (p - t.at).normalized_or_zero();
            }
        }
        if !any || self.shadow_mask().get(k).copied().unwrap_or(0) != 0 {
            return true;
        }
        if away.length_squared() < 1e-6 {
            return false;
        }
        let (run, h) = (self.speed * ESCAPE_S, away.x.atan2(away.y));
        let n = (run / self.vis.cell).ceil().max(1.0) as usize;
        ESCAPE_FAN.iter().any(|&o| {
            let (s, c) = (h + o).sin_cos();
            let f = Vector2::new(s, c);
            (1..=n).all(|i| (self.land)(p + f * (i as f32 * self.vis.cell).min(run)) >= self.clearance)
        })
    }

    fn shadow_mask(&self) -> &[u8] {
        self.shadow.get_or_init(|| {
            let (run, v, lay) = (self.speed * ESCAPE_S, self.vis, self.lay);
            let far = self.route_max() + run;
            let n = v.centres.len();
            let mut blocked = vec![0u64; lay.words];
            for s in &self.field.sources {
                let los = &v.bits[s.cell * v.stride..(s.cell + 1) * v.stride];
                lay.spans(s.at, self.conceal.max(s.range), |a, b| or_span(&mut blocked, a, b, |w| los[w]));
                if s.force > 0.0 {
                    lay.spans(s.at, s.force + super::snapshot::SENSOR_MARGIN_M, |a, b| or_span(&mut blocked, a, b, |_| !0));
                }
            }
            let max_u = ((run / v.cell) * DIAL_CARD as f32).floor().max(0.0) as u32;
            let mut dist_u = vec![u32::MAX; n];
            let mut hidden = Vec::new();
            let sdf_c = &v.sdf_c;
            lay.spans(self.my, far, |a, b| for k in a..b {
                if sdf_c[k] >= self.clearance && !has(&blocked, k) {
                    dist_u[k] = 0;
                    hidden.push(k as u32);
                }
            });
            let adj = &lay.adj;
            let mut buckets: [Vec<u32>; DIAL_BUCKETS] = std::array::from_fn(|_| Vec::new());
            let mut queued = 0usize;
            for ku in hidden {
                let k = ku as usize;
                let boundary = adj[k].iter().any(|&nu| nu != NO_NEIGHBOUR && sdf_c[nu as usize] >= self.clearance && dist_u[nu as usize] != 0);
                if boundary {
                    buckets[0].push(ku);
                    queued += 1;
                }
            }
            let mut cur_d = 0u32;
            while queued > 0 && cur_d <= max_u {
                let b = (cur_d as usize) & (DIAL_BUCKETS - 1);
                while let Some(ku) = buckets[b].pop() {
                    queued -= 1;
                    let k = ku as usize;
                    if cur_d > dist_u[k] {
                        continue;
                    }
                    for (slot, &nu) in adj[k].iter().enumerate() {
                        if nu == NO_NEIGHBOUR {
                            continue;
                        }
                        let m = nu as usize;
                        if sdf_c[m] < self.clearance {
                            continue;
                        }
                        let nd = cur_d + if slot < 4 { DIAL_CARD } else { DIAL_DIAG };
                        if nd < dist_u[m] && nd <= max_u {
                            dist_u[m] = nd;
                            buckets[(nd as usize) & (DIAL_BUCKETS - 1)].push(nu);
                            queued += 1;
                        }
                    }
                }
                cur_d += 1;
            }
            dist_u.into_iter().map(|d| (d != u32::MAX) as u8).collect()
        })
    }

    fn crossfire(&self, m: usize, k: usize, p: Vector2, dark: bool) -> f32 {
        if !self.is_seen(m, dark, k) {
            return 0.0;
        }
        let mut b_buf = [(0.0f32, 0.0f32); 32];
        let mut nb = 0usize;
        let mut top = 0.0f32;
        let w_idx = k / 64;
        let w_bit = k % 64;
        for t in &self.threats[m] {
            let d2 = t.at.distance_squared_to(p);
            if d2 > t.range * t.range || !t.row.is_none_or(|r| r[w_idx].load(Relaxed) >> w_bit & 1 != 0) {
                continue;
            }
            let h = threat_h(t, d2.sqrt()).1;
            if h > 0.0 {
                if h > top {
                    top = h;
                }
                if nb < b_buf.len() {
                    b_buf[nb] = ((t.at.x - p.x).atan2(t.at.y - p.y), h);
                    nb += 1;
                }
            }
        }
        if nb < 2 {
            return 0.0;
        }
        let mut arc_buf = [0.0f32; 32];
        let mut na = 0usize;
        let thresh = top * CROSSFIRE_MIN_SHARE;
        for &(brg, h) in &b_buf[..nb] {
            if h >= thresh {
                arc_buf[na] = brg;
                na += 1;
            }
        }
        arc_of(&mut arc_buf[..na])
    }

    /// Share of the water within DEF_R that no enemy sees, or no enemy's shells reach.
    fn defensible(&self, p: Vector2, dark: bool) -> f32 {
        let (mut n, mut ok) = (0u32, 0u32);
        if self.single_cell {
            self.lay.spans(p, DEF_R, |a, b| for j in a..b {
                n += 1;
                ok += (!has(self.shot, j) || !self.is_seen(0, dark, j)) as u32;
            });
        } else {
            let seen = self.seen_bits(0, dark);
            self.lay.spans(p, DEF_R, |a, b| for j in a..b {
                n += 1;
                ok += (!has(seen, j) || !has(self.shot, j)) as u32;
            });
        }
        if n == 0 { 0.0 } else { ok as f32 / n as f32 }
    }

    fn usable(&self, k: usize, req: &Req) -> bool {
        if self.vis.sdf_c[k] < self.clearance {
            return false;
        }
        let p = self.vis.centres[k];
        if !self.in_column(p) || req.avoid.is_some_and(|q| q.distance_squared_to(p) < MOVE_ON_M * MOVE_ON_M) {
            return false;
        }
        if self.cone_ratio(req, p).is_none() {
            return false;
        }
        let near = |f: &Foe| {
            let d = p.distance_to(f.at[0].at);
            d >= f.band.0 && d <= f.band.1 || self.dark_ok && f.spot > 0.0 && d <= f.fire.ship.conceal
        };
        let spots = |f: &Foe| {
            let d = p.distance_to(f.at[0].at);
            d >= f.band.0 && d <= f.band.1 && self.vis.visible_idx(k, f.at[0].cell)
        };
        let placed = if req.escape || self.foes.is_empty() {
            (req.lo..=req.hi).contains(&p.distance_to(req.anchor))
        } else if let Some(f) = self.foes.iter().find(|f| f.must) {
            spots(f)
        } else {
            self.foes.iter().any(near)
        };
        if !placed {
            return false;
        }
        let fighting = !req.escape && !self.foes.is_empty();
        (self.foes.is_empty() || p.distance_to(self.entry()) <= self.window())
            && !(fighting && (self.ringed_cell(Some(k), p, self.chase_cell(p, req.target)) || self.past_front(p)))
            && (req.escape || self.taken.iter().all(|q| q.distance_squared_to(p) >= MATE_SEP_M * MATE_SEP_M))
    }

    /// Lee berths of islands in reach of the anchor, gaps in reach, our own cell and the kept station; kind 0 berth, 1 gap, 2 other.
    fn gather(&self, req: &Req) -> Vec<(usize, u8)> {
        let v = self.vis;
        let now = &self.threats[0];
        let centre = if now.is_empty() { req.anchor } else { now.iter().map(|t| t.at).sum::<Vector2>() / now.len() as f32 };
        let mut out: Vec<(usize, u8)> = Vec::new();
        for is in &self.feats.islands {
            if is.centre.distance_to(req.anchor) > self.reach + is.radius {
                continue;
            }
            let away = is.centre - centre;
            let lee = away.x.atan2(away.y);
            let all = away.length() < 1.0;
            out.extend(is.berths.iter().filter(|b| all || wrap(b.0 - lee).abs() <= LEE_HALF).map(|b| (b.1 as usize, 0)));
        }
        out.extend(self.feats.gaps.iter().filter(|&&k| v.centres[k as usize].distance_to(req.anchor) <= self.reach).map(|&k| (k as usize, 1)));
        out.extend(v.cell_of(self.my).into_iter().chain(req.keep.and_then(|q| v.cell_of(q))).map(|k| (k, 2)));
        out.retain(|&(k, _)| self.usable(k, req));
        out.sort_unstable_by_key(|c| c.0);
        out.dedup_by_key(|c| c.0);
        out
    }

    /// A seen target binds every station to reach and shoot it; an unseen one only anchors and prices.
    fn hard_primary(&self, req: &Req) -> bool {
        req.target.is_some() && self.foes.iter().any(|f| f.primary && f.fire.ship.seen)
    }

    /// WINDOW_M, or out to the nearest cell holding on the primary (else on the nearest foe) when that lies beyond it.
    fn window(&self) -> f32 {
        *self.window.get_or_init(|| {
            let entry = self.entry();
            let far = |f: &Foe| if super::sector_fix_on() {
                self.feats.lattice.iter().map(|&k| k as usize).filter(|&k| self.holds_on(k, f))
                    .map(|k| self.vis.centres[k].distance_to(entry)).fold(f32::INFINITY, f32::min) + MOVE_ON_M
            } else {
                let d = self.my.distance_to(f.at[0].at);
                (d - f.band.1).max(f.band.0 - d).max(0.0) + MOVE_ON_M
            };
            let need = match self.foes.iter().find(|f| f.primary) {
                Some(f) => far(f),
                None => self.foes.iter().map(far).fold(f32::INFINITY, f32::min),
            };
            if need.is_finite() { WINDOW_M.max(need) } else { WINDOW_M }
        })
    }

    /// Cell k is a station on f as `usable` and `offence` see it, the window aside: in our sector and f's band and reach,
    /// our shells land on f, clear of land and of every ring.
    fn holds_on(&self, k: usize, f: &Foe) -> bool {
        if self.vis.sdf_c[k] < self.clearance {
            return false;
        }
        let p = self.vis.centres[k];
        if !self.in_column(p) {
            return false;
        }
        let d2 = p.distance_squared_to(f.at[0].at);
        let hi = f.band.1.min(self.reach);
        d2 >= f.band.0 * f.band.0 && d2 <= hi * hi && f.at[0].col.as_ref().is_none_or(|c| has(c, k))
            && (!self.needs_los || self.vis.visible_idx(k, f.at[0].cell))
            && !self.ringed_cell(Some(k), p, f.chase.then_some(f.fire.ship.id))
    }

    pub(super) fn route_from(&self, from: Vector2, max_m: f32) -> Vec<f32> {
        dial_dist(self.lay, self.vis, from, self.clearance, max_m)
    }

    /// Water-route metres from us, INF past WINDOW_M.
    pub(super) fn route(&self) -> &[f32] {
        self.route.get_or_init(|| dial_dist(self.lay, self.vis, self.my, self.clearance, WINDOW_M))
    }

    /// Weighted route metres from `from` (v4 route_field weights).
    fn moved(&self, from: Vector2) -> &[f32] {
        self.moved.get_or_init(|| {
            use std::cmp::Reverse;
            use std::collections::BinaryHeap;
            let n = self.vis.centres.len();
            let mut dist = vec![f32::INFINITY; n];
            let Some(start) = self.vis.cell_of(from) else { return dist };
            let max_m = WINDOW_M + from.distance_to(self.my);
            let max_m2 = max_m * max_m;
            let seen0 = self.seen_bits(0, false);
            let w_of = |k: usize| {
                if has(seen0, k) && has(self.shot, k) {
                    ROUTE_W[0]
                } else if self.foes.iter().any(|f| f.at[0].col.as_ref().is_some_and(|c| has(c, k))) {
                    ROUTE_W[1]
                } else {
                    ROUTE_W[2]
                }
            };
            let mut weight = vec![f32::NAN; n];
            let adj = &self.lay.adj;
            let sdf_c = &self.vis.sdf_c;
            let centres = &self.vis.centres;
            let cell = self.vis.cell;
            let diag_m = cell * std::f32::consts::SQRT_2;
            dist[start] = 0.0;
            let mut heap = BinaryHeap::new();
            heap.push(Reverse((0u32, start as u32)));
            while let Some(Reverse((bits, ku))) = heap.pop() {
                let d = f32::from_bits(bits);
                let k = ku as usize;
                if d > dist[k] {
                    continue;
                }
                if weight[k].is_nan() {
                    weight[k] = w_of(k);
                }
                let wk = weight[k];
                for (slot, &nu) in adj[k].iter().enumerate() {
                    if nu == NO_NEIGHBOUR {
                        continue;
                    }
                    let m = nu as usize;
                    if (sdf_c[m] < self.clearance && m != start) || centres[m].distance_squared_to(from) > max_m2 {
                        continue;
                    }
                    if weight[m].is_nan() {
                        weight[m] = w_of(m);
                    }
                    let step = if slot < 4 { cell } else { diag_m };
                    let nd = d + step * 0.5 * (wk + weight[m]);
                    if nd < dist[m] {
                        dist[m] = nd;
                        heap.push(Reverse((nd.to_bits(), nu)));
                    }
                }
            }
            dist
        })
    }

    /// SHIPS_BOT5_SCAN_TRACE: each threat at p as class:km:dps:aggro, `!` its shells don't land there, `?` its row unbuilt.
    pub fn explain(&self, p: Vector2, dark: bool) -> String {
        let Some(k) = self.vis.cell_of(p) else { return String::from("land") };
        let seen = self.is_seen(0, dark, k);
        let path = self.path_x(k, dark).map_or(f32::NAN, |x| x);
        let parts: Vec<String> = self.threats[0].iter().filter(|t| t.at.distance_to(p) <= t.range).map(|t| {
            let d = t.at.distance_to(p);
            let lands = t.row.is_none_or(|r| r[k / 64].load(Relaxed) >> (k % 64) & 1 != 0);
            format!("{}{:?}:{:.1}:{:.0}:{:.2}{}", if lands { "" } else { "!" }, t.fire.ship.class, d / 1000.0, t.fire.mean_at(d) * t.weight,
                t.aggro, if t.row.is_none() { "?" } else { "" })
        }).collect();
        let max_m = self.route_max();
        let seen_b = self.seen_bits(0, dark);
        let (dist, seen_m) = self.vis.water_route_acc(self.my, self.clearance, max_m, &|j, _| has(seen_b, j) as u8 as f32);
        let (_, open) = self.vis.water_route_acc(self.my, self.clearance, max_m,
            &|j, hdg| harm_by(&self.threats[0], true, j, self.vis.centres[j], Some(hdg)) * self.k_in / self.my_hp);
        let d = dist[k];
        format!("seen={} harm={:.3} path={:.3} lost={:.2} route_m={:.0} max_m={:.0} route_seen={:.2} path_if_seen={:.3} risk={:.2} [{}]", seen,
            harm_at(&self.threats[0], seen, k, p) * self.k_in / self.my_hp, path, self.risk * path * d / self.speed.max(1.0) / 60.0, d, max_m, seen_m[k] / d, open[k] / d, self.risk, parts.join(" "))
    }

    fn tree(&self) -> &RouteTree {
        self.route_tree.get_or_init(|| dial_tree(self.lay, self.vis, self.my, self.clearance, self.route_max()))
    }

    /// Mean HP share per minute along the water route to cell k, seen as `dark` sees.
    fn path_x(&self, k: usize, dark: bool) -> Option<f32> {
        let tree = self.tree();
        let d = tree.dist.get(k).copied().filter(|d| d.is_finite() && *d > 0.0);
        let Some(d) = d else {
            if k != self.vis.cell_of(self.my).unwrap_or(usize::MAX) {
                self.why.borrow_mut().push("route_unpriced");
            }
            return None;
        };
        let mut acc = self.transit_acc[dark as usize].borrow_mut();
        if acc.is_empty() {
            acc.resize(tree.dist.len(), f32::NAN);
        }
        if acc[k].is_nan() {
            let mut chain: Vec<usize> = Vec::new();
            let mut cur = k;
            while acc[cur].is_nan() {
                let p = tree.parent[cur];
                if p == NO_NEIGHBOUR {
                    acc[cur] = 0.0;
                    break;
                }
                chain.push(cur);
                cur = p as usize;
            }
            let cell = self.vis.cell;
            let diag_m = cell * std::f32::consts::SQRT_2;
            let scale = self.k_in / self.my_hp;
            let seen_b = self.seen_bits(0, dark);
            for &j in chain.iter().rev() {
                let p = tree.parent[j] as usize;
                let slot = tree.dir[j] as usize;
                let step = if slot < 4 { cell } else { diag_m };
                let h = harm_by(&self.threats[0], has(seen_b, j), j, self.vis.centres[j], Some(DIR_HDG[slot])) * scale;
                acc[j] = acc[p] + step * h;
            }
        }
        Some(acc[k] / d)
    }

    /// Far enough to route to every candidate: they lie within the window of our column's entry.
    fn route_max(&self) -> f32 {
        ROUTE_DETOUR * (self.window() + self.entry().distance_to(self.my))
    }

    fn move_cost(&self, req: &Req, k: usize, p: Vector2) -> f32 {
        let Some((from, held)) = req.moved_from else { return 0.0 };
        let m = self.moved(from).get(k).copied().filter(|c| c.is_finite()).unwrap_or(from.distance_to(p) * ROUTE_W[0]);
        MOVE_COST_PER_M * held.max(MOVE_COST_FLOOR) * m
    }

    fn rank(&self, req: &Req, cells: &[(usize, u8)], here: f32, need: usize, d: &mut Diag) -> Vec<Cand> {
        let score = |k: usize, p: Vector2, e: &Eval, sail: bool| {
            let net = e.net;
            let m = if sail { self.vis.sail_route(self.my, p) } else { None };
            let t = m.unwrap_or_else(|| self.my.distance_to(p)) / self.speed.max(1.0) * self.cone_ratio(req, p).unwrap_or(1.0);
            let lost = super::route_price_on().then(|| self.path_x(k, e.dark)).flatten().map_or(0.0, |x| self.risk * x * t / 60.0);
            let live = (1.0 - lost).clamp(0.0, 1.0);
            let s = (t * 0.5 * (here + net) + DWELL_S * net) / (t + DWELL_S);
            // A sunk ship earns nothing; a losing station only gets worse.
            let s = if s >= 0.0 { s * live } else { s / live.max(LIVE_FLOOR) } - self.move_cost(req, k, p);
            let crowd = self.taken.iter().filter(|_| !req.escape).map(|q| (SPACE_M - q.distance_to(p)) / (SPACE_M - MATE_SEP_M)).fold(0.0f32, f32::max).clamp(0.0, 1.0);
            (s - (self.prefer.map_or(0.0, |c| SOFT_SECTOR_W * c.off_mid(p).min(PREFER_CAP)) + SPACE_W * crowd) * s.abs(), t)
        };
        let mut quick: Vec<Cand> = Vec::with_capacity(cells.len());
        for &(k, kind) in cells {
            d.kinds[kind.min(2) as usize] += 1;
            d.evaluated += 1;
            let Some(e) = self.eval(k, req, need, false) else { continue };
            let (k, p) = (e.at, self.vis.centres[e.at]);
            if quick.iter().any(|c| c.k == k) {
                continue;
            }
            let (s, t) = score(k, p, &e, false);
            quick.push(Cand { k, p, e, score: s, transit_s: t });
        }
        let keep = req.keep.and_then(|q| self.vis.cell_of(q));
        quick.sort_unstable_by(|a, b| b.score.total_cmp(&a.score));
        let mut out: Vec<Cand> = Vec::with_capacity(REFINE + 1);
        for (i, c) in quick.iter().enumerate() {
            if i >= REFINE && Some(c.k) != keep {
                continue;
            }
            let Some(e) = self.eval(c.k, req, need, true) else { continue };
            let (k, p) = (e.at, self.vis.centres[e.at]);
            if out.iter().any(|o| o.k == k) {
                continue;
            }
            let (s, t) = score(k, p, &e, true);
            out.push(Cand { k, p, e, score: s, transit_s: t });
        }
        out
    }

    /// Lattice cells passing each usable() gate alone ("gate_none_*" when none does), else the eval gate most cells fail.
    fn why_empty(&self, req: &Req, cands: usize) {
        let mut why = self.why.borrow_mut();
        if cands > 0 {
            why.push("empty_exact");
            return;
        }
        let cells: Vec<usize> = self.feats.lattice.iter().map(|&k| k as usize).filter(|&k| self.vis.centres[k].distance_to(self.entry()) <= self.window() + 2000.0).collect();
        let near = |p: Vector2, f: &Foe| { let d = p.distance_to(f.at[0].at); d >= f.band.0 && d <= f.band.1 };
        let in_cone = |p: Vector2, cs: &[f32], half: f32| {
            let b = (p.x - self.my.x).atan2(p.y - self.my.y);
            cs.is_empty() || cs.iter().any(|&c| wrap(b - c).abs() <= half)
        };
        let gates: [(&'static str, &dyn Fn(usize, Vector2) -> bool); 11] = [
            ("gate_none_band", &|_, p| match self.foes.iter().find(|f| f.must) {
                Some(f) => self.spots_must(p) && near(p, f),
                None => self.foes.iter().any(|f| near(p, f)),
            }),
            ("gate_none_avoid", &|_, p| !req.avoid.is_some_and(|q| q.distance_to(p) < MOVE_ON_M)),
            ("gate_none_target_reach", &|_, p| !self.hard_primary(req) || self.foes.iter().any(|f| f.primary && p.distance_to(f.at[0].at) <= self.reach)),
            ("gate_none_clear", &|k, _| self.vis.sdf_c[k] >= self.clearance),
            ("gate_none_fire_cone", &|_, p| in_cone(p, &req.fire_cones, FIRE_CONE_HALF)),
            ("gate_none_cone", &|_, p| in_cone(p, &req.cones.iter().map(|c| c.0).collect::<Vec<_>>(), CONE_HALF)),
            ("gate_none_window", &|_, p| p.distance_to(self.entry()) <= self.window()),
            ("gate_none_ring", &|_, p| !self.ringed(p, req.target)),
            ("gate_none_front", &|_, p| !self.past_front(p)),
            ("gate_none_mates", &|_, p| self.taken.iter().all(|q| q.distance_to(p) >= MATE_SEP_M)),
            ("gate_none_column", &|_, p| self.in_column(p)),
        ];
        let usable: Vec<usize> = cells.iter().copied().filter(|&k| self.usable(k, req)).collect();
        if usable.is_empty() {
            let mut any = false;
            for (name, g) in gates.iter() {
                if !cells.iter().any(|&k| g(k, self.vis.centres[k])) {
                    why.push(name);
                    any = true;
                }
            }
            why.push(if any { "empty_gates" } else { "empty_gates_combo" });
            const BIND: [&str; 11] = ["bind_band", "bind_avoid", "bind_target_reach", "bind_clear", "bind_fire_cone", "bind_cone",
                "bind_window", "bind_ring", "bind_front", "bind_mates", "bind_column"];
            for (i, b) in BIND.iter().enumerate() {
                if cells.iter().any(|&k| gates.iter().enumerate().all(|(j, (_, g))| j == i || g(k, self.vis.centres[k]))) {
                    why.push(b);
                }
            }
            return;
        }
        let need = MIN_IN_RANGE.min(self.foes.len()).max(1);
        let mut fails = [0usize; 4];
        for &k in &usable {
            let p = self.vis.centres[k];
            let (_, _, n_range, n_band, primary) = self.offence(k, p, 0, req, false);
            let i = if !primary { 0 } else if n_range < 1 { 1 } else if n_band < 1 { 2 } else { 3 };
            fails[i] += 1;
        }
        let names = ["eval_no_primary", "eval_none_in_range", "eval_none_in_band", "eval_crossfire_or_cover"];
        why.push("empty_eval");
        let i = (0..4).max_by_key(|&i| fails[i]).unwrap();
        why.push(names[i]);
        let foes: Vec<&Foe> = self.foes.iter().filter(|f| if i == 0 { f.primary } else { true }).collect();
        if i <= 1 {
            let at = |f: &Foe, k: usize| (self.vis.centres[k].distance_to(f.at[0].at), f.at[0].col.as_ref().is_none_or(|c| has(c, k)),
                !self.needs_los || self.vis.visible_idx(k, f.at[0].cell));
            let hits: Vec<_> = usable.iter().flat_map(|&k| foes.iter().map(move |f| at(f, k))).collect();
            why.push(if !hits.iter().any(|h| h.0 <= self.reach) { "sub_far" }
                else if !hits.iter().any(|h| h.0 <= self.reach && h.1) { "sub_blocked" } else { "sub_los" });
            if i == 0 && foes.iter().any(|f| !self.in_column(f.at[0].at)) {
                why.push("sub_target_out_of_sector");
            }
        } else {
            let close = usable.iter().all(|&k| foes.iter().all(|f| self.vis.centres[k].distance_to(f.at[0].at) > self.reach || self.vis.centres[k].distance_to(f.at[0].at) < f.band.0));
            why.push(if close { "sub_band_too_close" } else { "sub_band_too_far" });
        }
    }

    /// Station by average net rate (HP share per minute) over the sail there and DWELL_S held; the top few
    /// checked by `exact` (navigable, exact shot) when firing on a target.
    pub fn run(&self, req: &Req, exact: &mut dyn FnMut(Vector2) -> bool, diag: Option<&mut Diag>) -> Option<Found> {
        let t0 = std::time::Instant::now();
        let v = self.vis;
        let found = |c: &Cand, shot: bool, negative: bool, n: usize| Found { station: c.p, shot, value: c.e.value, exposure: c.e.exposure,
            net: c.e.net, dark: c.e.dark, negative, candidates: n, kite: false, deep: false, targets: 0, soft: None, route: f32::INFINITY, sit: false };
        if let Some(q) = req.only {
            let k = v.cell_of(q)?;
            let e = self.eval(k, req, MIN_IN_RANGE.min(self.foes.len()), true).or_else(|| self.eval(k, req, 1, true))?;
            if e.walked {
                return None;
            }
            let needs = !req.escape && self.hard_primary(req);
            return (!needs || exact(q)).then(|| found(&Cand { k, p: q, e, score: e.net, transit_s: 0.0 }, needs, e.net < 0.0, 1));
        }
        let mut d = Diag::default();
        let here_x = v.cell_of(self.my).map_or(0.0, |k| harm_at(&self.threats[0], self.is_seen(0, false, k), k, self.my)) * self.k_in / self.my_hp;
        let here = v.cell_of(self.my).and_then(|k| self.eval(k, req, 1, true)).map_or(-self.risk * here_x, |e| e.net);
        let lattice = || -> Vec<(usize, u8)> { self.feats.lattice.iter().map(|&k| (k as usize, 2u8)).filter(|&(k, _)| self.usable(k, req)).collect() };
        let open_chase = self.foes.iter().any(|f| f.chase && (req.target.is_none() || f.primary));
        let needs = if open_chase { [1, 1] } else { [MIN_IN_RANGE.min(self.foes.len()), 1] };
        let mut cands = Vec::new();
        let cells = self.gather(req);
        // Fewer targets in range only when no station has the full count; open-water chases always include the lattice.
        for need in needs {
            cands = self.rank(req, &cells, here, need, &mut d);
            if open_chase || !cands.iter().any(|c| c.e.net >= 0.0) {
                cands.extend(self.rank(req, &lattice(), here, need, &mut d));
            }
            if !cands.is_empty() {
                break;
            }
        }
        let negative = !cands.iter().any(|c| c.e.net >= 0.0);
        if !negative {
            cands.retain(|c| c.e.net >= 0.0);
        }
        cands.sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then(a.transit_s.total_cmp(&b.transit_s)));
        let n = cands.len();
        let needs_shot = |c: &Cand| !req.escape && !c.e.walked && self.hard_primary(req);
        let keep_k = req.keep.and_then(|q| v.cell_of(q));
        let mut point = |c: &Cand| -> Option<Vector2> { (!needs_shot(c) || exact(c.p)).then_some(c.p) };
        let mut chosen: Option<(usize, bool, Vector2)> = None;
        for (i, c) in cands.iter().enumerate().take(VERIFY) {
            if let Some(p) = point(c) {
                chosen = Some((i, needs_shot(c), p));
                break;
            }
        }
        if let Some((i, _, _)) = chosen {
            let floor = cands[i].score - KEEP_MARGIN * cands[i].score.abs();
            let kept = keep_k.and_then(|q| cands.iter().position(|c| c.k == q))
                .filter(|&j| j != i && cands[j].score >= floor);
            if let Some((j, p)) = kept.and_then(|j| point(&cands[j]).map(|p| (j, p))) {
                chosen = Some((j, needs_shot(&cands[j]), p));
            }
        }
        drop(point);
        let found = |c: &Cand, shot: bool, negative: bool, n: usize, p: Vector2| Found { station: p, ..found(c, shot, negative, n) };
        if let Some(out) = diag {
            d.passing = cands.iter().filter(|c| c.e.net >= 0.0).count();
            let cell = |c: &Cand| DiagCell { p: c.p, range: c.p.distance_to(req.anchor), value: c.e.value, exposure: c.e.exposure,
                transit_s: c.transit_s, score: c.score };
            for c in cands.iter().filter(|c| c.e.exposure <= 0.0) {
                if self.is_seen(0, c.e.dark, c.k) { d.shielded += 1 } else { d.hidden += 1 }
            }
            d.pick = chosen.map(|(i, shot, _)| (cell(&cands[i]), shot));
            let best = cands.iter().enumerate().filter(|(_, c)| c.e.exposure <= 0.0).max_by(|a, b| a.1.e.net.total_cmp(&b.1.e.net));
            d.cover = best.map(|(j, c)| (cell(c), match chosen {
                Some((i, _, _)) if j == i => "picked",
                Some((i, true, _)) if j < i => "exact_fail",
                Some((i, _, _)) if c.e.net > cands[i].e.net => "transit",
                _ => "net",
            }));
            d.us = t0.elapsed().as_micros() as u64;
            *out = d;
        }
        if chosen.is_none() && !req.escape && req.only.is_none() && req.hide.is_none() && !self.foes.is_empty() {
            self.why_empty(req, n);
        }
        let fire = !req.escape && self.hard_primary(req);
        let mut ok = |p: Vector2| !fire || exact(p);
        if !req.cones.is_empty() && chosen.is_none() {
            return self.kite(req, self.turn_radius, &mut ok).map(|p| Found { station: p, shot: fire, value: 0.0, exposure: 0.0, net: 0.0,
                dark: false, negative: true, candidates: n, kite: true, deep: false, targets: 0, soft: None, route: f32::INFINITY, sit: false });
        }
        match chosen {
            Some((i, shot, p)) => Some(found(&cands[i], shot, negative, n, p)),
            None => fire.then(|| self.shot_ring(req, &mut ok)).flatten().map(|p| Found { station: p, shot: true,
                value: 0.0, exposure: 0.0, net: 0.0, dark: false, negative: true, candidates: n, kite: false, deep: false, targets: 0, soft: None, route: f32::INFINITY, sit: false })
                .or_else(|| (super::station_walk_on() && !req.escape && !self.foes.is_empty() && self.busy_here()).then(|| Found { station: self.sit_at(), shot: false,
                    value: 0.0, exposure: 0.0, net: 0.0, dark: false, negative: true, candidates: n, kite: false, deep: false, targets: 0, soft: None, route: f32::INFINITY, sit: true })),
        }
    }

}

/// Narrowest arc holding every bearing in `b`.
pub fn arc_of(b: &mut [f32]) -> f32 {
    if b.len() < 2 {
        return 0.0;
    }
    b.sort_unstable_by(f32::total_cmp);
    let mut gap = b[0] + std::f32::consts::TAU - b[b.len() - 1];
    for w in b.windows(2) {
        gap = gap.max(w[1] - w[0]);
    }
    std::f32::consts::TAU - gap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arc_spans_the_tightest_side() {
        use std::f32::consts::PI;
        assert_eq!(arc_of(&mut [1.0]), 0.0);
        assert!((arc_of(&mut [0.1, -0.1]) - 0.2).abs() < 1e-5);
        assert!((arc_of(&mut [PI - 0.1, -PI + 0.1]) - 0.2).abs() < 1e-5);
        assert!((arc_of(&mut [0.0, PI / 2.0, PI]) - PI).abs() < 1e-5);
    }

    fn ship(sec_range: f32, sec_dpm: f32) -> ShipState {
        let mut r = [0.0f32; super::super::snapshot::STRIDE];
        (r[1], r[9], r[16], r[32], r[33]) = (1.0, 1.0, 1000.0, sec_range, sec_dpm);
        let mut s = super::super::snapshot::Snapshot::default();
        s.load(&[1], &r);
        s.ships[0]
    }

    #[test]
    fn secondaries_only_inside_their_range() {
        let them = ship(5000.0, 600.0);
        let f = Fire::new([None, None], &them, &them);
        assert_eq!(f.mean_at(4000.0), 600.0);
        assert_eq!(f.mean_at(6000.0), 0.0);
    }

    #[test]
    fn curve_blends_range_and_aspect() {
        let mut c = Curve { ranges: vec![1000.0, 2000.0], aspects: vec![0.0, 90.0], v: vec![1.0, 3.0, 5.0, 7.0], rv: Vec::new(),
            hit: vec![0.5, 1.0, 1.5, 2.0], mean: vec![2.0, 6.0], lut: Vec::new(), lut_mean: Vec::new(), inv_aspect_step: 0.0, aspect_max: 0.0, done: true, at: 0.0, buckets: 4 };
        c.resample();
        assert_eq!(c.at(1500.0, 45.0), 4.0);
        assert_eq!(c.at(500.0, 0.0), 1.0);
        assert_eq!(c.at(9000.0, 90.0), 7.0);
        assert_eq!(c.mean_at(1500.0), 4.0);
        assert_eq!(c.hit_at(1500.0, 45.0), 1.25);
    }
}
