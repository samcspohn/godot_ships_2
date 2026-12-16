use godot::prelude::*;
use std::f32::consts::PI;

use super::arc::SIM_DT;
use super::hull::{rudder_to_heading, rudder_to_heading_spd, touch_reach, Hull, PHYSICS_DT};
use super::rollout::{sense_rudder, END_HIT};
use super::steering::{ENGINE_COMMIT_PENALTY_S, FORBID_REVERSE_PENALTY_S, RUDDER_FLIP_PENALTY_S, THROTTLE_FLIP_PENALTY_S};
use super::{ShipNavigator, SOFT_TERRAIN_PENALTY};
use crate::nav::map::query::MarginContact;
use crate::nav::map::NavigationMap;
use crate::nav::types::{angle_difference, normalize_angle, throttle_to_speed_fraction, ArcPoint, ShipParams};

/// Segments advanced over all six paths per replan.
const SEGMENT_CAP: i32 = 90;
const PLAN_MAX_S: f32 = 150.0;
const ON_ROUTE_RAD: f32 = 0.26;
const ALIGN_RAD: f32 = 0.087;
const REACH_MAX_S: f32 = 60.0;

/// SHIPS_SCRAPE_MARGIN: metres of water a planned hull side keeps from land.
pub(crate) fn scrape_margin() -> f32 {
    static M: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *M.get_or_init(|| std::env::var("SHIPS_SCRAPE_MARGIN").ok().and_then(|v| v.parse().ok()).unwrap_or(40.0))
}
const REST_SAMPLES: usize = 120;
/// Charged for leaving the previous replan's path: near-equal paths otherwise trade places every replan.
const SWITCH_S: f32 = 10.0;
const SWITCH_MEMORY_S: f32 = 2.0;
/// No row of the from-rest table settles: the ram node is still worth this much more than its route estimate.
const REST_MISS_S: f32 = 120.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Move {
    pub sense: i8,
    pub astern: bool,
    /// Heading goal only: hold the heading at throttle 0.
    pub stop: bool,
}

const MOVES: [Move; 6] = [
    Move { sense: 0, astern: false, stop: false },
    Move { sense: 1, astern: false, stop: false },
    Move { sense: -1, astern: false, stop: false },
    Move { sense: 1, astern: true, stop: false },
    Move { sense: -1, astern: true, stop: false },
    Move { sense: 0, astern: true, stop: false },
];

const STOP_MOVE: Move = Move { sense: 0, astern: false, stop: true };
/// The stance asked for way on; stopping on its heading is for when every moving path meets land.
const STOP_HEADING_S: f32 = 60.0;

#[derive(Clone, Copy)]
struct RestSample {
    off: Vector2,
    dh: f32,
    sdh: f32,
    cdh: f32,
    speed: f32,
}

/// Open-water trajectories from rest, per rudder at the start {-1, 0, 1} × MOVES, one sample a second.
pub(crate) struct RestTable {
    params: [f32; 9],
    rows: Vec<Vec<RestSample>>,
}

fn params_key(p: &ShipParams) -> [f32; 9] {
    [p.turning_circle_radius, p.rudder_response_time, p.acceleration_time, p.max_speed, p.ship_length, p.ship_beam,
        p.turn_speed_loss, p.linear_drag, p.turn_tightening]
}

