//! v4 SkillStance duel.

use godot::prelude::*;
use std::collections::HashMap;
use std::f32::consts::PI;

use crate::combat::stance::{bearing_mask_of, nearest_bearing_of, track_masks_of};
use crate::combat::stance_sec::{add as sec_add, SecCache, JOB_STRIDE};
use crate::nav::navigator::hull::{rudder_to_heading, Hull, PHYSICS_DT};
use crate::nav::reach::ReachField;
use crate::nav::types::ShipParams;
use crate::projectile::manager::ProjectileManager;

use super::snapshot::ShipState;
use super::stance::{bearing, wrap, Shooter};
use super::station::Fire;
use super::trade;

/// Spread of a cumulative damage forecast over its mean: salvo and citadel variance.
const SURVIVE_CV: f32 = 0.3;
pub const WINDOW_S: f32 = 60.0;
const DT: f32 = 1.0;
const ANGLE: f32 = 20.0 * PI / 180.0;
const HOLD_MIN_S: f64 = 3.0;
const LETHAL_SPREAD: f32 = 2.0;
const REVERSE_OFF_MAX: f32 = 30.0 * PI / 180.0;
/// v4 DODGE_AT_SPEED: share of incoming fire full speed spoils.
const AT_SPEED: f32 = 0.2;
const CLEAR_AHEAD_TURNS: f32 = 1.5;
const CLEAR_AHEAD_MIN_M: f32 = 800.0;
const SWUNG: f32 = 3.0 * PI / 180.0;
const GUN_PRICE_S: f32 = 60.0;
const UTURN_DONE: f32 = 10.0 * PI / 180.0;
/// A turn that brings an idle turret round is held until it trains: repriced mid-swing it was flip-flopping back.
const TRAIN_HOLD_MAX_S: f32 = 15.0;
/// v4 DamageExpectation.DARK_TAKEN by our class (BB, CA, DD): unspotted shooters' weight.
pub const DARK_TAKEN: [f32; 3] = [0.26, 0.16, 0.14];

#[derive(Clone, Copy, Debug)]
struct Opt {
    name: &'static str,
    h: f32,
    throttle: f32,
    then: Option<f32>,
    after_s: f32,
    /// Bow held this far off the target's bearing each step instead of a fixed `h`.
    track: Option<f32>,
}

#[derive(Clone, Copy, Debug)]
pub struct Duel {
    pub target: i64,
    pub name: &'static str,
    pub h: f32,
    pub throttle: f32,
    pub then: Option<f32>,
    pub turn_at: f64,
    pub until: f64,
    pub wins: bool,
    pub track: Option<f32>,
}

impl Duel {
    pub fn helm(&mut self, now: f64, my: Vector2, tp: Vector2) -> Option<(f32, f32)> {
        if self.name == "lie" {
            return None;
        }
        if let Some(off) = self.track {
            self.h = wrap(bearing(my, tp) + off);
        }
        if let Some(t) = self.then.filter(|_| now >= self.turn_at) {
            self.h = t;
            self.then = None;
        }
        Some((self.h, self.throttle))
    }

    pub fn dueling(&self) -> bool {
        self.name != "lie" && self.wins
    }
}

pub fn counter(name: &str) -> &'static str {
    match name {
        "bow-in" => "duel_bow_in",
        "bow-on" => "duel_bow_on",
        "stern-in" => "duel_stern_in",
        "stern-on" => "duel_stern_on",
        "broadside" => "duel_broadside",
        "stop" => "duel_stop",
        "reverse" => "duel_reverse",
        "torp-out" => "duel_torp_out",
        "turn-out" => "duel_turn_out",
        _ => "duel_lie",
    }
}

#[derive(Clone, Copy)]
struct Pt {
    pos: Vector2,
    hdg: f32,
    speed: f32,
}

