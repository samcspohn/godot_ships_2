use godot::prelude::*;
use std::collections::{HashMap, VecDeque};

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::nav::sail_table::NO_NEIGHBOUR;
use crate::nav::visibility::VisibilityGrid;

use super::field::Layout;
use super::snapshot::{ShipState, Snapshot};

const SAMPLE_S: f64 = 1.0;
const HISTORY_S: f64 = 20.0;
pub const FORECAST_S: f32 = 60.0;
/// EnemyPresumption ADVANCE_SPEED and RADIUS_GROWTH: half flank.
const ADVANCE_SHARE: f32 = 0.5;
const GROWTH_SHARE: f32 = 0.5;
/// EnemyPresumption.ENGAGEMENT_GAP: the march stops half of what the spawn gap leaves beyond this.
const ENGAGEMENT_GAP_M: f32 = 16000.0;
pub const RADIUS_MIN_M: f32 = 1500.0;
const RADIUS_MAX_M: f32 = 9000.0;
const SPREAD_MAX_M: f32 = 2500.0;
/// A shot this recent places an unseen shooter where it is now (v4 note_gunfire).
const GUNFIRE_FIX_S: f64 = 1.0;
/// Water this near one of our ships with nothing spotted is presumed empty of the never-seen.
const SEARCH_M: f32 = 8000.0;
const SYM_SAMPLES: i32 = 48;
const ROUTE_CLEARANCE_M: f32 = 100.0;
/// Steps back along a lost ship's march until it is on water.
const WATER_STEPS: i32 = 8;
/// v4 PRESUMED_THREAT_WEIGHT_MIN/MAX and _threat_contacts PRESUMED_CERTAINTY_MIN/MAX, by certainty.
const NEVER_W: (f32, f32) = (0.15, 0.6);
const LOST_W: (f32, f32) = (0.25, 0.85);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Know {
    Live,
    Lost,
    Never,
}

/// One enemy as the team believes it. `ship` is its row with pose and HP replaced by belief while unseen.
pub struct Track {
    pub ship: ShipState,
    pub know: Know,
    /// FORECAST_S on: along its course while seen, along its march while not.
    pub ahead: Vector2,
    pub spread: f32,
    pub certainty: f32,
    pub last_seen: f64,
    pub last_pos: Vector2,
    hist: VecDeque<(f64, Vector2)>,
    spawn: Vector2,
    /// Never seen: route points to the midline with the distance sailed to each.
    path: Vec<(Vector2, f32)>,
    /// Pushed out of searched water: stays there instead of marching.
    held: Option<Vector2>,
}

impl Track {
    /// Share of its value and fire the team prices: 1 while seen, else by certainty.
    pub fn weight(&self) -> f32 {
        let (lo, hi) = match self.know {
            Know::Live => return 1.0,
            Know::Lost => LOST_W,
            Know::Never => NEVER_W,
        };
        lo + (hi - lo) * self.certainty
    }

    pub fn pos(&self) -> Vector2 {
        self.ship.p2()
    }

    pub fn seen(&self) -> bool {
        self.know == Know::Live
    }

    /// Its priced fire on a ship at `p` per minute, from its mean (aspect-blind) dps at range.
    pub fn dps_at(&self, p: Vector2, mean_at: impl Fn(f32) -> f32) -> f32 {
        let d = self.pos().distance_to(p);
        if d > self.ship.gun_range { 0.0 } else { self.weight() * mean_at(d) }
    }

    fn along(&self, d: f32) -> Vector2 {
        let Some(&(last, total)) = self.path.last() else { return self.spawn };
        if d >= total {
            return last;
        }
        let i = self.path.partition_point(|&(_, s)| s <= d).max(1);
        let ((a, sa), (b, sb)) = (self.path[i - 1], self.path[i]);
        a.lerp(b, if sb > sa { (d - sa) / (sb - sa) } else { 1.0 })
    }

    /// Dead-reckoned from its last sighting on its last seen velocity.
    pub fn reckoned(&self, now: f64) -> Vector2 {
        if self.know == Know::Live { self.pos() } else { self.last_pos + self.seen_vel() * (now - self.last_seen).max(0.0) as f32 }
    }

    /// Over its last two sightings.
    pub fn seen_vel(&self) -> Vector2 {
        let mut it = self.hist.iter().rev();
        match (it.next(), it.next()) {
            (Some(&(t1, p1)), Some(&(t0, p0))) if t1 > t0 => (p1 - p0) / (t1 - t0) as f32,
            _ => Vector2::ZERO,
        }
    }
}

/// The map's symmetry between the spawns: a reflection over the midline, or a half turn about the centre.
#[derive(Default, Clone, Copy)]
struct Mirror {
    mid: Vector2,
    n: Vector2,
    turn: bool,
}