impl RestTable {
    fn build(p: &ShipParams) -> Self {
        let mut rows = Vec::with_capacity(18);
        for r0 in [-1.0f32, 0.0, 1.0] {
            for mv in MOVES {
                let order = if mv.astern { -1 } else { 4 };
                let power = throttle_to_speed_fraction(order);
                let mut h = Hull { pos: Vector2::ZERO, vel: Vector2::ZERO, heading: 0.0, yaw: 0.0, rudder: r0, power: 0.0 };
                let per = (1.0 / PHYSICS_DT).round() as usize;
                let mut row = Vec::with_capacity(REST_SAMPLES);
                for _ in 0..REST_SAMPLES {
                    for _ in 0..per {
                        h.step(p, sense_rudder(h.speed(), order, mv.sense as f32), power, PHYSICS_DT);
                    }
                    let (sdh, cdh) = h.heading.sin_cos();
                    row.push(RestSample { off: h.pos, dh: h.heading, sdh, cdh, speed: h.speed() });
                }
                rows.push(row);
            }
        }
        Self { params: params_key(p), rows }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Running,
    /// At its goal, the route sailed, or out of plan time.
    Done,
    Dropped,
}

/// What a path is done at.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Goal {
    /// On the route with its leg clear.
    Route,
    /// Bow on this heading (stance), the run-out along it clear.
    Heading(f32),
    /// Stopped without touching; time is free, so the desired command wins unless it meets land.
    Stop,
}

/// One of the six paths: its move, then the rules it follows through land contact.
struct Cursor {
    mv: Move,
    hold_order: i32,
    follow_order: i32,
    /// The follower runs stern first.
    follow_astern: bool,
    h: Hull,
    grounded: bool,
    t: f32,
    k: usize,
    holding: bool,
    forced: Option<i32>,
    start_touch: bool,
    /// Inside the scrape margin since an end-on approach (or from the start): side-on margin touches allowed.
    near: bool,
    rams: u16,
    ram_t: f32,
    commit_t: f32,
    min_sdf: f32,
    pen0: f32,
    points: Vec<ArcPoint>,
    travelled: f32,
    state: State,
    /// First command actually issued (rudder, throttle order, forced by a ram).
    first: Option<(f32, i32, bool)>,
    /// Any astern order, forced by a ram included: otherwise ramming launders forbid_reverse.
    reversed: bool,
    last_g_pos: Vector2,
    last_g: f32,
    last_s_pos: Vector2,
    last_s: f32,
}

pub(crate) struct SearchPlan {
    pub mv: Move,
    pub follow_order: i32,
    pub follow_astern: bool,
    pub why: &'static str,
    pub points: Vec<ArcPoint>,
    /// When the path's first command gives way to the follower.
    pub commit_t: f32,
    /// First planned end-on touch, INF when none.
    pub ram_t: f32,
    pub cost: f32,
    pub segments: i32,
    pub dropped: u16,
    pub ram_paths: u16,
    pub first: Option<(f32, i32, bool)>,
}

pub(crate) struct SearchCtx<'a> {
    pub goal: Goal,
    pub route: &'a [Vector2],
    pub ahead_throttle: i32,
    /// Heading goal's throttle (stance); astern stances are negative.
    pub order: i32,
    pub soft_clearance: f32,
    pub hard_clearance: f32,
    pub sdf_here: f32,
}

fn search_dbg() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SEARCH_DBG").is_ok())
}

impl ShipNavigator {
    pub(crate) fn ensure_rest_table(&mut self) {
        if self.rest.as_ref().is_none_or(|r| r.params != params_key(&self.params)) {
            self.rest = Some(Box::new(RestTable::build(&self.params)));
        }
    }

    fn seg_s(&self) -> f32 {
        (0.5 * self.params.rudder_response_time).clamp(3.0, 8.0)
    }

    fn bow_goal(pos: Vector2, wp: Vector2, astern: bool) -> f32 {
        let d = wp - pos;
        let b = d.x.atan2(d.y);
        if astern { normalize_angle(b + PI) } else { b }
    }

