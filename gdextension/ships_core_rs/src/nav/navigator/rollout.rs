use godot::prelude::*;
use std::f32::consts::PI;

use super::arc::SIM_DT;
use super::hull::{rudder_to_heading, Hull};
use super::ShipNavigator;
use crate::nav::map::NavigationMap;
use crate::nav::types::{angle_difference, normalize_angle, throttle_to_speed_fraction, ArcPoint};

const FOLLOW_DT: f32 = 0.5;
const BOUNCE_S: f32 = 120.0;
const BOUNCE_DT: f32 = 0.25;
const ALIGN_RAD: f32 = 0.087;
/// |bow · land normal| at or above this is a bow-on touch; below it the hull meets the shore side-on and sticks.
const END_HIT: f32 = 0.6;

/// A plan that runs onto land and backs off it; `rudder`/`throttle` is its order now.
pub(crate) struct Bounce {
    pub ro: Rollout,
    pub rudder: f32,
    pub throttle: i32,
    pub end: Hull,
}

pub(crate) struct Rollout {
    pub points: Vec<ArcPoint>,
    /// First time the hull is inside `limit`, INF when never.
    pub hit_t: f32,
    /// A hit before this is one the ship can no longer steer out of.
    pub veto_t: f32,
    pub min_sdf: f32,
    /// Estimated seconds until the route is sailed.
    pub cost: f32,
    /// When the follower took over from the held command.
    pub commit_t: f32,
}