impl Mirror {
    fn point(&self, p: Vector2) -> Vector2 {
        if self.turn { self.mid * 2.0 - p } else { p - self.n * (2.0 * (p - self.mid).dot(self.n)) }
    }
}

/// Every enemy on the roster, always placed: seen now, lost and marched on from where it was seen, or never seen and
/// marched from its spawn. Bot code reads enemies only through this; the snapshot's enemy rows are read here alone.
#[derive(Default)]
pub struct EnemyService {
    tracks: Vec<Track>,
    index: HashMap<i64, usize>,
    pub enemy_spawn: Option<Vector2>,
    pub own_spawn: Option<Vector2>,
    mirror: Mirror,
    routed: bool,
    pub unrouted: usize,
    pub start: f64,
    axis: Vector2,
    max_advance: f32,
    pub seen_count: usize,
    identified: usize,
}

fn radius(unseen_s: f32, max_speed: f32) -> f32 {
    (RADIUS_MIN_M + unseen_s.max(0.0) * max_speed * GROWTH_SHARE).clamp(RADIUS_MIN_M, RADIUS_MAX_M)
}

fn certainty(r: f32) -> f32 {
    (1.0 - (r - RADIUS_MIN_M) / (RADIUS_MAX_M - RADIUS_MIN_M)).clamp(0.0, 1.0)
}

fn spread(r: f32) -> f32 {
    (r * 0.5).min(SPREAD_MAX_M)
}

impl EnemyService {
    /// Returns how many enemies became spotted this update. `water(p)`: open water a fleet can sail; `los(a, b)`: eyes at a see b.
    pub fn update(&mut self, now: f64, snap: &Snapshot, team: i32, water: &dyn Fn(Vector2) -> bool, los: &dyn Fn(Vector2, Vector2) -> bool) -> usize {
        if self.enemy_spawn.is_none() {
            self.open(now, snap, team, water);
        }
        let (mut fresh, mut seen, mut ident) = (0, 0, 0);
        let t = ((now - self.start) as f32).max(0.0);
        let allies: Vec<Vector2> = snap.allies_of(team).map(|a| a.p2()).collect();
        let (axis, max_advance, es) = (self.axis, self.max_advance, self.enemy_spawn);
        for e in snap.ships.iter().filter(|e| e.team != team) {
            let Some(&i) = self.index.get(&e.id) else { continue };
            let tr = &mut self.tracks[i];
            if !e.alive {
                tr.ship.alive = false;
                continue;
            }
            let fired = !e.seen && now - e.fired_at as f64 <= GUNFIRE_FIX_S;
            if e.seen || fired {
                ident += (tr.know == Know::Never) as usize;
                if e.seen {
                    seen += 1;
                    fresh += (tr.know != Know::Live) as usize;
                }
                tr.know = if e.seen { Know::Live } else { Know::Lost };
                tr.last_seen = now;
                tr.last_pos = e.p2();
                tr.held = None;
                if tr.hist.back().is_none_or(|&(t, _)| now - t >= SAMPLE_S) {
                    tr.hist.push_back((now, e.p2()));
                }
                while tr.hist.front().is_some_and(|&(t, _)| now - t > HISTORY_S) {
                    tr.hist.pop_front();
                }
                let hp = if e.seen { e.hp_frac } else { tr.ship.hp_frac };
                tr.ship = ShipState { hp_frac: hp, seen: e.seen, bloomed: e.seen && e.bloomed, ..*e };
                if !e.seen {
                    tr.ship.vel = Vector3::ZERO;
                    tr.ship.yaw_rate = 0.0;
                }
                let v = Vector2::new(e.vel.x, e.vel.z);
                tr.ahead = if e.seen { e.p2() + v * FORECAST_S } else { e.p2() };
                (tr.spread, tr.certainty) = (0.0, 1.0);
                continue;
            }
            if tr.know == Know::Live {
                tr.know = Know::Lost;
            }
            let (pos, ahead, unseen_s) = match tr.know {
                Know::Never => {
                    let sailed = t * e.max_speed;
                    match tr.held {
                        Some(h) => (h, h, t),
                        None => (tr.along(sailed), tr.along(sailed + e.max_speed * FORECAST_S), t),
                    }
                }
                _ => {
                    let u = (now - tr.last_seen) as f32;
                    match tr.held {
                        Some(h) => (h, h, u),
                        None => {
                            let at = |s: f32| march(tr.last_pos, es, axis, max_advance, s * e.max_speed * ADVANCE_SHARE, water);
                            (at(u), at(u + FORECAST_S), u)
                        }
                    }
                }
            };
            let never = tr.know == Know::Never;
            let search = if never { SEARCH_M } else { SEARCH_M.min(e.conceal) };
            let mut pos = pos;
            let mut pushed = false;
            for &a in &allies {
                let off = pos - a;
                let d = off.length();
                if d < search && (never || los(a, pos)) {
                    pos = a + if d > 1.0 { off / d } else { axis } * search;
                    pushed = true;
                }
            }
            if pushed {
                tr.held = Some(pos);
            }
            let ahead = if pushed { pos } else { ahead };
            let r = radius(unseen_s, e.max_speed);
            (tr.spread, tr.certainty) = (spread(r), certainty(r));
            let step = ahead - pos;
            let vel = if step.length() > 1.0 { step / FORECAST_S } else { Vector2::ZERO };
            let rot = if tr.know == Know::Never && vel.length() > 0.1 { (-vel.x).atan2(-vel.y) } else { tr.ship.rot };
            let hp = if tr.know == Know::Never { 1.0 } else { tr.ship.hp_frac };
            tr.ship = ShipState { pos: Vector3::new(pos.x, e.pos.y, pos.y), vel: Vector3::new(vel.x, 0.0, vel.y), rot, yaw_rate: 0.0,
                hp_frac: hp, seen: false, bloomed: false, ..*e };
            tr.ahead = ahead;
        }
        self.seen_count = seen;
        self.identified += ident;
        fresh
    }