    /// Hull centre and both sides at half the beam stay off ground along the leg.
    pub(crate) fn leg_clear(&self, map: &NavigationMap, from: Vector2, to: Vector2) -> bool {
        let len = from.distance_to(to);
        if len < 1.0 {
            return true;
        }
        let dir = (to - from) / len;
        let side = Vector2::new(-dir.y, dir.x) * (0.5 * self.params.ship_beam);
        let g = |q: Vector2| map.hull_ground(self.draft, q.x, q.y);
        let min_step = 0.5 * map.get_cell_size_value();
        let (mg, ends) = (scrape_margin(), 0.5 * self.params.ship_length + scrape_margin());
        let mut s = 0.0f32;
        loop {
            let q = from + dir * s.min(len);
            // A leg may start or end at a berth or ram stop inside the margin.
            let m = if s < ends || len - s < ends { 0.0 } else { mg };
            let d = g(q);
            if d < m || g(q + side) < m || g(q - side) < m {
                return false;
            }
            if s >= len {
                return true;
            }
            s += (d - 0.5 * self.params.ship_beam - mg).max(min_step);
        }
    }

    fn on_route(&self, map: &NavigationMap, c: &SearchCtx, h: &Hull, k: usize, astern: bool) -> bool {
        let dir = if astern { -1.0 } else { 1.0 };
        k == c.route.len()
            || h.speed() * dir > 1.0
                && angle_difference(h.heading, Self::bow_goal(h.pos, c.route[k], astern)).abs() < ON_ROUTE_RAD
                && self.leg_clear(map, h.pos, c.route[k])
    }

    /// A full-rudder turn ahead toward `bow` stays off ground: where a 3-point turn stops backing.
    fn turn_clear(&self, map: &NavigationMap, h: &Hull, bow: f32) -> bool {
        let r = self.params.turning_circle_radius;
        let side = angle_difference(h.heading, bow).signum();
        let c = h.pos + Vector2::new(h.heading.cos(), -h.heading.sin()) * (side * r);
        map.hull_ground(self.draft, c.x, c.y) > r + 0.5 * self.params.ship_length
    }

    fn soft_pen(&self, c: &SearchCtx, min_sdf: f32) -> f32 {
        if c.sdf_here < c.soft_clearance || min_sdf >= c.soft_clearance {
            return 0.0;
        }
        let f = ((min_sdf - c.hard_clearance) / (c.soft_clearance - c.hard_clearance).max(1.0)).clamp(0.0, 1.0);
        (1.0 - f) * SOFT_TERRAIN_PENALTY
    }

    /// Hold throttle, follow throttle, follower stern first; None for a path that duplicates another.
    fn path_orders(c: &SearchCtx, mv: Move) -> Option<(i32, i32, bool)> {
        let straight_astern = mv.astern && mv.sense == 0;
        let (hold, follow) = match c.goal {
            Goal::Route => (if mv.astern { -1 } else { c.ahead_throttle }, if straight_astern { -1 } else { c.ahead_throttle }),
            Goal::Heading(_) => {
                if straight_astern && c.order < 0 {
                    return None;
                }
                if mv.stop {
                    return Some((0, 0, false));
                }
                (if mv.astern { -1 } else { c.ahead_throttle }, if straight_astern { -1 } else { c.order })
            }
            Goal::Stop => (if mv.astern { -1 } else { 0 }, if straight_astern { -1 } else { 0 }),
        };
        Some((hold, follow, follow < 0))
    }

    fn goal_bow(c: &SearchCtx, h: &Hull, k: usize, astern: bool) -> f32 {
        match c.goal {
            Goal::Route => Self::bow_goal(h.pos, c.route[k], astern),
            Goal::Heading(b) => b,
            Goal::Stop => h.heading,
        }
    }

    /// The heading goal's done test at a pose, for callers outside the search.
    pub(crate) fn heading_run_clear(&self, pos: Vector2, heading: f32, astern: bool) -> bool {
        let Some(map) = self.map.clone() else { return true };
        let m = map.bind();
        let h = Hull { pos, vel: Vector2::ZERO, heading, yaw: 0.0, rudder: 0.0, power: 0.0 };
        !m.is_built() || self.run_out_clear(&m, &h, self.params.turning_circle_radius, astern)
    }