impl ShipNavigator {
    /// Holds (rudder, throttle) until the bow bears on the waypoint (or `aim`) plus
    /// `extra_hold`, then runs the heading follower along `route` (or at `aim`) at `follow_throttle`.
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
        limit: f32,
    ) -> Rollout {
        let p = &self.params;
        let horizon = (2.0 * p.rudder_response_time + 0.5 * p.acceleration_time).clamp(30.0, 60.0);
        let reach = self.get_reach_radius();
        let astern = follow_throttle < 0;
        let (hold_power, follow_power) = (throttle_to_speed_fraction(throttle), throttle_to_speed_fraction(follow_throttle));
        let emit = self.get_ship_clearance();
        // Lateral slip relaxes over rudder_response_time; a coarser step overshoots it.
        let follow_dt = FOLLOW_DT.min(0.5 * p.rudder_response_time).max(SIM_DT);

        let sdf_at = |q: Vector2| map.map_or(f32::INFINITY, |m| m.get_distance_impl(q.x, q.y));
        let mut h = self.hull_now();
        let mut start_touch = h.touches(p, sdf_at(h.pos), &sdf_at);
        let mut out = Rollout { points: vec![ArcPoint::new(h.pos, h.heading, h.speed(), 0.0)], hit_t: f32::INFINITY, veto_t: 0.0, min_sdf: f32::INFINITY, cost: f32::INFINITY, commit_t: horizon };
        let (mut t, mut k, mut aligned_at, mut holding) = (0.0f32, 0usize, f32::INFINITY, extra_hold >= 0.0);
        if !holding {
            out.commit_t = 0.0;
        }
        let (mut travelled, mut next_emit) = (0.0f32, emit);
        let goal = |pos: Vector2, wp: Vector2| {
            let d = wp - pos;
            let b = d.x.atan2(d.y);
            if astern { normalize_angle(b + PI) } else { b }
        };

        while t < horizon {
            while aim.is_none() && k < route.len() && h.pos.distance_to(route[k]) < reach {
                k += 1;
            }
            if k == route.len() {
                out.cost = t;
                break;
            }
            let bow = goal(h.pos, aim.unwrap_or(route[k]));
            if holding {
                if aligned_at.is_infinite() && angle_difference(h.heading, bow).abs() < 0.087 {
                    aligned_at = t;
                }
                if t >= aligned_at + extra_hold {
                    holding = false;
                    out.commit_t = t;
                }
            }
            let (r, pw) = if holding { (rudder, hold_power) } else { (rudder_to_heading(&h, p, bow, astern), follow_power) };
            let prev = h.pos;
            let dt = if holding { SIM_DT } else { follow_dt };
            h.step(p, r, pw, dt);
            t += dt;
            travelled += h.pos.distance_to(prev);

            let sdf = sdf_at(h.pos);
            out.min_sdf = out.min_sdf.min(sdf);
            let touch = h.touches(p, sdf, &sdf_at);
            start_touch &= touch;
            if (sdf < limit || touch && !start_touch) && out.hit_t.is_infinite() {
                out.hit_t = t;
            }
            if travelled >= next_emit {
                out.points.push(ArcPoint::new(h.pos, h.heading, h.speed(), t));
                next_emit += emit;
            }
        }
        out.points.push(ArcPoint::new(h.pos, h.heading, h.speed(), t));
        // Past one rudder swing into the follower, the real navigator will have replanned.
        out.veto_t = out.commit_t.min(horizon) + p.rudder_response_time.max(8.0);

        if out.cost.is_infinite() {
            out.cost = t + self.route_left(&h, &route[k..], follow_throttle);
        }
        out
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

    /// Ahead at (rudder, throttle) until the bow touches land, then astern with the bow swinging onto `want`, a hull length
    /// off the touch before going ahead again; ends when the bow is on `want` (commit_t). None unless land is touched first,
    /// or when a touch is side-on or by the stern.
    pub(crate) fn bounce(&self, map: &NavigationMap, rudder: f32, throttle: i32, want: &dyn Fn(Vector2) -> f32) -> Option<Bounce> {
        let p = &self.params;
        // Hull::contact reads the normal only where the hull is in land.
        let land = |q: Vector2| {
            let d = map.get_distance_impl(q.x, q.y);
            (d, if d < 0.0 { map.get_gradient_impl(q.x, q.y) } else { Vector2::ZERO })
        };
        let emit = self.get_ship_clearance();
        let mut h = self.hull_now();
        let mut ro = Rollout { points: vec![ArcPoint::new(h.pos, h.heading, h.speed(), 0.0)], hit_t: f32::INFINITY, veto_t: 0.0,
            min_sdf: f32::INFINITY, cost: f32::INFINITY, commit_t: f32::INFINITY };
        let (mut g, mut t, mut touched, mut back) = (self.grounded, 0.0f32, false, None::<Vector2>);
        let (mut cmd, mut travelled, mut next_emit) = (None, 0.0f32, emit);
        while t < BOUNCE_S {
            let w = want(h.pos);
            let hit = h.contact(p, &land);
            let into = hit.map(|(_, n)| h.fwd().dot(n));
            if into.is_some_and(|x| if back.is_some() { x >= 0.0 } else { x > -END_HIT }) {
                return None;
            }
            if into.is_none() && angle_difference(h.heading, w).abs() < ALIGN_RAD {
                if !touched {
                    return None;
                }
                ro.commit_t = t;
                break;
            }
            if into.is_some_and(|x| x < 0.0) {
                touched = true;
                back = back.or(Some(h.pos));
            }
            back = back.filter(|s| h.pos.distance_to(*s) < p.ship_length);
            let (r, th) = if back.is_some() { (rudder_to_heading(&h, p, w, true), -1) } else { (rudder, throttle) };
            cmd.get_or_insert((r, th));
            let at = h.pos;
            h.step_hit(p, r, throttle_to_speed_fraction(th), BOUNCE_DT, &mut g, hit);
            t += BOUNCE_DT;
            ro.min_sdf = ro.min_sdf.min(map.get_distance_impl(h.pos.x, h.pos.y));
            travelled += h.pos.distance_to(at);
            if travelled >= next_emit {
                ro.points.push(ArcPoint::new(h.pos, h.heading, h.speed(), t));
                next_emit += emit;
            }
        }
        if ro.commit_t.is_infinite() {
            return None;
        }
        ro.points.push(ArcPoint::new(h.pos, h.heading, h.speed(), t));
        let (rudder, throttle) = cmd?;
        Some(Bounce { ro, rudder, throttle, end: h })
    }
}
