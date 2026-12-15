use godot::prelude::*;
use std::collections::{HashMap, VecDeque};

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::nav::sail_table::NO_NEIGHBOUR;
use crate::nav::visibility::VisibilityGrid;

use super::field::Layout;
use super::params::Aptitude;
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
/// v4 Behavior.LKP_MAX_LEAD_AGE / LKP_TARGET_PRIORITY_MULT / GUNFIRE_TARGET_MULT.
pub const LKP_MAX_LEAD_AGE: f64 = 12.0;
pub const LKP_TARGET_MULT: f32 = 0.85;
pub const GUNFIRE_TARGET_MULT: f32 = 0.2;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContactSrc {
    None,
    Observed,
    Gunfire,
}

#[derive(Clone, Copy, Debug)]
pub struct ContactIn {
    pub pos: Vector3,
    pub vel: Vector2,
    pub rot: f32,
    pub time: f64,
    pub observed: bool,
    pub ghost: bool,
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
    last_y: f32,
    last_vel: Vector2,
    last_rot: f32,
    pub src: ContactSrc,
    pub ghost: bool,
    hist: VecDeque<(f64, Vector2)>,
    spawn: Vector2,
    /// Never seen: route points to the midline with the distance sailed to each.
    path: Vec<(Vector2, f32)>,
    /// Moved off searched water: stays there instead of marching.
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
        if self.know == Know::Live { self.pos() } else { self.last_pos + self.seen_vel() * (now - self.last_seen).clamp(0.0, LKP_MAX_LEAD_AGE) as f32 }
    }

    pub fn seen_vel(&self) -> Vector2 {
        if self.last_vel.length_squared() > 0.0 || self.src == ContactSrc::Gunfire {
            return self.last_vel;
        }
        let mut it = self.hist.iter().rev();
        match (it.next(), it.next()) {
            (Some(&(t1, p1)), Some(&(t0, p0))) if t1 > t0 => (p1 - p0) / (t1 - t0) as f32,
            _ => Vector2::ZERO,
        }
    }

    pub fn shootable(&self, now: f64, apt: Aptitude) -> Option<(ShipState, f32)> {
        if !self.ship.alive {
            return None;
        }
        if self.know == Know::Live {
            return Some((self.ship, 1.0));
        }
        if self.know != Know::Lost {
            return None;
        }
        let age = (now - self.last_seen).max(0.0);
        let mult = match self.src {
            ContactSrc::Observed if self.ghost || age <= apt.lkp_target_max_age() => LKP_TARGET_MULT,
            ContactSrc::Gunfire => {
                let w = apt.gunfire_lkp_max_age();
                if w > 0.0 && age <= w { GUNFIRE_TARGET_MULT } else { return None }
            }
            _ => return None,
        };
        let dr = self.last_pos + self.last_vel * age.min(LKP_MAX_LEAD_AGE) as f32;
        let ship = ShipState {
            pos: Vector3::new(dr.x, self.last_y, dr.y),
            vel: Vector3::new(self.last_vel.x, 0.0, self.last_vel.y),
            rot: self.last_rot,
            yaw_rate: 0.0,
            seen: false,
            bloomed: false,
            ..self.ship
        };
        Some((ship, mult))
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
    /// Set by the hub once the map's bounds are known.
    pub searched: Option<super::searched::Searched>,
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
    /// Returns how many enemies became spotted or newly sensor-pinged this update.
    pub fn update(&mut self, now: f64, snap: &Snapshot, contacts: &HashMap<i64, ContactIn>, team: i32,
            water: &dyn Fn(Vector2) -> bool, los: &dyn Fn(Vector2, Vector2) -> bool) -> usize {
        if self.enemy_spawn.is_none() {
            self.open(now, snap, team, water);
        }
        let (mut fresh, mut seen, mut ident) = (0, 0, 0);
        let t = ((now - self.start) as f32).max(0.0);
        if let Some(s) = self.searched.as_mut() {
            let friends: Vec<(Vector2, f32)> = snap.allies_of(team).map(|a| (a.p2(), a.force_spot)).collect();
            let reach = snap.enemies_of(team).map(|e| e.conceal).fold(0.0, f32::max);
            s.update(now, &friends, reach, los);
        }
        let (axis, max_advance, es) = (self.axis, self.max_advance, self.enemy_spawn);
        for e in snap.ships.iter().filter(|e| e.team != team) {
            let Some(&i) = self.index.get(&e.id) else { continue };
            let tr = &mut self.tracks[i];
            if !e.alive {
                tr.ship.alive = false;
                tr.ghost = false;
                continue;
            }
            if e.seen {
                ident += (tr.know == Know::Never) as usize;
                seen += 1;
                fresh += (tr.know != Know::Live) as usize;
                tr.know = Know::Live;
                tr.last_seen = now;
                tr.last_pos = e.p2();
                tr.last_y = e.pos.y;
                tr.last_vel = Vector2::new(e.vel.x, e.vel.z);
                tr.last_rot = e.rot;
                tr.src = ContactSrc::Observed;
                tr.ghost = false;
                tr.held = None;
                if tr.hist.back().is_none_or(|&(t, _)| now - t >= SAMPLE_S) {
                    tr.hist.push_back((now, e.p2()));
                }
                while tr.hist.front().is_some_and(|&(t, _)| now - t > HISTORY_S) {
                    tr.hist.pop_front();
                }
                tr.ship = ShipState { seen: true, ..*e };
                tr.ahead = e.p2() + tr.last_vel * FORECAST_S;
                (tr.spread, tr.certainty) = (0.0, 1.0);
                continue;
            }
            if tr.know == Know::Live {
                tr.know = Know::Lost;
            }
            let was_ghost = tr.ghost;
            let was_never = tr.know == Know::Never;
            let contact = contacts.get(&e.id).copied();
            tr.ghost = contact.is_some_and(|c| c.ghost);
            if let Some(c) = contact {
                if was_never || c.time > tr.last_seen + 1e-4 {
                    ident += was_never as usize;
                    if was_never || (tr.ghost && !was_ghost) {
                        fresh += 1;
                    }
                    tr.know = Know::Lost;
                    tr.last_seen = c.time;
                    tr.last_pos = Vector2::new(c.pos.x, c.pos.z);
                    tr.last_y = c.pos.y;
                    tr.held = None;
                    if c.observed {
                        tr.last_vel = c.vel;
                        tr.last_rot = c.rot;
                        tr.src = ContactSrc::Observed;
                    } else if c.ghost {
                        if tr.src != ContactSrc::Observed {
                            tr.last_vel = Vector2::ZERO;
                            tr.last_rot = c.rot;
                            tr.src = ContactSrc::Observed;
                        }
                    } else {
                        tr.last_vel = Vector2::ZERO;
                        tr.last_rot = c.rot;
                        tr.src = ContactSrc::Gunfire;
                    }
                    if tr.hist.back().is_none_or(|&(t, _)| c.time - t >= SAMPLE_S) {
                        tr.hist.push_back((c.time, tr.last_pos));
                    }
                    while tr.hist.front().is_some_and(|&(t, _)| now - t > HISTORY_S) {
                        tr.hist.pop_front();
                    }
                } else if tr.ghost && !was_ghost {
                    fresh += 1;
                }
            }
            let age = (now - tr.last_seen).max(0.0);
            let fresh_contact = tr.know == Know::Lost && (tr.ghost || (tr.src == ContactSrc::Observed && age <= LKP_MAX_LEAD_AGE));
            if fresh_contact {
                let dr = tr.last_pos + tr.last_vel * age.min(LKP_MAX_LEAD_AGE) as f32;
                let r = radius(age as f32, e.max_speed);
                (tr.spread, tr.certainty) = (spread(r), certainty(r));
                let hp = tr.ship.hp_frac;
                tr.ship = ShipState {
                    pos: Vector3::new(dr.x, tr.last_y, dr.y),
                    vel: Vector3::new(tr.last_vel.x, 0.0, tr.last_vel.y),
                    rot: tr.last_rot,
                    yaw_rate: 0.0,
                    hp_frac: hp,
                    seen: false,
                    bloomed: false,
                    ..*e
                };
                tr.ahead = dr + tr.last_vel * FORECAST_S;
                continue;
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
                    let u = age as f32;
                    match tr.held {
                        Some(h) => (h, h, u),
                        None => {
                            let at = |s: f32| march(tr.last_pos, es, axis, max_advance, s * e.max_speed * ADVANCE_SHARE, water);
                            (at(u), at(u + FORECAST_S), u)
                        }
                    }
                }
            };
            let since = if tr.know == Know::Never { f64::NEG_INFINITY } else { tr.last_seen };
            let moved = self.searched.as_ref().map(|s| s.relocate(pos, e.conceal, since, now, water)).filter(|q| *q != pos);
            if moved.is_some() {
                tr.held = moved;
            }
            let (pos, ahead) = moved.map_or((pos, ahead), |q| (q, q));
            let r = radius(unseen_s, e.max_speed);
            (tr.spread, tr.certainty) = (spread(r), certainty(r));
            let step = ahead - pos;
            let vel = if step.length() > 1.0 { step / FORECAST_S } else { Vector2::ZERO };
            let rot = if tr.know == Know::Never && vel.length() > 0.1 { (-vel.x).atan2(-vel.y) } else { tr.ship.rot };
            let hp = if tr.know == Know::Never { 1.0 } else { tr.ship.hp_frac };
            tr.ship = ShipState { pos: Vector3::new(pos.x, tr.last_y, pos.y), vel: Vector3::new(vel.x, 0.0, vel.y), rot, yaw_rate: 0.0,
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
        #[cfg(not(test))]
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
                last_y: e.pos.y, last_vel: Vector2::ZERO, last_rot: e.rot, src: ContactSrc::None, ghost: false,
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

    pub fn shootable(&self, id: i64, now: f64, apt: Aptitude) -> Option<(ShipState, f32)> {
        self.track(id).and_then(|t| t.shootable(now, apt))
    }

    pub fn shootables(&self, now: f64, apt: Aptitude) -> impl Iterator<Item = (ShipState, f32)> + '_ {
        self.tracks().filter_map(move |t| t.shootable(now, apt))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot5::searched::Searched;
    use crate::bot5::snapshot::HullClass;

    fn make_ship(id: i64, team: i32, x: f32, z: f32, seen: bool) -> ShipState {
        ShipState {
            id, team, alive: true, pos: Vector3::new(x, 0.0, z), vel: Vector3::ZERO, rot: 0.0, yaw_rate: 0.0,
            hp_frac: 1.0, hp_max: 50000.0, seen, max_speed: 15.0, reverse_ratio: 0.5, length: 200.0, beam: 25.0,
            class: HullClass::Ca, gun_range: 15000.0, top: 15.0, turn_radius: 700.0, air_radius: 7000.0,
            torp_detect_mult: 1.0, torp_detect_floor: -1.0, conceal: 10000.0, force_spot: 0.0, shell_speed: 800.0,
            shell_drag: 1e-4, gun_h: 10.0, reload: 8.0, barrels: 9.0, damage: [5000.0, 2800.0], sec_range: 0.0,
            sec_dpm: 0.0, torp_range: 0.0, torp_speed: 0.0, torp_damage: 0.0, torp_reload: 0.0, torp_tubes: 0.0,
            torp_detect: 0.0, torp_bear_s: 0.0, guns_bear: 30.0, rudder_lag: 5.0, bloom_s: 20.0, bloomed: false,
            fired_at: -1e9,
        }
    }

    fn snap_of(ships: Vec<ShipState>) -> Snapshot {
        let mut s = Snapshot::default();
        for (i, ship) in ships.into_iter().enumerate() {
            s.index.insert(ship.id, i);
            s.ships.push(ship);
        }
        s
    }

    #[test]
    fn sensor_ghost_is_shootable_dead_reckoned_and_not_relocated_by_radar() {
        let mut en = EnemyService::default();
        en.searched = Some(Searched::new(Vector2::new(-20000.0, -20000.0), Vector2::new(20000.0, 20000.0)));
        let water = |_: Vector2| true;
        let los = |_: Vector2, _: Vector2| false;
        let mut ally = make_ship(1, 0, 0.0, -4000.0, false);
        ally.force_spot = 10000.0;
        let mut foe = make_ship(2, 1, 2000.0, 1000.0, false);
        foe.hp_frac = 0.4;
        foe.yaw_rate = 0.2;
        let empty = HashMap::new();

        en.update(0.0, &snap_of(vec![ally, foe]), &empty, 0, &water, &los);
        assert!(en.shootable(2, 0.0, Aptitude { level: 1 }).is_none());

        let mut contacts = HashMap::new();
        contacts.insert(2, ContactIn {
            pos: Vector3::new(2000.0, 0.0, 1000.0),
            vel: Vector2::new(10.0, 0.0),
            rot: 1.5,
            time: 10.0,
            observed: true,
            ghost: true,
        });
        let fresh = en.update(10.0, &snap_of(vec![ally, foe]), &contacts, 0, &water, &los);
        assert_eq!(fresh, 1);

        // Between 4s pings: foe moves elsewhere and takes damage, but belief stays on dead-reckoned ghost.
        foe.pos = Vector3::new(9000.0, 0.0, 9000.0);
        foe.hp_frac = 0.2;
        en.update(13.5, &snap_of(vec![ally, foe]), &contacts, 0, &water, &los);
        // Active ghost stays shootable even for Recruit (lkp_target_max_age = 3.0s) at age 3.5s.
        let (s, mult) = en.shootable(2, 13.5, Aptitude { level: 0 }).expect("recruit shoots active ghost");
        assert_eq!(mult, LKP_TARGET_MULT);
        assert!((s.pos.x - 2035.0).abs() < 1e-2);
        assert!((s.pos.z - 1000.0).abs() < 1e-2);
        assert_eq!(s.yaw_rate, 0.0);
        assert_eq!(s.rot, 1.5);
        assert_eq!(s.hp_frac, 1.0);
        assert!((en.ship(2).unwrap().pos.x - 2035.0).abs() < 1e-2);

        // Ghost firing its guns does not downgrade it to gunfire-only.
        contacts.insert(2, ContactIn {
            pos: Vector3::new(2040.0, 0.0, 1000.0),
            vel: Vector2::ZERO,
            rot: 1.5,
            time: 14.0,
            observed: false,
            ghost: true,
        });
        en.update(14.5, &snap_of(vec![ally, foe]), &contacts, 0, &water, &los);
        let (s2, mult2) = en.shootable(2, 14.5, Aptitude { level: 1 }).expect("regular still shoots firing ghost");
        assert_eq!(mult2, LKP_TARGET_MULT);
        assert!((s2.pos.x - 2045.0).abs() < 1e-2);
    }

    #[test]
    fn gunfire_only_and_post_dark_respect_aptitude_windows() {
        let mut en = EnemyService::default();
        let water = |_: Vector2| true;
        let los = |_: Vector2, _: Vector2| true;
        let ally = make_ship(1, 0, 0.0, -5000.0, false);
        let mut foe = make_ship(2, 1, 0.0, 5000.0, false);
        let empty = HashMap::new();
        en.update(0.0, &snap_of(vec![ally, foe]), &empty, 0, &water, &los);

        // Gunfire-only: Recruit/Regular ignore; Veteran/Ace shoot for 4s.
        let mut contacts = HashMap::new();
        contacts.insert(2, ContactIn {
            pos: Vector3::new(100.0, 0.0, 5000.0),
            vel: Vector2::ZERO,
            rot: 0.0,
            time: 5.0,
            observed: false,
            ghost: false,
        });
        en.update(6.0, &snap_of(vec![ally, foe]), &contacts, 0, &water, &los);
        assert!(en.shootable(2, 6.0, Aptitude { level: 0 }).is_none());
        assert!(en.shootable(2, 6.0, Aptitude { level: 1 }).is_none());
        let (sg, mg) = en.shootable(2, 6.0, Aptitude { level: 2 }).expect("veteran shoots gunfire flash");
        assert_eq!(mg, GUNFIRE_TARGET_MULT);
        assert_eq!(sg.vel, Vector3::ZERO);
        assert!(en.shootable(2, 9.5, Aptitude { level: 2 }).is_none());

        // Live then goes dark: Regular shoots for 5s, stops at 6s.
        foe.seen = true;
        foe.vel = Vector3::new(0.0, 0.0, -10.0);
        en.update(20.0, &snap_of(vec![ally, foe]), &empty, 0, &water, &los);
        assert_eq!(en.shootable(2, 20.0, Aptitude { level: 1 }).unwrap().1, 1.0);
        foe.seen = false;
        en.update(24.0, &snap_of(vec![ally, foe]), &empty, 0, &water, &los);
        assert!(en.shootable(2, 24.0, Aptitude { level: 1 }).is_some());
        assert!(en.shootable(2, 24.0, Aptitude { level: 0 }).is_none());
        en.update(26.0, &snap_of(vec![ally, foe]), &empty, 0, &water, &los);
        assert!(en.shootable(2, 26.0, Aptitude { level: 1 }).is_none());
    }
}