    /// An ahead turn onto `want` from `h0` stays off land and ends where the heading goal is met, without backing.
    pub(crate) fn heading_reachable(&self, h0: Hull, want: f32) -> bool {
        let Some(map) = self.map.clone() else { return true };
        let m = map.bind();
        if !m.is_built() {
            return true;
        }
        let p = &self.params;
        let margin = scrape_margin();
        let mut h = h0;
        let mut t = 0.0;
        while t < REACH_MAX_S {
            let fwd = h.fwd();
            if angle_difference(h.heading, want).abs() < ON_ROUTE_RAD && h.vel.dot(fwd) > -0.5 {
                return self.run_out_clear(&m, &h, p.turning_circle_radius, false);
            }
            if m.hull_touches_fwd(self.draft, h.pos, fwd, p, margin) {
                return false;
            }
            h.step(p, rudder_to_heading(&h, p, want, false), 1.0, SIM_DT);
            t += SIM_DT;
        }
        false
    }

    fn run_out_clear(&self, map: &NavigationMap, h: &Hull, dist: f32, astern: bool) -> bool {
        let dir = h.fwd() * if astern { -1.0 } else { 1.0 };
        self.leg_clear(map, h.pos, h.pos + dir * (dist + 0.5 * self.params.ship_length))
    }

    fn at_goal(&self, map: &NavigationMap, c: &SearchCtx, h: &Hull, k: usize, astern: bool, stop: bool) -> bool {
        match c.goal {
            Goal::Route => self.on_route(map, c, h, k, astern),
            Goal::Heading(b) if stop => angle_difference(h.heading, b).abs() < ON_ROUTE_RAD && h.speed().abs() < 0.5,
            Goal::Heading(b) => angle_difference(h.heading, b).abs() < ON_ROUTE_RAD
                && self.run_out_clear(map, h, self.params.turning_circle_radius, astern),
            Goal::Stop => h.speed().abs() < 0.5,
        }
    }

    fn heading_left(&self, h: &Hull, b: f32) -> f32 {
        let p = &self.params;
        let v = h.speed().abs().max(0.3 * p.max_speed).max(1.0);
        angle_difference(h.heading, b).abs() * p.turning_circle_radius / v
    }