pub struct Ctx<'a> {
    pub who: &'a str,
    /// The target's hull, sailed for its replies.
    pub t_hull: &'a ShipParams,
    pub bear: &'a HashMap<i64, Vec<f32>>,
    pub me: &'a ShipState,
    pub t: &'a ShipState,
    pub p: &'a ShipParams,
    pub h0: Hull,
    pub guns: &'a [Option<Gd<Node3D>>],
    pub traverse: f32,
    /// Seconds until each gun loads; INF disabled.
    pub ready: Vec<f32>,
    pub reload: f32,
    pub guns_free: bool,
    pub fire: Option<Fire<'a>>,
    pub tubes: &'a [Option<Gd<Node3D>>],
    pub tube_traverse: f32,
    pub tube_ready: Vec<f32>,
    pub shooters: &'a [Shooter<'a>],
    /// Some enemy sees a point: only there do shooters' mains land.
    pub seen: &'a dyn Fn(Vector2) -> bool,
    /// Bystanders may make a track lethal, not only the target.
    pub all_lethal: bool,
    /// stance_sec jobs: ours on the target first (mode 1), then each enemy's on us (mode 0).
    pub sec_jobs: Vec<f64>,
    pub n_out_jobs: usize,
    pub field: Option<&'a ReachField>,
    pub team: i32,
    pub hp: f32,
    /// Section HP left, PointTable.SAT_SECTIONS order: the target's, ours.
    pub t_pools: [f32; 4],
    pub my_pools: [f32; 4],
    pub sdf: &'a dyn Fn(Vector2) -> f32,
    pub clearance: f32,
    /// The navigator's heading-goal test at a pose (pos, heading, astern).
    pub run_clear: &'a dyn Fn(Vector2, f32, bool) -> bool,
}

pub struct Priced {
    pub name: &'static str,
    pub h: f32,
    pub dealt: f32,
    pub taken: f32,
    pub kill_s: f32,
    pub lethal: bool,
    pub score: f32,
}

fn power(throttle: f32) -> f32 {
    if throttle < 0.0 { -0.5 } else { throttle }
}

/// With `cut`, None when land lies within the clear-ahead reach past a swing's end (v4 StanceSim.cut).
fn sail(c: &Ctx, o: &Opt, horizon: f32, cut: bool, tpos: &[Vector2]) -> Option<Vec<Pt>> {
    let bow = if o.throttle == 0.0 { c.h0.heading } else { o.h };
    let pw = power(o.throttle);
    let reach = (c.p.turning_circle_radius * CLEAR_AHEAD_TURNS).max(CLEAR_AHEAD_MIN_M);
    let n = (horizon / DT).round() as usize;
    let per = (DT / PHYSICS_DT).round() as usize;
    let mut h = c.h0;
    let mut out = Vec::with_capacity(n);
    let (mut swung, mut after, mut turned) = (false, 0.0f32, false);
    for k in 0..n {
        let prev = h.pos;
        let t = k as f32 * DT;
        let want = match o.then {
            Some(x) if t >= o.after_s => {
                if !turned {
                    (turned, swung, after) = (true, false, 0.0);
                }
                x
            }
            _ => match o.track {
                Some(off) => wrap(bearing(h.pos, tpos[k.min(tpos.len() - 1)]) + off),
                None => bow,
            },
        };
        for _ in 0..per {
            h.step(c.p, rudder_to_heading(&h, c.p, want, pw < 0.0), pw, PHYSICS_DT);
        }
        swung |= wrap(h.heading - want).abs() <= SWUNG;
        if swung {
            after += h.pos.distance_to(prev);
        }
        if cut && after <= reach && (c.sdf)(h.pos) < c.clearance {
            return None;
        }
        out.push(Pt { pos: h.pos, hdg: h.heading, speed: h.speed() });
    }
    if cut && !(c.run_clear)(h.pos, h.heading, pw < 0.0) {
        return None;
    }
    Some(out)
}

fn targets(c: &Ctx, n: usize) -> Vec<Vector2> {
    let (t0, tv) = (c.t.p2(), Vector2::new(c.t.vel.x, c.t.vel.z));
    (0..n).map(|k| t0 + tv * ((k + 1) as f32 * DT)).collect()
}

