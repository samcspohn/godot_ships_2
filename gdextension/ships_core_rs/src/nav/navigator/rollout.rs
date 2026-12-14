use godot::prelude::*;
use std::f32::consts::PI;

use super::arc::SIM_DT;
use super::hull::{rudder_to_heading, Hull, PHYSICS_DT};
use super::ShipNavigator;
use crate::nav::map::NavigationMap;
use crate::nav::types::{angle_difference, normalize_angle, throttle_to_speed_fraction, ArcPoint};

const FOLLOW_DT: f32 = 0.5;
const ALIGN_RAD: f32 = 0.087;
/// Past the horizon a sim runs on until the bow settles on the route, up to this.
const SETTLE_MAX_S: f32 = 150.0;
const SETTLED_RAD: f32 = 0.26;
/// |bow · land normal| at or above this is an end-on touch; below it the hull meets the shore side-on and sticks.
pub(crate) const END_HIT: f32 = 0.6;

/// A plan's rudder is a turn sense: with sternway the same turn needs the rudder on the other side.
pub(crate) fn sense_rudder(speed: f32, order: i32, sense: f32) -> f32 {
    let astern = if speed.abs() > 0.5 { speed < 0.0 } else { order < 0 };
    if astern { -sense } else { sense }
}

pub(crate) struct Rollout {
    pub points: Vec<ArcPoint>,
    /// First side-on touch of new land, INF when never; the sim stops there.
    pub hit_t: f32,
    pub min_sdf: f32,
    /// Estimated seconds until the route is sailed.
    pub cost: f32,
    /// When the follower took over from the held command.
    pub commit_t: f32,
    /// End-on touches the plan drives through; `ram_t` is the first.
    pub rams: u16,
    pub ram_t: f32,
    /// Starts against land end-on.
    pub touch0: bool,
}