    /// Runs the path one segment on.
    fn advance(&self, map: &NavigationMap, c: &SearchCtx, cu: &mut Cursor) {
        let p = &self.params;
        let route = c.goal == Goal::Route;
        let order = cu.hold_order;
        let plan_dir = if cu.follow_astern { -1 } else { 1 };
        let follow_power = throttle_to_speed_fraction(cu.follow_order);
        let reach = self.get_reach_radius();
        let reach_sq = reach * reach;
        let emit = self.get_ship_clearance();
        let margin = scrape_margin();
        let treach = touch_reach(p);
        let cell_pad = map.get_cell_size_value() * 1.5;
        let margin_pad = treach + margin + cell_pad;
        let track_sdf = c.sdf_here >= c.soft_clearance;
        let soft_pad = c.soft_clearance + cell_pad;
        let end = cu.t + self.seg_s();
        while cu.t < end - 1e-4 {
            if route {
                while cu.k < c.route.len() && cu.h.pos.distance_squared_to(c.route[cu.k]) < reach_sq {
                    cu.k += 1;
                }
                if cu.k == c.route.len() {
                    cu.state = State::Done;
                    return;
                }
            }
            let bow = Self::goal_bow(c, &cu.h, cu.k, cu.follow_astern);
            let aligned = c.goal != Goal::Stop && angle_difference(cu.h.heading, bow).abs() < ALIGN_RAD;
            if cu.holding && aligned {
                cu.holding = false;
                cu.commit_t = cu.t;
            }
            let want_dir = if cu.holding { order.signum() } else { plan_dir };
            let fwd = cu.h.fwd();
            let spd = cu.h.vel.dot(fwd);
            let g_clear = cu.last_g - margin_pad;
            let (hit, mhit) = if g_clear > 0.0 && cu.h.pos.distance_squared_to(cu.last_g_pos) < g_clear * g_clear {
                (None, MarginContact::None)
            } else {
                cu.last_g = map.ground_distance(cu.h.pos.x, cu.h.pos.y);
                cu.last_g_pos = cu.h.pos;
                if cu.last_g > treach + margin {
                    (None, MarginContact::None)
                } else {
                    map.hull_contact_and_margin(self.draft, cu.h.pos, fwd, p, margin, !cu.near)
                }
            };
            if hit.is_none() {
                match mhit {
                    MarginContact::Touch(n) => {
                        let moving = if spd.abs() > 0.5 { spd.signum() } else { want_dir as f32 };
                        if (fwd.dot(n) * moving).abs() < END_HIT {
                            cu.state = State::Dropped;
                            return;
                        }
                        cu.near = true;
                    }
                    MarginContact::Near => {}
                    MarginContact::None => cu.near = false,
                }
            }
            match hit {
                Some((_, n)) => {
                    let moving = if spd.abs() > 0.5 { spd.signum() as i32 } else { cu.forced.unwrap_or(want_dir) };
                    let into = fwd.dot(n) * moving as f32;
                    if into <= -END_HIT && !cu.start_touch || into <= -END_HIT && cu.t == 0.0 {
                        if !self.allow_ram {
                            cu.state = State::Dropped;
                            return;
                        }
                        cu.forced = Some(-moving);
                        cu.rams += 1;
                        cu.ram_t = cu.ram_t.min(cu.t);
                        if cu.holding {
                            cu.holding = false;
                            cu.commit_t = cu.t;
                        }
                    } else if into < END_HIT && !cu.start_touch {
                        cu.state = State::Dropped;
                        return;
                    }
                }
                None => {
                    cu.start_touch = false;
                    let backing = cu.forced == Some(-1) || cu.holding && order < 0;
                    if backing && c.goal != Goal::Stop && !cu.follow_astern && spd < 1.0 && self.turn_clear(map, &cu.h, bow) {
                        cu.forced = None;
                        if cu.holding {
                            cu.holding = false;
                            cu.commit_t = cu.t;
                        }
                    } else if cu.forced.is_some() && (aligned || (fwd * want_dir as f32).dot(map.ground_gradient(cu.h.pos.x, cu.h.pos.y)) >= 0.0) {
                        cu.forced = None;
                    }
                }
            }
            let steer = |h: &Hull, astern: bool| if c.goal == Goal::Stop { 0.0 } else { rudder_to_heading_spd(h, p, bow, astern, spd) };
            let (r, ord) = match cu.forced {
                Some(d) => (steer(&cu.h, d < 0), if d == cu.follow_order.signum() { cu.follow_order } else if d > 0 { 4 } else { -1 }),
                None if cu.holding => (sense_rudder(spd, order, cu.mv.sense as f32), order),
                None => (steer(&cu.h, cu.follow_astern), cu.follow_order),
            };
            let pw = if ord == cu.follow_order { follow_power } else { throttle_to_speed_fraction(ord) };
            if cu.first.is_none() {
                cu.first = Some((r, ord, cu.forced.is_some()));
            }
            cu.reversed |= ord < 0;
            // Ground drag at a coarse step zeroes the velocity every step.
            let dt = if hit.is_some() || cu.grounded { PHYSICS_DT } else { SIM_DT }.min(end - cu.t);
            let prev = cu.h.pos;
            cu.h.step_hit_fwd(p, r, pw, dt, &mut cu.grounded, hit, fwd);
            cu.t += dt;
            if track_sdf {
                let s_clear = cu.last_s - soft_pad;
                if s_clear <= 0.0 || cu.h.pos.distance_squared_to(cu.last_s_pos) >= s_clear * s_clear {
                    cu.last_s = map.get_distance_impl(cu.h.pos.x, cu.h.pos.y);
                    cu.last_s_pos = cu.h.pos;
                    cu.min_sdf = cu.min_sdf.min(cu.last_s);
                }
            }
            cu.travelled += cu.h.pos.distance_to(prev);
            if cu.travelled >= emit {
                cu.travelled = 0.0;
                cu.points.push(ArcPoint::new(cu.h.pos, cu.h.heading, cu.h.speed(), cu.t));
            }
        }
        let settled = cu.forced.is_none() && (!cu.holding || c.goal == Goal::Stop)
            && !map.hull_touches_fwd(self.draft, cu.h.pos, cu.h.fwd(), p, 0.0);
        if settled && self.at_goal(map, c, &cu.h, cu.k, cu.follow_astern, cu.mv.stop) || cu.t >= PLAN_MAX_S {
            cu.state = State::Done;
        }
    }