    /// First sight of the roster: the spawns, the map's symmetry, and each enemy's spawn as the mirror of the ally of its
    /// class nearest where it starts.
    fn open(&mut self, now: f64, snap: &Snapshot, team: i32, water: &dyn Fn(Vector2) -> bool) {
        self.enemy_spawn = centroid(snap.enemies_of(team).map(|e| e.p2()));
        self.own_spawn = centroid(snap.allies_of(team).map(|e| e.p2()));
        let (Some(es), Some(os)) = (self.enemy_spawn, self.own_spawn) else { return };
        self.start = now;
        let dir = (os - es).normalized_or_zero();
        self.axis = dir;
        self.max_advance = ((es.distance_to(os) - ENGAGEMENT_GAP_M) * 0.5).max(0.0);
        let mid = (es + os) * 0.5;
        let fit = |m: Mirror| -> f32 {
            snap.enemies_of(team).map(|e| snap.allies_of(team).map(|a| m.point(a.p2()).distance_to(e.p2())).fold(f32::INFINITY, f32::min)).sum()
        };
        let half = es.distance_to(os);
        let agree = |m: Mirror| -> i32 {
            let mut n = 0;
            for i in 0..SYM_SAMPLES {
                for j in 0..SYM_SAMPLES {
                    let p = mid + Vector2::new(i as f32, j as f32) * (2.0 * half / (SYM_SAMPLES - 1) as f32) - Vector2::new(half, half);
                    n += (water(p) == water(m.point(p))) as i32;
                }
            }
            n
        };
        let (flip, turn) = (Mirror { mid, n: dir, turn: false }, Mirror { mid, n: dir, turn: true });
        let (at, af) = (agree(turn), agree(flip));
        self.mirror = if at > af || at == af && fit(turn) < fit(flip) { turn } else { flip };
        godot_print!("bot5 team {} presumes a {} mirror (water agrees {}/{} half turn, {}/{} reflection; spawn fit {:.0} / {:.0} m)", team,
            if self.mirror.turn { "half-turn" } else { "reflected" }, at, SYM_SAMPLES * SYM_SAMPLES, af, SYM_SAMPLES * SYM_SAMPLES, fit(turn), fit(flip));
        let slots: Vec<(Vector2, super::snapshot::HullClass)> = snap.allies_of(team).map(|a| (self.mirror.point(a.p2()), a.class)).collect();
        let mut used = vec![0u32; slots.len()];
        for e in snap.ships.iter().filter(|e| e.team != team) {
            let key = |j: usize| (slots[j].1 != e.class, used[j], slots[j].0.distance_to(e.p2()));
            let spawn = (0..slots.len()).min_by(|&a, &b| key(a).partial_cmp(&key(b)).unwrap()).map_or(es, |j| {
                used[j] += 1;
                slots[j].0
            });
            self.index.insert(e.id, self.tracks.len());
            self.tracks.push(Track { ship: ShipState { pos: Vector3::new(spawn.x, e.pos.y, spawn.y), vel: Vector3::ZERO, hp_frac: 1.0, seen: false,
                    bloomed: false, ..*e },
                know: Know::Never, ahead: spawn, spread: spread(RADIUS_MIN_M), certainty: 1.0, last_seen: f64::NEG_INFINITY, last_pos: spawn,
                hist: VecDeque::new(), spawn, path: Vec::new(), held: None });
        }
    }