impl ShipNavigator {
    /// Holds (rudder, throttle) until the bow bears on the waypoint (or `aim`) plus `extra_hold`, then runs the
    /// heading follower along `route` (or at `aim`) at `follow_throttle`. An end-on touch reverses the engines with the
    /// rudder swinging the bow on toward the goal, until the plan's leading end clears the shore; a side-on touch ends it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rollout(
        &self,
        map: Option<&NavigationMap>,
        route: &[Vector2],
        rudder: f32,
        throttle: i32,
        extra_hold: f32,
        aim: Option<Vector2>,
        follow_throttle: i32,
    ) -> Rollout {
        let p = &self.params;
        let horizon = (2.0 * p.rudder_response_time + 0.5 * p.acceleration_time).clamp(30.0, 60.0);
        let reach = self.get_reach_radius();
        let astern = follow_throttle < 0;
        let follow_dir = if astern { -1 } else { 1 };
        let (hold_power, follow_power) = (throttle_to_speed_fraction(throttle), throttle_to_speed_fraction(follow_throttle));
        let emit = self.get_ship_clearance();
        // Lateral slip relaxes over rudder_response_time; a coarser step overshoots it.
        let follow_dt = FOLLOW_DT.min(0.5 * p.rudder_response_time).max(SIM_DT);

        let sdf_at = |q: Vector2| map.map_or(f32::INFINITY, |m| m.get_distance_impl(q.x, q.y));
        let land = |q: Vector2| map.map_or((f32::INFINITY, Vector2::ZERO), |m| m.hull_land(self.draft, q.x, q.y));
        let shore = |q: Vector2| map.map_or(Vector2::ZERO, |m| m.ground_gradient(q.x, q.y));
        let mut h = self.hull_now();
        let mut g = self.grounded;
        let mut out = Rollout { points: vec![ArcPoint::new(h.pos, h.heading, h.speed(), 0.0)], hit_t: f32::INFINITY,
            min_sdf: f32::INFINITY, cost: f32::INFINITY, commit_t: horizon, rams: 0, ram_t: f32::INFINITY, touch0: false };
        let (mut t, mut k, mut aligned_at, mut holding) = (0.0f32, 0usize, f32::INFINITY, extra_hold >= 0.0);
        if !holding {
            out.commit_t = 0.0;
        }
        let mut start_touch = true;
        // Drive direction forced by the last end-on touch.
        let mut forced: Option<i32> = None;
        let (mut travelled, mut next_emit) = (0.0f32, emit);
        let goal = |pos: Vector2, wp: Vector2| {
            let d = wp - pos;
            let b = d.x.atan2(d.y);
            if astern { normalize_angle(b + PI) } else { b }
        };

        loop {
            while aim.is_none() && k < route.len() && h.pos.distance_to(route[k]) < reach {
                k += 1;
            }
            if k == route.len() {
                out.cost = t;
                break;
            }
            let bow = goal(h.pos, aim.unwrap_or(route[k]));
            let settled = forced.is_none() && !holding && angle_difference(h.heading, bow).abs() < SETTLED_RAD;
            if t >= SETTLE_MAX_S || t >= horizon && (settled || !self.allow_ram) {
                break;
            }
            if holding {
                if aligned_at.is_infinite() && angle_difference(h.heading, bow).abs() < ALIGN_RAD {
                    aligned_at = t;
                }
                if t >= aligned_at + extra_hold {
                    holding = false;
                    out.commit_t = t;
                }
            }
            let want_dir = if holding && throttle != 0 { throttle.signum() } else { follow_dir };
            let hit = h.contact(p, &land);
            match hit {
                Some((_, n)) => {
                    let moving = if h.speed().abs() > 0.5 { h.speed().signum() as i32 } else { forced.unwrap_or(want_dir) };
                    let into = h.fwd().dot(n) * moving as f32;
                    if into <= -END_HIT && self.allow_ram {
                        if t == 0.0 {
                            out.touch0 = true;
                        }
                        forced = Some(-moving);
                        out.rams += 1;
                        out.ram_t = out.ram_t.min(t);
                        if holding {
                            holding = false;
                            out.commit_t = t;
                        }
                    } else if into < END_HIT && !start_touch {
                        out.hit_t = t;
                        break;
                    }
                }
                None => {
                    start_touch = false;
                    if forced.is_some() && (angle_difference(h.heading, bow).abs() < ALIGN_RAD
                        || (h.fwd() * want_dir as f32).dot(shore(h.pos)) >= 0.0) {
                        forced = None;
                    }
                }
            }
            let (r, pw) = match forced {
                Some(d) => (rudder_to_heading(&h, p, bow, d < 0), if d == follow_dir { follow_power } else { throttle_to_speed_fraction(if d > 0 { 4 } else { -1 }) }),
                None if holding => (sense_rudder(h.speed(), throttle, rudder), hold_power),
                None => (rudder_to_heading(&h, p, bow, astern), follow_power),
            };
            let prev = h.pos;
            // Ground drag at a coarse step zeroes the velocity every step.
            let dt = if hit.is_some() || g { PHYSICS_DT } else if holding || forced.is_some() { SIM_DT } else { follow_dt };
            h.step_hit(p, r, pw, dt, &mut g, hit);
            t += dt;
            travelled += h.pos.distance_to(prev);
            out.min_sdf = out.min_sdf.min(sdf_at(h.pos));
            if travelled >= next_emit {
                out.points.push(ArcPoint::new(h.pos, h.heading, h.speed(), t));
                next_emit += emit;
            }
        }
        out.points.push(ArcPoint::new(h.pos, h.heading, h.speed(), t));

        if out.cost.is_infinite() {
            out.cost = t + self.route_left(&h, &route[k..], follow_throttle);
        }
        out
    }

    /// Astern along the route from here without touching new land: the rudder for it now.
    pub(crate) fn astern_to_route(&self) -> Option<(f32, Vec<ArcPoint>)> {
        let route: Vec<Vector2> = if self.path_valid && self.current_wp_index < self.current_path.waypoints.len() as i32 {
            self.current_path.waypoints[self.current_wp_index as usize..].to_vec()
        } else {
            vec![self.target.position]
        };
        let mb = self.map.as_ref().map(|m| m.bind());
        let map = mb.as_deref().filter(|m| m.is_built())?;
        let pos = self.state.position;
        let ro = self.rollout(Some(map), &route, 0.0, -1, -1.0, None, -1);
        if ro.hit_t.is_finite() || ro.rams > 0 {
            return None;
        }
        let d = route[0] - pos;
        Some((rudder_to_heading(&self.hull_now(), &self.params, normalize_angle(d.x.atan2(d.y) + PI), true), ro.points))
    }

    /// Seconds from `h` to sail `route` at `follow_throttle`.
    pub(crate) fn route_left(&self, h: &Hull, route: &[Vector2], follow_throttle: i32) -> f32 {
        let p = &self.params;
        let astern = follow_throttle < 0;
        let Some(&first) = route.first() else { return 0.0 };
        let cruise = (throttle_to_speed_fraction(follow_throttle).abs() * p.max_speed).max(1.0);
        let mut remaining = h.pos.distance_to(first);
        for w in route.windows(2) {
            remaining += w[0].distance_to(w[1]);
        }
        let d = first - h.pos;
        let goal = if astern { normalize_angle(d.x.atan2(d.y) + PI) } else { d.x.atan2(d.y) };
        let turn = angle_difference(h.heading, goal).abs() * p.turning_circle_radius / cruise;
        let way_on = if astern { -h.speed() } else { h.speed() };
        let spin_up = (cruise - way_on).max(0.0) / p.max_speed.max(0.1) * p.acceleration_time * 0.5;
        remaining / cruise + turn + spin_up
    }
}