    /// From rest at a ram: the cheapest table row that settles on the route, placed at the contact.
    fn rest_estimate(&self, map: &NavigationMap, c: &SearchCtx, cu: &Cursor) -> f32 {
        let ft = c.ahead_throttle;
        let route_rem = &c.route[cu.k..];
        let Some(&wp) = route_rem.first() else { return REST_MISS_S };
        let p = &self.params;
        let astern = ft < 0;
        let cruise = (throttle_to_speed_fraction(ft).abs() * p.max_speed).max(1.0);
        let tail_len: f32 = route_rem.windows(2).map(|w| w[0].distance_to(w[1])).sum();
        let inv_cruise = 1.0 / cruise;
        let inv_max = 1.0 / p.max_speed.max(0.1);
        let route_left_fast = |pos: Vector2, heading: f32, speed: f32| -> f32 {
            let d = wp - pos;
            let remaining = d.length() + tail_len;
            let b = d.x.atan2(d.y);
            let goal = if astern { normalize_angle(b + PI) } else { b };
            let turn = angle_difference(heading, goal).abs() * p.turning_circle_radius * inv_cruise;
            let way_on = if astern { -speed } else { speed };
            let spin_up = (cruise - way_on).max(0.0) * inv_max * p.acceleration_time * 0.5;
            remaining * inv_cruise + turn + spin_up
        };
        let fallback = route_left_fast(cu.h.pos, cu.h.heading, cu.h.speed()) + REST_MISS_S;
        let Some(rest) = self.rest.as_ref() else { return fallback };
        let r0 = if cu.h.rudder < -0.5 { 0 } else if cu.h.rudder > 0.5 { 2 } else { 1 };
        let (s0, c0) = cu.h.heading.sin_cos();
        let treach = touch_reach(p);
        let touch_pad = treach + map.get_cell_size_value() * 1.5;
        let g0 = map.ground_distance(cu.h.pos.x, cu.h.pos.y);
        let ram_cost = super::ram_cost_s();
        let cos_on_route = ON_ROUTE_RAD.cos();
        let cos_on_route_sq = cos_on_route * cos_on_route;
        let mut best = fallback;
        for row in &rest.rows[r0 * MOVES.len()..(r0 + 1) * MOVES.len()] {
            let mut clear = false;
            let mut last_g_pos = cu.h.pos;
            let mut last_g = g0;
            for (i, s) in row.iter().enumerate() {
                let t = (i + 1) as f32;
                if t >= best {
                    break;
                }
                let pos = Vector2::new(
                    cu.h.pos.x + s.off.x * c0 + s.off.y * s0,
                    cu.h.pos.y - s.off.x * s0 + s.off.y * c0,
                );
                let fwd = Vector2::new(s0 * s.cdh + c0 * s.sdh, c0 * s.cdh - s0 * s.sdh);
                let g_clear = last_g - touch_pad;
                let hit = if g_clear > 0.0 && pos.distance_squared_to(last_g_pos) < g_clear * g_clear {
                    None
                } else {
                    last_g = map.ground_distance(pos.x, pos.y);
                    last_g_pos = pos;
                    if last_g > treach {
                        None
                    } else if !clear {
                        if map.hull_touches_fwd(self.draft, pos, fwd, p, 0.0) {
                            continue;
                        }
                        None
                    } else {
                        map.hull_contact_from_centre(self.draft, pos, fwd, p, last_g)
                    }
                };
                if let Some((_, nrm)) = hit {
                    let into = fwd.dot(nrm) * s.speed.signum();
                    if into <= -END_HIT {
                        let heading = normalize_angle(cu.h.heading + s.dh);
                        best = best.min(t + ram_cost + route_left_fast(pos, heading, s.speed));
                    }
                    break;
                }
                clear = true;
                if s.speed > 0.5 {
                    let to_wp = wp - pos;
                    let dot = fwd.dot(to_wp);
                    if dot > 0.0 && dot * dot > to_wp.length_squared() * cos_on_route_sq {
                        let heading = normalize_angle(cu.h.heading + s.dh);
                        best = best.min(t + route_left_fast(pos, heading, s.speed));
                        break;
                    }
                }
            }
        }
        best
    }