    /// Once the grid is up: each never-seen enemy's shortest water route from its spawn to the midline.
    pub fn route(&mut self, lay: &Layout, vis: &VisibilityGrid) {
        if self.routed || self.tracks.is_empty() {
            return;
        }
        self.routed = true;
        let m = self.mirror;
        let side = |p: Vector2| (p - m.mid).dot(m.n);
        let n = vis.centres.len();
        let (mut dist, mut prev) = (vec![f32::INFINITY; n], vec![NO_NEIGHBOUR; n]);
        let mut heap = BinaryHeap::new();
        for r in self.tracks.iter_mut() {
            let Some(s) = vis.cell_of(r.spawn) else {
                self.unrouted += 1;
                continue;
            };
            let from = side(r.spawn).signum();
            dist.fill(f32::INFINITY);
            prev.fill(NO_NEIGHBOUR);
            heap.clear();
            dist[s] = 0.0;
            heap.push(Reverse((0u32, s)));
            let mut end = None;
            while let Some(Reverse((bits, k))) = heap.pop() {
                let d = f32::from_bits(bits);
                if d > dist[k] {
                    continue;
                }
                if side(vis.centres[k]) * from <= 0.0 {
                    end = Some(k);
                    break;
                }
                for &j in &lay.adj[k] {
                    if j == NO_NEIGHBOUR || vis.sdf_c[j as usize] < ROUTE_CLEARANCE_M {
                        continue;
                    }
                    let j = j as usize;
                    let nd = d + vis.centres[k].distance_to(vis.centres[j]);
                    if nd < dist[j] {
                        dist[j] = nd;
                        prev[j] = k as u32;
                        heap.push(Reverse((nd.to_bits(), j)));
                    }
                }
            }
            let Some(mut k) = end else {
                self.unrouted += 1;
                continue;
            };
            let mut cells = vec![k];
            while prev[k] != NO_NEIGHBOUR {
                k = prev[k] as usize;
                cells.push(k);
            }
            let mut path = vec![(r.spawn, 0.0)];
            for &c in cells.iter().rev().skip(1) {
                let (p, (q, d)) = (vis.centres[c], *path.last().unwrap());
                path.push((p, d + q.distance_to(p)));
            }
            r.path = path;
        }
        let eta: Vec<String> = self.tracks.iter().map(|r| format!("{:?} {:.0}s", r.ship.class, r.path.last().map_or(0.0, |p| p.1) / r.ship.max_speed.max(1.0))).collect();
        godot_print!("bot5 presumed routes to the midline: {}", eta.join(", "));
    }

    /// Every enemy still afloat.
    pub fn tracks(&self) -> impl Iterator<Item = &Track> {
        self.tracks.iter().filter(|t| t.ship.alive)
    }

    pub fn track(&self, id: i64) -> Option<&Track> {
        self.index.get(&id).map(|&i| &self.tracks[i]).filter(|t| t.ship.alive)
    }

    /// Its believed row; seen enemies' rows are the true one.
    pub fn ship(&self, id: i64) -> Option<&ShipState> {
        self.track(id).map(|t| &t.ship)
    }

    /// Spotted now.
    pub fn live(&self) -> impl Iterator<Item = &ShipState> {
        self.tracks().filter(|t| t.know == Know::Live).map(|t| &t.ship)
    }

    pub fn live_ship(&self, id: i64) -> Option<&ShipState> {
        self.ship(id).filter(|s| s.seen)
    }

    /// Some enemy has been seen.
    pub fn any_identified(&self) -> bool {
        self.identified > 0
    }

    /// Where the team believed `id` was `delay` seconds ago: a seen ship's sighting by then, else where it is believed now.
    pub fn pos_at(&self, id: i64, now: f64, delay: f64) -> Option<Vector2> {
        let t = self.track(id)?;
        if delay <= 0.0 || t.know == Know::Never || t.last_seen <= now - delay {
            return Some(t.pos());
        }
        let at = now - delay;
        Some(t.hist.iter().rev().find(|&&(s, _)| s <= at).map_or(t.pos(), |&(_, p)| p))
    }

    pub fn len(&self) -> usize {
        self.tracks().count()
    }
}

/// v4 EnemyPresumption._advance from `from`: `dist` along the spawn axis, never past the stop line, stepped back onto water.
fn march(from: Vector2, enemy_spawn: Option<Vector2>, axis: Vector2, max_advance: f32, dist: f32, water: &dyn Fn(Vector2) -> bool) -> Vector2 {
    let Some(es) = enemy_spawn else { return from };
    let left = (max_advance - (from - es).dot(axis)).max(0.0);
    let d = dist.min(left);
    (0..=WATER_STEPS).map(|k| from + axis * d * (1.0 - k as f32 / WATER_STEPS as f32)).find(|&p| water(p)).unwrap_or(from)
}

fn centroid(it: impl Iterator<Item = Vector2>) -> Option<Vector2> {
    let (mut s, mut n) = (Vector2::ZERO, 0.0);
    for p in it {
        s += p;
        n += 1.0;
    }
    (n > 0.0).then(|| s / n)
}