/// The target's replies to our track: (name, its bow off its bearing to us; None holds its heading).
fn replies(c: &Ctx) -> [(&'static str, Option<f32>); 4] {
    let s = wrap(c.t.heading() - bearing(c.t.p2(), c.h0.pos));
    let side = if s != 0.0 { s.signum() } else { 1.0 };
    [("hold", None), ("bow-on", Some(0.0)), ("bow-in", Some(side * ANGLE)), ("guns", Some(side * c.t.guns_bear.to_radians()))]
}

fn foe_sail(c: &Ctx, off: Option<f32>, ours: &[Pt]) -> Vec<Pt> {
    let p = c.t_hull;
    let spd = c.t.speed();
    let pw = power(if spd < -0.5 { -1.0 } else { 1.0 });
    let mut h = Hull { pos: c.t.p2(), vel: Vector2::new(c.t.vel.x, c.t.vel.z), heading: c.t.heading(), yaw: c.t.yaw_rate, rudder: 0.0,
        power: (spd / p.max_speed.max(1.0)).clamp(-1.0, 1.0) };
    let hold = h.heading;
    let per = (DT / PHYSICS_DT).round() as usize;
    ours.iter().map(|q| {
        let want = off.map_or(hold, |o| wrap(bearing(h.pos, q.pos) + o));
        for _ in 0..per {
            h.step(p, rudder_to_heading(&h, p, want, pw < 0.0), pw, PHYSICS_DT);
        }
        Pt { pos: h.pos, hdg: h.heading, speed: h.speed() }
    }).collect()
}

/// Per step, the secondaries' share of the sum, and main turret volleys.
fn dealt(c: &Ctx, track: &[Pt], foe: &[Pt], cache: &mut SecCache, pm: &ProjectileManager, missing: &mut bool) -> (Vec<f32>, f32, f32) {
    let n = track.len();
    let pos: Vec<Vector2> = track.iter().map(|q| q.pos).collect();
    let hdgs: Vec<f32> = track.iter().map(|q| q.hdg).collect();
    let tpos: Vec<Vector2> = foe.iter().map(|q| q.pos).collect();
    let tpos = &tpos[..];
    let mut out = vec![0.0f32; n];
    let mut vols = 0.0;
    if let Some(f) = c.fire.as_ref().filter(|_| c.guns_free) {
        let masks = track_masks_of(c.guns, c.h0.pos, c.h0.heading, &pos, &hdgs, tpos, c.traverse, DT);
        let per_gun = c.me.barrels / c.ready.len().max(1) as f32;
        let mut ready = c.ready.clone();
        let mut pools = c.t_pools;
        for k in 0..n.min(masks.len()) {
            let time = (k + 1) as f32 * DT;
            let d = pos[k].distance_to(tpos[k]);
            if d > c.me.gun_range || masks[k] == 0 {
                continue;
            }
            let mut fired = 0.0;
            for (i, r) in ready.iter_mut().enumerate() {
                if *r <= time && masks[k] & (1 << i) != 0 {
                    fired += 1.0;
                    *r = time + c.reload;
                }
            }
            if fired > 0.0 {
                let aspect = wrap(bearing(tpos[k], pos[k]) - foe[k].hdg).abs().to_degrees();
                let (v, draw) = f.salvo(d, aspect, &pools, fired * per_gun);
                out[k] += v;
                vols += fired;
                for (p, x) in pools.iter_mut().zip(draw) {
                    *p -= x;
                }
            }
        }
    }
    if !c.tubes.is_empty() {
        let masks = track_masks_of(c.tubes, c.h0.pos, c.h0.heading, &pos, &hdgs, tpos, c.tube_traverse, DT);
        let mut ready = c.tube_ready.clone();
        for k in 0..n.min(masks.len()) {
            let time = (k + 1) as f32 * DT;
            let d = pos[k].distance_to(tpos[k]);
            if d > c.me.torp_range || masks[k] == 0 {
                continue;
            }
            let land = k + (d / c.me.torp_speed.max(1.0) / DT) as usize;
            let per = trade::torp_salvo(c.me, c.t, d);
            for (i, r) in ready.iter_mut().enumerate() {
                if *r <= time && masks[k] & (1 << i) != 0 {
                    *r = time + c.me.torp_reload;
                    if land < n {
                        out[land] += per;
                    }
                }
            }
        }
    }
    let before: f32 = out.iter().sum();
    if c.n_out_jobs > 0 {
        let flat = flat(track);
        if !sec_add(cache, pm, &flat, &c.sec_jobs[..c.n_out_jobs * JOB_STRIDE], c.field, c.team, DT as f64, &mut out).is_empty() {
            *missing = true;
        }
    }
    let sec = out.iter().sum::<f32>() - before;
    (out, sec, vols)
}

fn flat(track: &[Pt]) -> Vec<f64> {
    track.iter().flat_map(|q| [q.pos.x as f64, q.pos.y as f64, q.hdg as f64, q.speed as f64]).collect()
}

pub const BEAR_STEP_DEG: f32 = 5.0;

/// Share of `id`'s main guns bearing `off` degrees off its bow.
fn guns_on(prof: &[f32], off: f32) -> f32 {
    let x = (off.abs().min(180.0) / BEAR_STEP_DEG).min((prof.len() - 1) as f32);
    let (i, f) = (x as usize, x.fract());
    prof[i] * (1.0 - f) + prof[(i + 1).min(prof.len() - 1)] * f
}

/// Damage taken turning our bow away from the target until the turn is done, under the target's worst reply.
/// None while a secondary table is unanswered.
pub fn uturn_taken(c: &Ctx, cache: &mut SecCache, pm: &ProjectileManager) -> Option<f32> {
    let away = wrap(bearing(c.h0.pos, c.t.p2()) + PI);
    let o = Opt { name: "u-turn", h: away, throttle: 1.0, then: None, after_s: 0.0, track: None };
    let track = sail(c, &o, WINDOW_S, false, &[])?;
    let done = track.iter().position(|q| wrap(q.hdg - away).abs() <= UTURN_DONE).map_or(track.len(), |k| k + 1);
    worst_taken(c, &track, done, cache, pm)
}

/// Damage taken over the window holding the stance's heading and gear, under the target's worst reply.
pub fn lie_taken(c: &Ctx, lie: (f32, f32), cache: &mut SecCache, pm: &ProjectileManager) -> Option<f32> {
    let track = sail(c, &Opt { name: "lie", h: lie.0, throttle: lie.1, then: None, after_s: 0.0, track: None }, WINDOW_S, false, &[])?;
    worst_taken(c, &track, track.len(), cache, pm)
}

fn worst_taken(c: &Ctx, track: &[Pt], steps: usize, cache: &mut SecCache, pm: &ProjectileManager) -> Option<f32> {
    let mut worst = 0.0f32;
    for (_, off) in replies(c) {
        let foe = foe_sail(c, off, track);
        let mut missing = false;
        let (v, _) = taken(c, track, &foe, cache, pm, &mut missing);
        if missing {
            return None;
        }
        worst = worst.max(v.iter().take(steps).sum());
    }
    Some(worst)
}

fn taken(c: &Ctx, track: &[Pt], foe: &[Pt], cache: &mut SecCache, pm: &ProjectileManager, missing: &mut bool) -> (Vec<f32>, f32) {
    let n = track.len();
    let end = n as f32 * DT;
    let vmax = c.p.max_speed.max(1.0);
    let mut out = vec![0.0f32; n];
    let at = |s: f32| ((s / DT) as usize).min(n - 1);
    let dark_w = DARK_TAKEN[(c.me.class as usize).min(2)];
    let mut salvos: Vec<(f32, &Shooter)> = Vec::new();
    for g in c.shooters.iter().filter(|g| g.reload > 0.0) {
        let mut s = g.next.max(0.0);
        while s < end {
            salvos.push((s, g));
            s += g.reload;
        }
    }
    salvos.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut pools = c.my_pools;
    for (s, g) in salvos {
        let q = track[at(s)];
        let (gp, gh) = if g.id == c.t.id { (foe[at(s)].pos, foe[at(s)].hdg) } else { (g.at + g.vel * s, g.hdg) };
        if !(g.lands)(q.pos) || !(c.seen)(q.pos) {
            continue;
        }
        let w = if g.dark { dark_w } else { 1.0 } * (1.0 - AT_SPEED * q.speed.abs() / vmax);
        let d = q.pos.distance_to(gp);
        let a = wrap(bearing(q.pos, gp) - q.hdg).abs().to_degrees();
        let share = guns_on(&c.bear[&g.id], wrap(bearing(gp, q.pos) - gh).to_degrees());
        match &g.salvo {
            Some(sv) => {
                let (v, draw) = sv(d, a, &pools, share, s < g.next.max(0.0) + 0.5 * g.reload);
                out[at(s)] += w * v;
                for (p, x) in pools.iter_mut().zip(draw) {
                    *p -= w * x;
                }
            }
            None => out[at(s)] += w * share * (g.alpha)(d, a),
        }
    }
    for g in c.shooters {
        let w = if g.dark { dark_w } else { 1.0 };
        if let Some((s, bow, side)) = g.torp.filter(|t| t.0 < end) {
            let q = track[at(s)];
            out[at(s)] += w * (bow + (side - bow) * wrap(bearing(q.pos, g.at) - q.hdg).sin().abs());
        }
    }
    let before: f32 = out.iter().sum();
    if c.sec_jobs.len() > c.n_out_jobs * JOB_STRIDE {
        let jobs = &c.sec_jobs[c.n_out_jobs * JOB_STRIDE..];
        if !sec_add(cache, pm, &flat(track), jobs, c.field, c.team, DT as f64, &mut out).is_empty() {
            *missing = true;
        }
    }
    let sec = out.iter().sum::<f32>() - before;
    (out, sec)
}

fn lethal(c: &Ctx, track: &[Pt]) -> bool {
    let n = track.len();
    let tp = targets(c, n);
    c.shooters.iter().filter(|g| g.reload > 0.0 && (c.all_lethal || g.id == c.t.id)).any(|g| {
        let mut s = g.next.max(0.0);
        while s < n as f32 * DT {
            let k = ((s / DT) as usize).min(n - 1);
            let q = track[k];
            let gp = if g.id == c.t.id { tp[k] } else { g.at + g.vel * s };
            let a = wrap(bearing(q.pos, gp) - q.hdg).abs().to_degrees();
            if (g.lands)(q.pos) && (c.seen)(q.pos) && (g.raw)(q.pos.distance_to(gp), a) * LETHAL_SPREAD >= c.hp {
                return true;
            }
            s += g.reload;
        }
        false
    })
}

/// [score, dealt, taken, kill_s, die_s, dealt by secondaries, taken from secondaries, our main volleys]; dealt and taken unweighted.
type Score = [f32; 8];

fn score(c: &Ctx, track: &[Pt], foe: &[Pt], cache: &mut SecCache, pm: &ProjectileManager) -> Option<Score> {
    let n = track.len();
    let mut missing = false;
    let (d, d_sec, vols) = dealt(c, track, foe, cache, pm, &mut missing);
    let (tk, t_sec) = taken(c, track, foe, cache, pm, &mut missing);
    if missing {
        return None;
    }
    let hp_t = (c.t.hp_frac * c.t.hp_max).max(1.0);
    let hp = c.hp.max(1.0);
    let (mut o, mut inn, mut kill_s, mut die_s) = (0.0f32, 0.0f32, f32::INFINITY, f32::INFINITY);
    for k in 0..n {
        // Fire counts while both ships are afloat: a dead shooter deals nothing, a dead target takes nothing.
        let both = alive(o, hp_t) * alive(inn, hp);
        o += d[k] * both;
        inn += tk[k] * both;
        let s = (k + 1) as f32 * DT;
        if kill_s.is_infinite() && alive(o, hp_t) < 0.5 {
            kill_s = s;
        }
        if die_s.is_infinite() && alive(inn, hp) < 0.5 {
            die_s = s;
        }
    }
    let (ds, ts) = (o / hp_t, inn / hp);
    Some([ds - ts, d.iter().sum(), tk.iter().sum(), kill_s, die_s, d_sec, t_sec, vols])
}

/// Chance a ship with `hp` is afloat after a forecast of `dmg`, the forecast spread SURVIVE_CV of itself.
fn alive(dmg: f32, hp: f32) -> f32 {
    if dmg <= 0.0 {
        return 1.0;
    }
    let z = (dmg - hp) / (SURVIVE_CV * dmg) * std::f32::consts::FRAC_1_SQRT_2;
    0.5 * erfc(z)
}

/// Abramowitz-Stegun 7.1.26.
fn erfc(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let y = t * (0.254_829_6 + t * (-0.284_496_7 + t * (1.421_413_7 + t * (-1.453_152 + t * 1.061_405_4)))) * (-x * x).exp();
    if x >= 0.0 { y } else { 2.0 - y }
}

/// Every option dies in the window: the one taking least over it lives longest.
fn pick(priced: &[(usize, Score)]) -> Option<(usize, Score)> {
    if !priced.is_empty() && priced.iter().all(|(_, r)| r[4].is_finite()) {
        return priced.iter().min_by(|a, b| a.1[2].total_cmp(&b.1[2])).copied();
    }
    priced.iter().max_by(|a, b| a.1[0].total_cmp(&b.1[0])).copied()
}

/// Seconds until the last turret not bearing now trains on `track`; None when none does within it.
fn train_s(c: &Ctx, track: &[Pt]) -> Option<f32> {
    let tp = c.t.p2();
    let bears = bearing_mask_of(c.guns, tp, c.h0.heading, c.h0.heading);
    let idle: Vec<usize> = (0..c.guns.len()).filter(|&i| c.ready.get(i).is_some_and(|r| r.is_finite()) && !bears[i]).collect();
    let tpos = targets(c, track.len());
    let pos: Vec<Vector2> = track.iter().map(|q| q.pos).collect();
    let hdgs: Vec<f32> = track.iter().map(|q| q.hdg).collect();
    let masks = track_masks_of(c.guns, c.h0.pos, c.h0.heading, &pos, &hdgs, &tpos, c.traverse, DT);
    idle.iter().filter_map(|&i| masks.iter().position(|m| m & (1 << i) != 0).map(|k| (k + 1) as f32 * DT)).reduce(f32::max)
}

fn gun_pick(c: &Ctx, base: f32, throttle: f32) -> Option<(f32, f32)> {
    let tp = c.t.p2();
    let (h0, h1) = nearest_bearing_of(c.guns, tp, c.h0.heading, base, true)?;
    let bears = bearing_mask_of(c.guns, tp, c.h0.heading, base);
    let idle: Vec<usize> = (0..c.guns.len()).filter(|&i| c.ready.get(i).is_some_and(|r| r.is_finite()) && !bears[i]).collect();
    if idle.is_empty() {
        return None;
    }
    let (mut best, mut best_s) = (None::<f32>, f32::INFINITY);
    for h in [h0, h1] {
        let o = Opt { name: "", h, throttle: if throttle > 0.0 { throttle } else { 1.0 }, then: None, after_s: 0.0, track: None };
        let Some(track) = sail(c, &o, GUN_PRICE_S, false, &[]) else { continue };
        let tpos = targets(c, track.len());
        let pos: Vec<Vector2> = track.iter().map(|q| q.pos).collect();
        let hdgs: Vec<f32> = track.iter().map(|q| q.hdg).collect();
        let masks = track_masks_of(c.guns, c.h0.pos, c.h0.heading, &pos, &hdgs, &tpos, c.traverse, DT);
        let fire_s = idle.iter().map(|&i| {
            let trained = masks.iter().position(|m| m & (1 << i) != 0).map_or(f32::INFINITY, |k| (k + 1) as f32 * DT);
            trained.max(c.ready[i])
        }).fold(0.0, f32::max);
        let nearer = best.is_some_and(|b| wrap(h - c.h0.heading).abs() < wrap(b - c.h0.heading).abs());
        if fire_s < best_s - DT || (fire_s <= best_s + DT && best.is_some() && nearer) {
            best_s = best_s.min(fire_s);
            best = Some(h);
        }
    }
    best.map(|h| (h, best_s))
}

/// The duel is its own station: no progress toward the plan's, every heading open.
pub fn choose(c: &Ctx, lie: (f32, f32), force: Option<&str>, now: f64, cache: &mut SecCache, pm: &ProjectileManager, trace: bool)
        -> Result<(Duel, Priced), &'static str> {
    if c.shooters.iter().any(|g| c.bear.get(&g.id).is_none_or(|p| p.is_empty())) {
        return Err("duel_bear_missing");
    }
    let my = c.h0.pos;
    let hdg = c.h0.heading;
    let tp = c.t.p2();
    let to_t = bearing(my, tp);
    let away = wrap(to_t + PI);
    let d = my.distance_to(tp);
    let nearer = |p: Option<(f32, f32)>, want: f32| p.map(|(a, b)| if wrap(a - want).abs() <= wrap(b - want).abs() { a } else { b });
    let side = if wrap(hdg - to_t) != 0.0 { wrap(hdg - to_t).signum() } else { 1.0 };
    let opt = |name, h, throttle| Opt { name, h, throttle, then: None, after_s: 0.0, track: None };
    let tracked = |name, off: f32, throttle| Opt { track: Some(off), ..opt(name, wrap(to_t + off), throttle) };
    let mut opts = vec![
        tracked("bow-in", side * ANGLE, 1.0),
        tracked("bow-on", 0.0, 1.0),
        tracked("stern-in", side * (PI - ANGLE), 1.0),
        tracked("stern-on", PI, 1.0),
    ];
    if let Some(h) = nearer(nearest_bearing_of(c.guns, tp, hdg, hdg, true), hdg) {
        opts.push(tracked("broadside", wrap(h - to_t), 1.0));
    }
    opts.push(opt("stop", hdg, 0.0));
    if wrap(hdg - to_t).abs() <= REVERSE_OFF_MAX {
        opts.push(tracked("reverse", 0.0, -1.0));
    }
    if !c.tubes.is_empty() {
        if let Some(h) = nearer(nearest_bearing_of(c.tubes, tp, hdg, away, false), away) {
            opts.push(opt("torp-out", h, 1.0));
        }
    }
    if c.guns_free && d <= c.me.gun_range {
        if let Some((h, s)) = gun_pick(c, lie.0, lie.1).filter(|g| g.1 < WINDOW_S) {
            opts.push(Opt { name: "turn-out", h, throttle: 1.0, then: Some(lie.0), after_s: s, track: None });
        }
    }
    opts.push(opt("lie", lie.0, lie.1));
    if let Some(f) = force {
        opts.retain(|o| o.name == f);
        if opts.is_empty() {
            return Err("duel_force_none");
        }
    }
    if trace {
        godot_print!("DUEL5H t={:.0} {} off={:.0} rev_gate={} lie={:.0}/{:.1}", now, c.who, wrap(hdg - to_t).to_degrees(),
            wrap(hdg - to_t).abs() <= REVERSE_OFF_MAX, lie.0.to_degrees(), lie.1);
    }
    if trace {
        for g in c.shooters {
            let row: Vec<String> = [0.0f32, 10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 90.0, 120.0, 150.0, 180.0].iter()
                .map(|&a| format!("{a:.0}:{:.0}", (g.alpha)(g.at.distance_to(my), a))).collect();
            godot_print!("DUEL5A t={:.0} {} from={} {}", now, c.who, g.id, row.join(" "));
        }
    }
    let tpos = targets(c, (WINDOW_S / DT).round() as usize);
    let tracks: Vec<(Opt, Vec<Pt>, bool)> = opts.iter().filter_map(|o| sail(c, o, WINDOW_S, true, &tpos).map(|t| {
        let l = lethal(c, &t);
        (*o, t, l)
    })).collect();
    let safe = tracks.iter().any(|t| !t.2);
    let vmax = c.p.max_speed.max(1.0);
    let mut priced: Vec<(usize, Score)> = Vec::new();
    let mut worst_off: Vec<Option<f32>> = Vec::new();
    for (j, (o, track, l)) in tracks.iter().enumerate() {
        if safe && *l {
            continue;
        }
        // Minimax: the target answers each option with its reply worst for us.
        let mut worst: Option<(Score, &str, Option<f32>)> = None;
        let mut each = Vec::new();
        for (rn, off) in replies(c) {
            let foe = foe_sail(c, off, track);
            let r = score(c, track, &foe, cache, pm).ok_or("duel_sec_missing")?;
            if trace {
                each.push(format!("{rn}:{:.0}/{:.0}/{:.0}/{:.0}/{:.0}", r[1] - r[5], r[5], r[2] - r[6], r[6], r[7]));
            }
            if worst.is_none_or(|w| r[0] < w.0[0]) {
                worst = Some((r, rn, off));
            }
        }
        let (r, reply, roff) = worst.ok_or("duel_no_option")?;
        worst_off.push(roff);
        if trace {
            let bear = bearing_mask_of(c.guns, tp, hdg, o.h).iter().filter(|&&b| b).count();
            godot_print!("DUEL5 t={:.0} {} id={} off={:.0} bear={bear} reply={reply} {:?}>{:?} {} d={:.0} hdg={:.0} h={:.0} dealt={:.0} taken={:.0} kill={:.0}s die={:.0}s hp={:.0}/{:.0} lethal={} score={:.3} t_pools={:?} replies(main_out/sec_out/main_in/sec_in/vols)={}",
                now, c.who, c.me.id, wrap(o.h - to_t).to_degrees(), c.me.class, c.t.class, o.name, d, hdg.to_degrees(), o.h.to_degrees(), r[1], r[2], r[3], r[4], c.hp, c.t.hp_frac * c.t.hp_max, l, r[0], c.t_pools, each.join(" "));
        }
        priced.push((j, r));
    }
    let (j, r) = pick(&priced).ok_or("duel_no_option")?;
    if trace {
        let cut: Vec<&str> = opts.iter().filter(|o| !tracks.iter().any(|t| t.0.name == o.name)).map(|o| o.name).collect();
        godot_print!("DUEL5P t={:.2} {} id={} pick={} land_cut={:?}", now, c.who, c.me.id, tracks[j].0.name, cut);
        let k = priced.iter().position(|p| p.0 == j).unwrap_or(0);
        let track = &tracks[j].1;
        let foe = foe_sail(c, worst_off[k], track);
        let row: Vec<String> = [0usize, 4, 9, 19, 29, 44, 59].iter().filter(|&&i| i < track.len()).map(|&i| {
            let asp = wrap(bearing(foe[i].pos, track[i].pos) - foe[i].hdg).abs().to_degrees();
            let ours = wrap(bearing(track[i].pos, foe[i].pos) - track[i].hdg).abs().to_degrees();
            format!("{}:{:.0}/{:.0}/{:.0}/{:.1}", i + 1, asp, ours, track[i].pos.distance_to(foe[i].pos), foe[i].speed)
        }).collect();
        godot_print!("DUEL5F t={:.2} id={} pick={} reply_off={:?} t:foe_asp/our_off/d/foe_v={}", now, c.me.id, tracks[j].0.name,
            worst_off[k].map(|x| x.to_degrees().round()), row.join(" "));
    }
    let o = tracks[j].0;
    let next_gun = c.ready.iter().copied().filter(|r| r.is_finite()).fold(f32::INFINITY, f32::min);
    let next_gun = if next_gun.is_finite() { next_gun } else { c.reload };
    let turn_at = now + o.after_s as f64;
    let mut until = now + (next_gun.min(if o.after_s > 0.0 { o.after_s } else { f32::INFINITY }) as f64).max(HOLD_MIN_S);
    if o.then.is_some() {
        until = until.max(turn_at + HOLD_MIN_S);
    }
    if let Some(s) = train_s(c, &tracks[j].1).filter(|_| o.name != "lie") {
        until = until.max(now + s.min(TRAIN_HOLD_MAX_S) as f64);
    }
    if o.name != "lie" && o.throttle <= 0.0 {
        until = until.max(now + (c.h0.speed().max(0.0) / vmax * c.p.deceleration_time) as f64);
    }
    let duel = Duel { target: c.t.id, name: o.name, h: o.h, throttle: o.throttle, then: o.then, turn_at, until, wins: r[3] < r[4],
        track: o.track };
    Ok((duel, Priced { name: o.name, h: o.h, dealt: r[1], taken: r[2], kill_s: r[3], lethal: tracks[j].2, score: r[0] }))
}

#[cfg(test)]
mod tests {
    use super::alive;

    #[test]
    fn survival_curve() {
        assert_eq!(alive(0.0, 100.0), 1.0);
        assert!((alive(100.0, 100.0) - 0.5).abs() < 1e-3);
        assert!(alive(50.0, 100.0) > 0.99);
        assert!((alive(200.0, 100.0) - 0.048).abs() < 0.005);
    }
}