    fn cursor_cost(&self, map: &NavigationMap, c: &SearchCtx, cu: &Cursor) -> f32 {
        let forbid = if self.target.forbid_reverse && (cu.reversed || cu.hold_order < 0 || cu.follow_order < 0) { FORBID_REVERSE_PENALTY_S } else { 0.0 };
        let pen = cu.pen0 + forbid + self.soft_pen(c, cu.min_sdf) + super::ram_cost_s() * cu.rams as f32;
        match c.goal {
            Goal::Stop => pen,
            Goal::Heading(b) => pen + cu.t + self.heading_left(&cu.h, b) + if cu.mv.stop { STOP_HEADING_S } else { 0.0 },
            Goal::Route if cu.k == c.route.len() => pen + cu.t,
            Goal::Route if cu.forced.is_some() => pen + cu.t + self.rest_estimate(map, c, cu),
            Goal::Route => pen + cu.t + self.route_left(&cu.h, &c.route[cu.k..], cu.follow_order),
        }
    }

    fn root_penalty(&self, mv: Move, hold_order: i32) -> f32 {
        let mut pen = 0.0;
        if self.last_move.is_some_and(|(m, at)| m != mv && self.steer_clock - at < SWITCH_MEMORY_S) {
            pen += SWITCH_S;
        }
        let turning = self.turning_now();
        if turning.abs() > 0.1 && mv.sense as f32 * turning < -0.01 {
            pen += RUDDER_FLIP_PENALTY_S.max(2.0 * self.params.rudder_response_time);
        }
        if self.out_throttle != 0 && hold_order != 0 && (hold_order < 0) != (self.out_throttle < 0) {
            pen += if self.engine_commit_timer > 0.0 { ENGINE_COMMIT_PENALTY_S } else { THROTTLE_FLIP_PENALTY_S };
        }
        pen
    }

    pub(crate) fn turning_now(&self) -> f32 {
        sense_rudder(self.state.current_speed, self.out_throttle, self.out_rudder)
    }

    /// Best-first over six paths from the hull now; None when the hull is on the route with its leg clear (follow).
    pub(crate) fn search_steering(&self, map: &NavigationMap, c: &SearchCtx) -> Option<SearchPlan> {
        let h0 = self.hull_now();
        let fwd0 = h0.fwd();
        let touch0 = map.hull_touches_fwd(self.draft, h0.pos, fwd0, &self.params, 0.0);
        let near0 = touch0 || map.hull_touches_fwd(self.draft, h0.pos, fwd0, &self.params, scrape_margin());
        let fast = match c.goal {
            Goal::Route => self.on_route(map, c, &h0, 0, false),
            Goal::Heading(_) => self.at_goal(map, c, &h0, 0, c.order < 0, false),
            Goal::Stop => self.run_out_clear(map, &h0, self.get_stopping_distance(), h0.vel.dot(fwd0) < 0.0),
        };
        if !touch0 && fast {
            return None;
        }
        let g0 = map.ground_distance(h0.pos.x, h0.pos.y);
        let start = ArcPoint::new(h0.pos, h0.heading, h0.vel.dot(fwd0), 0.0);
        // Stern first only to a waypoint close by; farther, turning round wins and open-water steering would undo it.
        let near = c.goal != Goal::Route || c.route[0].distance_to(h0.pos) < 3.0 * self.params.turning_circle_radius;
        let stop = matches!(c.goal, Goal::Heading(_)).then_some(STOP_MOVE);
        let mut cursors: Vec<Cursor> = MOVES.iter().copied().chain(stop).filter(|mv| near || mv.sense != 0 || !mv.astern)
            .filter_map(|mv| Some((mv, Self::path_orders(c, mv)?)))
            .map(|(mv, (hold_order, follow_order, follow_astern))| Cursor {
            mv, hold_order, follow_order, follow_astern, h: h0, grounded: self.grounded, t: 0.0, k: 0, holding: mv.sense != 0,
            forced: None, start_touch: touch0, near: near0, rams: 0, ram_t: f32::INFINITY, commit_t: if mv.sense != 0 { PLAN_MAX_S } else { 0.0 },
            min_sdf: f32::INFINITY, pen0: self.root_penalty(mv, hold_order), points: vec![start], travelled: 0.0, state: State::Running, first: None, reversed: false,
            last_g_pos: h0.pos, last_g: g0, last_s_pos: h0.pos, last_s: c.sdf_here,
        }).collect();
        let mut cost: Vec<f32> = cursors.iter().map(|cu| self.cursor_cost(map, c, cu)).collect();
        let mut segments = 0;
        let mut drop_t = vec![f32::NEG_INFINITY; cursors.len()];
        let best = loop {
            let pick = (0..cursors.len()).filter(|&i| cursors[i].state != State::Dropped).min_by(|&a, &b| cost[a].total_cmp(&cost[b]));
            let Some(i) = pick else { break None };
            if cursors[i].state == State::Done || segments >= SEGMENT_CAP {
                break Some(i);
            }
            self.advance(map, c, &mut cursors[i]);
            segments += 1;
            if cursors[i].state == State::Dropped {
                drop_t[i] = cursors[i].t;
            } else {
                cost[i] = self.cursor_cost(map, c, &cursors[i]);
            }
        };
        let dropped = cursors.iter().filter(|cu| cu.state == State::Dropped).count() as u16;
        let ram_paths = cursors.iter().filter(|cu| cu.rams > 0).count() as u16;
        let Some(i) = best else {
            let i = (0..cursors.len()).max_by(|&a, &b| drop_t[a].total_cmp(&drop_t[b]))?;
            return Some(SearchPlan { mv: cursors[i].mv, follow_order: cursors[i].follow_order, follow_astern: cursors[i].follow_astern, why: "blocked", points: Vec::new(), commit_t: self.seg_s(),
                ram_t: f32::INFINITY, cost: f32::INFINITY, segments, dropped, ram_paths, first: cursors[i].first });
        };
        let why = if cursors[i].state == State::Done { "search" } else { "open" };
        if search_dbg() || self.trace {
            let row: Vec<String> = cursors.iter().zip(&cost).map(|(cu, c)| format!("{}{}:{:?}:{:.0}:t{:.0}:h{:.0}:r{}", if cu.mv.astern { "A" } else { "F" }, cu.mv.sense,
                match cu.state { State::Done => 'D', State::Dropped => 'x', State::Running => 'r' }, c, cu.t, cu.h.heading.to_degrees(), cu.rams)).collect();
            godot_print!("    dbg pick={} segs={segments} {}", i, row.join(" "));
        }
        let cu = cursors.swap_remove(i);
        let mut points = cu.points;
        points.push(ArcPoint::new(cu.h.pos, cu.h.heading, cu.h.speed(), cu.t));
        Some(SearchPlan { mv: cu.mv, follow_order: cu.follow_order, follow_astern: cu.follow_astern, why, points, commit_t: cu.commit_t.min(cu.ram_t), ram_t: cu.ram_t, cost: cost[i], segments, dropped, ram_paths, first: cu.first })
    }
}
